//! Upload memory for bytes the CPU sends to buffers in the card's memory.
//! A user cuts a piece of `n` bytes, writes the bytes into it, and queues a
//! copy out of it; the submission that takes the copy marks the piece taken
//! by its number. Pieces are cut from arenas of [`ARENA`] bytes, and an arena
//! is cut from again once nothing waits in it and the highest submission
//! that took a piece of it has finished. A piece of more than
//! [`ARENA_PIECE_MOST`] bytes is an upload buffer of its own, which the
//! caller retires once its copy is on a queue.
//!
//! Each user keeps its own [`Staging`] behind its own lock (the buffer
//! objects' uploads, `crate::shadow`; the fed heap, `crate::heapfeed`): the
//! arenas are written only under it.
//!
//! The lock protects the arenas; the host's call that makes upload memory is
//! made with no lock held, since the submitting thread waits for the users'
//! locks. So [`Staging::cut`] never makes memory: where no arena has room
//! and none is free, or the piece is a buffer of its own, it says what is
//! wanted ([`Want`]). The user lets its lock go, has it made
//! ([`Want::make`]), takes the lock again and cuts the piece from what was
//! made ([`Staging::cut_with`]). An arena made by a thread that another
//! thread's arena overtook meanwhile is a spare. Idle spares go back
//! after the load ([`Staging::trim`]).
//!
//! What the users keep for it: a piece's bytes are read and its copy queued
//! in one section of the user's lock, the cut included, so that a later
//! copy holds later bytes whichever threads make them.

use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::host;

/// Bytes of an upload arena.
const ARENA: u64 = 16 << 20;
/// An upload of more than this gets a buffer of its own.
const ARENA_PIECE_MOST: u64 = 4 << 20;
const IDLE_MS: u64 = 5_000;
/// Proactive spare-arena trim intervals for `GPU_UPLOAD` arenas under VRAM Pressure / Emergency.
const GPU_UPLOAD_PRESSURE_IDLE_MS: u64 = 1_000;
const GPU_UPLOAD_EMERGENCY_IDLE_MS: u64 = 500;

/// Gelombang 1 (Solusi 1.1): live bytes, promotions, and fallbacks for
/// budget-capped `D3D12_HEAP_TYPE_GPU_UPLOAD` staging ring arenas.
static GPU_UPLOAD_ARENA_BYTES: AtomicU64 = AtomicU64::new(0);
static GPU_UPLOAD_PROMOTED: AtomicU64 = AtomicU64::new(0);
static GPU_UPLOAD_FALLBACKS: AtomicU64 = AtomicU64::new(0);

/// Telemetry snapshot for Gelombang 1 (`promoted`, `fallbacks`, `live_bytes`).
pub(crate) fn wave1_stats() -> (u64, u64, u64) {
    (
        GPU_UPLOAD_PROMOTED.load(Ordering::Relaxed),
        GPU_UPLOAD_FALLBACKS.load(Ordering::Relaxed),
        GPU_UPLOAD_ARENA_BYTES.load(Ordering::Relaxed),
    )
}

/// Leak-proof RAII lease accounting for a `GPU_UPLOAD`-backed staging arena.
/// Intentionally neither `Copy` nor `Clone` so every reservation is released once.
#[derive(Debug)]
struct GpuUploadLease {
    bytes: u64,
}

impl Drop for GpuUploadLease {
    fn drop(&mut self) {
        GPU_UPLOAD_ARENA_BYTES.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// Atomically reserves `bytes` under `budget`, returning `false` on cap exceeded or overflow.
fn try_reserve_gpu_upload(counter: &AtomicU64, bytes: u64, budget: u64) -> bool {
    counter
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            cur.checked_add(bytes).filter(|&next| next <= budget)
        })
        .is_ok()
}

/// Spare arena idle trim timeout: trims `GPU_UPLOAD` arenas proactively under
/// VRAM Governor Tier 2 (1.0 s) and Tier 3 (0.5 s) so VRAM is freed immediately.
fn arena_idle_ms(tier: u64, is_gpu_upload: bool) -> u64 {
    if is_gpu_upload {
        match tier {
            t if t >= 3 => GPU_UPLOAD_EMERGENCY_IDLE_MS,
            2 => GPU_UPLOAD_PRESSURE_IDLE_MS,
            _ => IDLE_MS,
        }
    } else {
        IDLE_MS
    }
}

/// Upload memory cut for one upload: the CPU writes the piece, and the
/// copy of the submission that takes it reads it.
pub(crate) struct Piece {
    pub(crate) buffer: ID3D12Resource,
    /// Where the piece begins in `buffer`.
    pub(crate) offset: u64,
    /// Where the CPU writes it (`buffer`'s mapping at `offset`).
    pub(crate) data: *mut u8,
    /// The arena it was cut from; none for a buffer of its own.
    pub(crate) arena: Option<usize>,
}

/// One arena of upload memory.
struct Arena {
    buffer: ID3D12Resource,
    data: *mut u8,
    /// Bytes cut since it was last (re)started.
    used: u64,
    usage: Usage,
    /// Present when this arena resides in `D3D12_HEAP_TYPE_GPU_UPLOAD` (ReBAR).
    gpu_upload: Option<GpuUploadLease>,
}

#[derive(Default)]
struct Usage {
    /// Pieces cut and not yet taken by a submission.
    waiting: u32,
    /// The highest submission that took a piece of it: it is used again
    /// once that one has finished and nothing waits in it.
    sent_in: u64,
    idle_since: Option<u64>,
}

impl Usage {
    fn reusable(&self, finished: u64) -> bool {
        self.waiting == 0 && self.sent_in <= finished
    }

    #[cfg(test)]
    fn expired(&mut self, finished: u64, now: u64) -> bool {
        self.expired_after(finished, now, IDLE_MS)
    }

    fn expired_after(&mut self, finished: u64, now: u64, idle_ms: u64) -> bool {
        self.reusable(finished) && now.saturating_sub(*self.idle_since.get_or_insert(now)) >= idle_ms
    }
}

/// A user's arenas.
pub(crate) struct Staging {
    // Keep indices stable while queued pieces still refer to them.
    arenas: Vec<Option<Arena>>,
    /// The arena pieces are cut from now.
    current: Option<usize>,
    /// The name its arenas are given on the host.
    name: &'static str,
    /// Told of every upload buffer made: whether an arena, and its bytes.
    made: fn(bool, u64),
}

// SAFETY: the arenas' mappings are written only by the holder of the
// `Staging` (each user keeps it behind its own lock); D3D12 objects are
// free-threaded.
unsafe impl Send for Staging {}

impl Staging {
    /// No arenas yet. `name`: what its arenas are called on the host;
    /// `made`: told of each upload buffer made (whether an arena, bytes).
    pub(crate) const fn new(name: &'static str, made: fn(bool, u64)) -> Staging {
        Staging { arenas: Vec::new(), current: None, name, made }
    }

    /// Upload memory for `len` bytes: from an arena, or a buffer of its own
    /// over [`ARENA_PIECE_MOST`]. Makes nothing: where that takes upload
    /// memory not yet made, what is wanted, which the caller makes with its
    /// lock let go and cuts from with [`Staging::cut_with`].
    pub(crate) fn cut(&mut self, len: u64) -> Result<Piece, Want> {
        let (name, made) = (self.name, self.made);
        let want = |own| Want { len, own, name, made };
        if len > ARENA_PIECE_MOST {
            return Err(want(true));
        }
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            let finished = crate::host::finished();
            let free = self
                .arenas
                .iter()
                .position(|a| a.as_ref().is_some_and(|a| a.usage.reusable(finished)));
            let Some(i) = free else {
                return Err(want(false));
            };
            self.arenas[i].as_mut().unwrap().used = 0;
            self.current = Some(i);
        }
        Ok(self.cut_current(piece))
    }

    /// Upload memory for `len` bytes from `made` (a [`Want`]'s, made with
    /// no lock held): a buffer of its own is the piece; an arena is added
    /// to the arenas, becomes the current one if that has no room for the
    /// piece, and the piece is cut from the current one. `Err(made)`, with
    /// nothing changed, where `made` cannot hold the piece (an arena for a
    /// piece over [`ARENA_PIECE_MOST`], a buffer of its own shorter than
    /// `len`): never for the `len` of the [`Want`] it was made for. The
    /// caller drops it with its lock let go.
    pub(crate) fn cut_with(&mut self, len: u64, made: Made) -> Result<Piece, Made> {
        if made.own {
            if made.len < len {
                return Err(made);
            }
            return Ok(Piece { buffer: made.buffer, offset: 0, data: made.data, arena: None });
        }
        if len > ARENA_PIECE_MOST {
            return Err(made);
        }
        let arena = Some(Arena {
            buffer: made.buffer,
            data: made.data,
            used: 0,
            usage: Usage::default(),
            gpu_upload: made.gpu_upload,
        });
        let i = self.arenas.iter().position(Option::is_none).unwrap_or(self.arenas.len());
        if i == self.arenas.len() {
            self.arenas.push(arena);
        } else {
            self.arenas[i] = arena;
        }
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            self.current = Some(i);
        }
        Ok(self.cut_current(piece))
    }

    /// [`Staging::cut_with`] of `made` where there is some and it holds the
    /// piece, else [`Staging::cut`]. What of `made` is not used stays in it,
    /// for the caller to drop with its lock let go.
    pub(crate) fn cut_from(&mut self, len: u64, made: &mut Option<Made>) -> Result<Piece, Want> {
        match made.take().map(|m| self.cut_with(len, m)) {
            Some(Ok(piece)) => Ok(piece),
            Some(Err(m)) => {
                *made = Some(m);
                self.cut(len)
            }
            None => self.cut(len),
        }
    }

    fn has_room(&self, piece: u64) -> bool {
        self.current.is_some_and(|i| self.arenas[i].as_ref().unwrap().used + piece <= ARENA)
    }

    /// A piece of `piece` bytes (on 16) from the current arena, which has
    /// room for it.
    fn cut_current(&mut self, piece: u64) -> Piece {
        let i = self.current.expect("an arena with room is current");
        let a = self.arenas[i].as_mut().unwrap();
        let at = a.used;
        a.used += piece;
        a.usage.waiting += 1;
        a.usage.idle_since = None;
        // SAFETY: inside the arena's mapping (`ARENA` bytes).
        Piece { buffer: a.buffer.clone(), offset: at, data: unsafe { a.data.add(at as usize) }, arena: Some(i) }
    }

    /// A piece cut from arena `arena` (a [`Piece`]'s) is taken by
    /// submission `number`: the arena is used again once that one has
    /// finished. Nothing for a buffer of its own.
    pub(crate) fn taken(&mut self, arena: Option<usize>, number: u64) {
        if let Some(i) = arena {
            let usage = &mut self.arenas[i].as_mut().unwrap().usage;
            usage.waiting = usage.waiting.saturating_sub(1);
            usage.sent_in = usage.sent_in.max(number);
        }
    }

    /// Takes spare arenas no upload has used for a while. Keep the current
    /// arena ready for the next cut. The caller drops the returned buffers
    /// outside its lock.
    pub(crate) fn trim(&mut self, finished: u64, now: u64) -> Vec<ID3D12Resource> {
        let mut released = Vec::new();
        let tier = crate::cardmem::governor_tier();
        for (i, slot) in self.arenas.iter_mut().enumerate() {
            if Some(i) != self.current
                && slot.as_mut().is_some_and(|a| {
                    let idle_ms = arena_idle_ms(tier, a.gpu_upload.is_some());
                    a.usage.expired_after(finished, now, idle_ms)
                })
            {
                released.push(slot.take().unwrap().buffer);
            }
        }
        released
    }
}

/// Upload memory a [`Staging::cut`] wants made: an arena, or a buffer of
/// its own of `len` bytes.
pub(crate) struct Want {
    len: u64,
    own: bool,
    name: &'static str,
    made: fn(bool, u64),
}

impl Want {
    /// Makes it on the host, with no lock of the user's held (the host's
    /// call may wait). `None` if the host made no upload buffer.
    pub(crate) fn make(self) -> Option<Made> {
        let host = host()?;
        let bytes = if self.own { self.len } else { ARENA };
        // Gelombang 1 (Solusi 1.1): promote reusable write-only staging arenas into
        // budget-capped `D3D12_HEAP_TYPE_GPU_UPLOAD` (ReBAR) when VRAM is in Comfort/Warm
        // tier and strictly within both the 80% VRAM headroom guard and ring budget cap.
        if !self.own && crate::perf_flags::opt_gpu_upload_rings() {
            let tier = crate::cardmem::governor_tier();
            let card_budget = crate::cardmem::figures().map(|f| f.budget);
            let budget = crate::perf_flags::gpu_upload_budget_bytes(card_budget);
            if tier <= 1
                && budget >= bytes
                && crate::cardmem::may_place(bytes)
                && try_reserve_gpu_upload(&GPU_UPLOAD_ARENA_BYTES, bytes, budget)
            {
                let lease = GpuUploadLease { bytes };
                if let Some((buffer, data)) = host.card_mapped_buffer(crate::hostmem::Pool::Upload, bytes) {
                    let name = self.name;
                    crate::host::name(&buffer, || name.into());
                    (self.made)(true, bytes);
                    GPU_UPLOAD_PROMOTED.fetch_add(1, Ordering::Relaxed);
                    return Some(Made { buffer, data, own: false, len: bytes, gpu_upload: Some(lease) });
                }
                // `lease` drops here automatically, releasing `GPU_UPLOAD_ARENA_BYTES`.
            }
            GPU_UPLOAD_FALLBACKS.fetch_add(1, Ordering::Relaxed);
        }
        let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, bytes)?;
        if !self.own {
            let name = self.name;
            crate::host::name(&buffer, || name.into());
        }
        (self.made)(!self.own, bytes);
        Some(Made { buffer, data, own: self.own, len: bytes, gpu_upload: None })
    }
}

/// Upload memory made for a [`Want`], for [`Staging::cut_with`].
pub(crate) struct Made {
    buffer: ID3D12Resource,
    data: *mut u8,
    own: bool,
    len: u64,
    gpu_upload: Option<GpuUploadLease>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spare_waits_for_every_piece_and_its_last_submission() {
        let mut usage = Usage { waiting: 1, sent_in: 12, idle_since: None };
        assert!(!usage.expired(12, 0));
        assert!(!usage.expired(12, IDLE_MS));
        usage.waiting = 0;
        usage.sent_in = 14;
        assert!(!usage.expired(13, 2 * IDLE_MS));
        let idle_since = 3 * IDLE_MS;
        assert!(!usage.expired(14, idle_since));
        assert!(!usage.expired(14, idle_since + IDLE_MS - 1));
        assert!(usage.expired(14, idle_since + IDLE_MS));
    }

    #[test]
    fn gpu_upload_reservation_enforces_budget_and_overflow_safety() {
        let counter = AtomicU64::new(0);
        let budget = 64 << 20;
        assert!(try_reserve_gpu_upload(&counter, 16 << 20, budget));
        assert!(try_reserve_gpu_upload(&counter, 48 << 20, budget));
        assert_eq!(counter.load(Ordering::Relaxed), 64 << 20);
        assert!(!try_reserve_gpu_upload(&counter, 16 << 20, budget));
        assert_eq!(counter.load(Ordering::Relaxed), 64 << 20);

        let near_max = AtomicU64::new(u64::MAX - 8);
        assert!(!try_reserve_gpu_upload(&near_max, 16, u64::MAX));
        assert_eq!(near_max.load(Ordering::Relaxed), u64::MAX - 8);
    }

    #[test]
    fn gpu_upload_arena_idle_shortens_under_vram_pressure() {
        assert_eq!(arena_idle_ms(0, false), IDLE_MS);
        assert_eq!(arena_idle_ms(3, false), IDLE_MS);
        assert_eq!(arena_idle_ms(0, true), IDLE_MS);
        assert_eq!(arena_idle_ms(1, true), IDLE_MS);
        assert_eq!(arena_idle_ms(2, true), GPU_UPLOAD_PRESSURE_IDLE_MS);
        assert_eq!(arena_idle_ms(3, true), GPU_UPLOAD_EMERGENCY_IDLE_MS);
        assert_eq!(arena_idle_ms(5, true), GPU_UPLOAD_EMERGENCY_IDLE_MS);
    }

    #[test]
    #[ignore = "requires D3D12 upload buffers"]
    fn trimming_a_spare_preserves_the_indices_of_queued_uploads() {
        let mut staging = Staging::new("test upload", |_, _| {});
        let make = || Want { len: ARENA_PIECE_MOST, own: false, name: "test upload", made: |_, _| {} }.make().unwrap();
        let first = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        for _ in 1..ARENA / ARENA_PIECE_MOST {
            let piece = staging.cut(ARENA_PIECE_MOST).ok().unwrap();
            staging.taken(piece.arena, 7);
        }
        let active = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        assert_eq!(first.arena, Some(0));
        assert_eq!(active.arena, Some(1));

        assert!(staging.trim(7, IDLE_MS).is_empty());
        staging.taken(first.arena, 8);
        assert!(staging.trim(7, IDLE_MS * 2).is_empty());
        assert!(staging.trim(8, IDLE_MS * 3).is_empty());
        let released = staging.trim(8, IDLE_MS * 4);
        assert_eq!(released.as_slice(), &[first.buffer]);
        assert!(staging.arenas[0].is_none());
        staging.taken(active.arena, 9);
        let _ = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        assert_eq!(staging.arenas.len(), 2);
        assert_eq!(staging.arenas[1].as_ref().unwrap().usage.sent_in, 9);
    }
}
