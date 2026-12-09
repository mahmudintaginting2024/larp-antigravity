//! Environment-variable feature flags for GPU CPU-overhead optimizations.
//! Every optimization defaults to ON; set `<FLAG>=0` or `<FLAG>=off` to
//! disable it for A/B testing without rebuilding.

use std::sync::OnceLock;

#[inline]
pub(crate) fn env_bool(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = flag_on(std::env::var_os(var).as_deref());
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

/// Whether a flag's value leaves its optimization on: unset, or anything but
/// `0` / `off`. The value is trimmed first: `set LARP_OPT_COPY_BATCH=0 ` in a
/// `.cmd` keeps the space, and the switch must still turn the path off.
fn flag_on(value: Option<&std::ffi::OsStr>) -> bool {
    value
        .and_then(|v| v.to_str())
        .map(str::trim)
        .is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("off"))
}

#[inline]
pub(crate) fn fast_heap_tables() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_FAST_HEAP_TABLES", "fast heap table cache")
}

#[inline]
pub(crate) fn opt_copy_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_OPT_COPY_BATCH", "copy-upload batching & coalescing")
}

#[inline]
pub(crate) fn opt_view_mirror() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_OPT_VIEW_MIRROR", "descriptor view mirror fast path")
}

#[inline]
pub(crate) fn opt_list_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_OPT_LIST_REUSE", "command-list reset/recycle fast path")
}

#[inline]
pub(crate) fn opt_release_held() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_OPT_RELEASE_HELD",
        "non-blocking release_held + bounded COM reaper",
    )
}

#[inline]
pub(crate) fn opt_skip_untouched_lists() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_OPT_SKIP_UNTOUCHED_LISTS",
        "skip submitting untouched title command lists",
    )
}

/// Gelombang 1 (v0.6-rc1, Solusi 1.2): adaptive sparse-tile idle eviction &
/// anti-thrashing hysteresis driven by VRAM Governor pressure tier.
#[inline]
pub(crate) fn opt_adaptive_evict() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_ADAPTIVE_EVICT",
        "v0.6 adaptive sparse-tile eviction & anti-thrashing",
    )
}

/// Gelombang 1 (v0.6-rc1, Solusi 1.1): budget-capped D3D12_HEAP_TYPE_GPU_UPLOAD
/// (ReBAR) promotion for write-only staging ring arenas with VRAM pressure guard.
#[inline]
pub(crate) fn opt_gpu_upload_rings() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_GPU_UPLOAD_RINGS",
        "v0.6 budget-capped GPU_UPLOAD / ReBAR staging rings",
    )
}

/// Gelombang 1 (v0.6-rc1, Solusi 2.2): zero-alloc enhanced global barrier
/// deduplication & compatible same-sync coalescing in `barriers::title_groups`.
#[inline]
pub(crate) fn opt_barrier_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_BARRIER_BATCH",
        "v0.6 enhanced global barrier coalescing",
    )
}

/// Gelombang 2 (v0.6-rc2, Solusi 2.1): thread-local 256-slot immutable
/// descriptor table layout cache (`tablefill::entries`) avoiding repeated
/// unaligned title-memory layout decoding across 10k+ draws/frame.
#[inline]
pub(crate) fn opt_desc_dirty_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_DESC_DIRTY_CACHE",
        "v0.6 descriptor layout cache & fast binding",
    )
}

/// Parses `LARP_GPU_UPLOAD_BUDGET_MB` (clamped to `0..=1024` MiB) or selects a
/// safe default based on the GPU's VRAM budget (`64 MiB` on `<= 9 GiB` 8 GB cards,
/// `192 MiB` on larger cards) to prevent 8 GB VRAM spillover.
pub(crate) fn parse_gpu_upload_budget_mb(env_val: Option<&str>, card_budget_bytes: Option<u64>) -> u64 {
    if let Some(mb) = env_val.and_then(|s| s.trim().parse::<u64>().ok()) {
        return mb.min(1024) << 20;
    }
    match card_budget_bytes {
        Some(bytes) if bytes <= (9u64 << 30) => 64 << 20,
        _ => 192 << 20,
    }
}

/// Cached byte cap for `GPU_UPLOAD` staging ring arenas (`LARP_GPU_UPLOAD_BUDGET_MB`).
#[inline]
pub(crate) fn gpu_upload_budget_bytes(card_budget_bytes: Option<u64>) -> u64 {
    static ENV_OVERRIDE: OnceLock<Option<String>> = OnceLock::new();
    let env_val = ENV_OVERRIDE
        .get_or_init(|| std::env::var("LARP_GPU_UPLOAD_BUDGET_MB").ok())
        .as_deref();
    parse_gpu_upload_budget_mb(env_val, card_budget_bytes)
}

#[cfg(test)]
mod tests {
    use super::{flag_on, parse_gpu_upload_budget_mb};
    use std::ffi::OsStr;

    #[test]
    fn unset_or_other_values_leave_the_optimization_on() {
        assert!(flag_on(None));
        assert!(flag_on(Some(OsStr::new("1"))));
        assert!(flag_on(Some(OsStr::new("on"))));
        assert!(flag_on(Some(OsStr::new(""))));
    }

    #[test]
    fn zero_or_off_turn_it_off_even_with_spaces() {
        for v in ["0", "off", "OFF", "Off", "0 ", " 0", "off ", "\t0\r\n"] {
            assert!(
                !flag_on(Some(OsStr::new(v))),
                "{v:?} should turn the flag off"
            );
        }
    }

    #[test]
    fn gpu_upload_budget_respects_override_clamp_and_card_size() {
        assert_eq!(parse_gpu_upload_budget_mb(None, Some(6400 << 20)), 64 << 20);
        assert_eq!(parse_gpu_upload_budget_mb(None, Some(9 << 30)), 64 << 20);
        assert_eq!(parse_gpu_upload_budget_mb(None, Some(12 << 30)), 192 << 20);
        assert_eq!(parse_gpu_upload_budget_mb(Some(" 96 "), Some(6400 << 20)), 96 << 20);
        assert_eq!(parse_gpu_upload_budget_mb(Some("0"), Some(12 << 30)), 0);
        assert_eq!(parse_gpu_upload_budget_mb(Some("4096"), Some(12 << 30)), 1024 << 20);
    }
}
