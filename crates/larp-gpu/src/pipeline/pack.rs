//! Single memory-mapped append-only pipeline pack (`pipelines.lib`).
//!
//! Consolidates tens of thousands of small loose `.blob` files into one
//! sequential `pipelines.lib` mapped read-only into virtual memory via Win32
//! `CreateFileMappingW` + `MapViewOfFile`. Lookups are O(1) in-memory offset
//! probes with zero per-blob NTFS open/Defender overhead, while newly compiled
//! pipelines append crash-safely to the tail without rewriting existing data.
//!
//! Controlled by `LARP_PIPELINE_PACK` (default ON; `0`/`off` disables).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock, RwLock};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY, UnmapViewOfFile,
};

const MAGIC: &[u8; 8] = b"LARPPK01";
const VERSION: u32 = 1;
const FILE_HEADER_LEN: usize = 16;
const RECORD_HEADER_LEN: usize = 32 + 8 + 16; // name(32) + blob_len(8) + blake3_16(16)
const MAX_BLOB_LEN: u64 = 64 * 1024 * 1024; // 64 MiB sanity guard per single pipeline blob

static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static ENTRIES: AtomicU64 = AtomicU64::new(0);

/// Whether the single memory-mapped pipeline pack (`pipelines.lib`) is enabled.
/// Default ON; set `LARP_PIPELINE_PACK=0` or `off` to disable.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_PIPELINE_PACK")
            .ok()
            .as_deref()
            .map(str::trim)
            .is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false"));
        tracing::info!(enabled = on, "pipeline pack (pipelines.lib mmap): LARP_PIPELINE_PACK");
        on
    })
}

/// Telemetry snapshot: `(pack_hits, pack_misses, pack_entries)`.
pub(crate) fn stats() -> (u64, u64, u64) {
    (HITS.load(Relaxed), MISSES.load(Relaxed), ENTRIES.load(Relaxed))
}

#[derive(Clone, Copy)]
struct EntryMeta {
    data_offset: u64,
    len: u32,
    hash16: [u8; 16],
}

struct MappedView {
    mapping: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

// SAFETY: The read-only mapped view is immutable for its lifetime and only
// unmapped when `MappedView` is dropped after all readers exit the `RwLock`.
unsafe impl Send for MappedView {}
unsafe impl Sync for MappedView {}

impl MappedView {
    fn open(file: &File, file_len: u64) -> Option<Self> {
        let len = usize::try_from(file_len).ok()?;
        if len < FILE_HEADER_LEN {
            return None;
        }
        let handle = file.as_raw_handle() as HANDLE;
        // SAFETY: Valid file handle opened for read; read-only mapping of exact file_len.
        let mapping = unsafe { CreateFileMappingW(handle, std::ptr::null(), PAGE_READONLY, 0, 0, std::ptr::null()) };
        if mapping.is_null() {
            return None;
        }
        // SAFETY: Valid read-only file mapping handle.
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, len) };
        if view.Value.is_null() {
            unsafe { CloseHandle(mapping) };
            return None;
        }
        Some(Self { mapping, view, len })
    }

    fn as_slice(&self) -> &[u8] {
        // SAFETY: Valid read-only mapping of `self.len` bytes.
        unsafe { std::slice::from_raw_parts(self.view.Value.cast::<u8>(), self.len) }
    }
}

impl Drop for MappedView {
    fn drop(&mut self) {
        // SAFETY: Matching UnmapViewOfFile + CloseHandle on owned handles.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.mapping);
        }
    }
}

struct PackInner {
    file: File,
    mapped: Option<MappedView>,
    index: HashMap<[u8; 32], EntryMeta>,
    valid_end: u64,
}

/// Memory-mapped single-file pipeline blob store (`pipelines.lib`).
pub(crate) struct PackStore {
    path: PathBuf,
    inner: RwLock<PackInner>,
}

fn name_key(name: &str) -> Option<[u8; 32]> {
    let b = name.as_bytes();
    if b.len() != 32 {
        return None;
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(b);
    Some(key)
}

fn file_header() -> [u8; FILE_HEADER_LEN] {
    let mut h = [0u8; FILE_HEADER_LEN];
    h[..8].copy_from_slice(MAGIC);
    h[8..12].copy_from_slice(&VERSION.to_le_bytes());
    h[12..16].copy_from_slice(&0u32.to_le_bytes());
    h
}

impl PackStore {
    /// Opens or creates `<dir>/pipelines.lib`, maps existing bytes read-only,
    /// builds the O(1) offset index, and truncates any crash-truncated tail.
    pub(crate) fn open(dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("pipelines.lib");
        let mut file = OpenOptions::new().create(true).read(true).write(true).open(&path)?;
        let mut file_len = file.metadata()?.len();

        if file_len == 0 {
            file.write_all(&file_header())?;
            file.flush()?;
            file_len = FILE_HEADER_LEN as u64;
        }

        let mut index = HashMap::new();
        let mut valid_end = FILE_HEADER_LEN as u64;
        let mut mapped = MappedView::open(&file, file_len);

        if let Some(view) = mapped.as_ref() {
            let bytes = view.as_slice();
            let header_ok = bytes.len() >= FILE_HEADER_LEN
                && &bytes[..8] == MAGIC
                && u32::from_le_bytes(bytes[8..12].try_into().unwrap_or_default()) == VERSION;
            if !header_ok {
                // Unrecognized/corrupt pack file: reset cleanly (loose blobs still work as fallback).
                drop(mapped);
                mapped = None;
                file.set_len(0)?;
                file.write_all(&file_header())?;
                file.flush()?;
                valid_end = FILE_HEADER_LEN as u64;
            } else {
                let mut pos = FILE_HEADER_LEN;
                while pos + RECORD_HEADER_LEN <= bytes.len() {
                    let mut key = [0u8; 32];
                    key.copy_from_slice(&bytes[pos..pos + 32]);
                    let blob_len = u64::from_le_bytes(bytes[pos + 32..pos + 40].try_into().unwrap_or_default());
                    let mut hash16 = [0u8; 16];
                    hash16.copy_from_slice(&bytes[pos + 40..pos + 56]);
                    let data_start = pos + RECORD_HEADER_LEN;
                    let Some(next) = usize::try_from(blob_len).ok().and_then(|n| data_start.checked_add(n)) else {
                        break;
                    };
                    if blob_len == 0 || blob_len > MAX_BLOB_LEN || next > bytes.len() {
                        break;
                    }
                    index.insert(
                        key,
                        EntryMeta {
                            data_offset: data_start as u64,
                            len: blob_len as u32,
                            hash16,
                        },
                    );
                    pos = next;
                    valid_end = pos as u64;
                }
                if valid_end < file_len {
                    // Crash-truncated tail: drop mapping briefly, truncate to valid_end, remap.
                    drop(mapped);
                    file.set_len(valid_end)?;
                    mapped = MappedView::open(&file, valid_end);
                }
            }
        }

        ENTRIES.store(index.len() as u64, Relaxed);
        tracing::info!(
            path = %path.display(),
            entries = index.len(),
            mb = format_args!("{:.1}", valid_end as f64 / (1024.0 * 1024.0)),
            mmap = mapped.is_some(),
            "pipeline pack: opened pipelines.lib"
        );
        Ok(Self {
            path,
            inner: RwLock::new(PackInner { file, mapped, index, valid_end }),
        })
    }

    /// O(1) in-memory existence check (zero disk syscall).
    pub(crate) fn contains(&self, name: &str) -> bool {
        let Some(key) = name_key(name) else { return false };
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner.index.contains_key(&key)
    }

    /// O(1) read from memory-mapped view (or direct `seek_read` for entries
    /// appended during the current run), validated with BLAKE3-16.
    pub(crate) fn get(&self, name: &str) -> Option<Arc<[u8]>> {
        let key = name_key(name)?;
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let Some(meta) = inner.index.get(&key).copied() else {
            MISSES.fetch_add(1, Relaxed);
            return None;
        };
        let end = meta.data_offset.checked_add(u64::from(meta.len))?;

        // Fast path: zero-syscall read from read-only mmap view.
        if let Some(view) = inner.mapped.as_ref()
            && end <= view.len as u64
        {
            let slice = &view.as_slice()[meta.data_offset as usize..end as usize];
            if blake3::hash(slice).as_bytes()[..16] == meta.hash16 {
                HITS.fetch_add(1, Relaxed);
                return Some(Arc::from(slice));
            }
            MISSES.fetch_add(1, Relaxed);
            return None;
        }

        // Tail path: entry was appended during this process lifetime.
        let mut buf = vec![0u8; meta.len as usize];
        let mut read_total = 0usize;
        while read_total < buf.len() {
            let n = inner.file.seek_read(&mut buf[read_total..], meta.data_offset + read_total as u64).ok()?;
            if n == 0 {
                MISSES.fetch_add(1, Relaxed);
                return None;
            }
            read_total += n;
        }
        if blake3::hash(&buf).as_bytes()[..16] == meta.hash16 {
            HITS.fetch_add(1, Relaxed);
            Some(Arc::from(buf))
        } else {
            MISSES.fetch_add(1, Relaxed);
            None
        }
    }

    /// Crash-safe append of one pipeline blob to the tail of `pipelines.lib`.
    pub(crate) fn append(&self, name: &str, blob: &[u8], replace: bool) -> std::io::Result<bool> {
        let Some(key) = name_key(name) else {
            return Ok(false);
        };
        if blob.is_empty() || blob.len() as u64 > MAX_BLOB_LEN {
            return Ok(false);
        }
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if !replace && inner.index.contains_key(&key) {
            return Ok(false);
        }
        let hash = blake3::hash(blob);
        let mut hash16 = [0u8; 16];
        hash16.copy_from_slice(&hash.as_bytes()[..16]);

        let mut rec_header = [0u8; RECORD_HEADER_LEN];
        rec_header[..32].copy_from_slice(&key);
        rec_header[32..40].copy_from_slice(&(blob.len() as u64).to_le_bytes());
        rec_header[40..56].copy_from_slice(&hash16);

        let write_at = inner.valid_end;
        let data_offset = write_at + RECORD_HEADER_LEN as u64;
        // Write header + payload sequentially at `valid_end`.
        let mut written = 0usize;
        while written < rec_header.len() {
            written += inner.file.seek_write(&rec_header[written..], write_at + written as u64)?;
        }
        let mut blob_written = 0usize;
        while blob_written < blob.len() {
            blob_written += inner.file.seek_write(&blob[blob_written..], data_offset + blob_written as u64)?;
        }
        inner.valid_end = data_offset + blob.len() as u64;
        inner.index.insert(
            key,
            EntryMeta {
                data_offset,
                len: blob.len() as u32,
                hash16,
            },
        );
        ENTRIES.store(inner.index.len() as u64, Relaxed);
        let _ = &self.path;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "larp-pack-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn pack_round_trips_over_mmap_and_recovers_truncated_tail() {
        let dir = temp_dir("roundtrip");
        let name_a = "0123456789abcdef0123456789abcdef";
        let name_b = "fedcba9876543210fedcba9876543210";
        let blob_a = b"compiled-pipeline-blob-alpha-1234567890";
        let blob_b = b"compiled-pipeline-blob-beta-0987654321";

        {
            let store = PackStore::open(&dir).expect("open empty pack");
            assert!(store.append(name_a, blob_a, false).unwrap());
            assert!(store.append(name_b, blob_b, false).unwrap());
            // Same-process tail read works immediately before reopen.
            assert_eq!(store.get(name_a).unwrap().as_ref(), blob_a);
            assert_eq!(store.get(name_b).unwrap().as_ref(), blob_b);
        }

        // Simulate a crash leaving 19 garbage bytes at the tail.
        {
            let mut f = OpenOptions::new().append(true).open(dir.join("pipelines.lib")).unwrap();
            f.write_all(&[0xAAu8; 19]).unwrap();
        }

        // Reopen: maps both valid records via Win32 mmap and truncates corrupt tail.
        {
            let store = PackStore::open(&dir).expect("reopen with mmap");
            assert!(store.contains(name_a));
            assert!(store.contains(name_b));
            assert_eq!(store.get(name_a).unwrap().as_ref(), blob_a);
            assert_eq!(store.get(name_b).unwrap().as_ref(), blob_b);
            // Replace name_a with newer bytes (append-only upsert).
            let blob_a2 = b"compiled-pipeline-blob-alpha-v2";
            assert!(store.append(name_a, blob_a2, true).unwrap());
            assert_eq!(store.get(name_a).unwrap().as_ref(), blob_a2);
        }

        // Verify replacement persists across mmap reopen.
        {
            let store = PackStore::open(&dir).expect("reopen after replace");
            assert_eq!(store.get(name_a).unwrap().as_ref(), b"compiled-pipeline-blob-alpha-v2");
            assert_eq!(store.get(name_b).unwrap().as_ref(), blob_b);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
