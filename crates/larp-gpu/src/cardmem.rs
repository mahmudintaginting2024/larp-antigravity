//! The card's memory as one budget for the whole layer: what the system
//! allows, what the layer aims to stay under, and what each pool may be
//! asked to give up for it.
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory, the card then reads it from there, and frames take seconds until
//! the device is removed (two release runs on a card with a budget of
//! 7.1 GB, as a Series S: 11.8 and 13.6 GB in use at the removal). Nothing
//! of the title's sizes itself by the host's card (its budgets are constants
//! by console), so the bound is the layer's to keep. `crate::hostmem` is
//! the account of what each pool holds; this module is what is done with it.
//!
//! **The figures.** The system's budget and use ([`figures`]) are asked once
//! a frame and held: every reader in a frame goes by the same figures, and
//! a copy made on a title thread costs no call into the system. The launch
//! may name a lower budget (`larp run --card-budget`, [`ask`]): for a
//! card other programs share, and for a run on a large card that is to
//! behave as a small one.
//!
//! **The target** is the budget less a margin ([`Figures::target`]): the
//! system's budget moves by hundreds of MB while a title runs, and what no
//! pool names (the runtime's and the driver's own) grows with it. The layer
//! aims to keep the use at or under the target.
//!
//! **The classes.** A pool is of one class ([`Class`]), which says what is
//! done with it when the use nears the target, in this order:
//! - a cache is dropped (the kept mip textures, `crate::mips` `Store::trim`;
//!   free space of the layer's heaps);
//! - what can be placed in the PC's memory instead is placed there
//!   ([`may_place`], asked when a copy is made);
//! - the title's own demand is left to the title, which bounds it by its
//!   stream budget: that budget stepped down while the world ran had the
//!   title retry refused loads tens of thousands of times a frame and shed
//!   slowly, so nothing here moves it; the player can ask for coarser
//!   streamed textures (the texture detail, [`ask_texture_drop`]), which the
//!   title then streams by its own level choice;
//! - the rest is required and is never refused.
//!
//! What was given up is counted in every build and said with the account's
//! line ([`line`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

/// What may be done with a pool's memory when the use nears the target
/// (module comment), in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// Held to save work, made again from what the title or the layer still
    /// has: dropped first.
    Cache = 0,
    /// On the card for speed, with a variant in the PC's memory.
    Placeable,
    /// What the title streams, bounded by its own stream budget.
    TitleDemand,
    /// What the title's frame cannot do without.
    Required,
}

/// Every class, in [`Class`]'s order, with its name in the line.
pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

/// The class of `pool`'s memory on the card. The streamed textures are two
/// classes in one pool: the kept ones are a cache, counted apart by the
/// caller (`crate::mips::kept_bytes`).
pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

/// The budget the launch asked for, in bytes; 0: the system's.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// The launch names a budget of the card's memory (`larp run
/// --card-budget`), in bytes: it takes the place of the system's where it
/// is lower. Call before the title runs.
pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    }
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    /// The budget: the system's, or the launch's where that is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a sixteenth of
    /// it, at least [`MARGIN_LEAST`].
    pub(crate) fn target(&self) -> u64 {
        self.budget.saturating_sub((self.budget / 16).max(MARGIN_LEAST))
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`].
    pub(crate) fn reserve(&self) -> u64 {
        (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }
}

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The last look at the system: the frame and the time of it, what it
/// gave, and the bytes of the streamed textures' heaps then.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
}

static LOOK: Mutex<Look> = Mutex::new(Look { frame: 0, at: None, figures: None, heaps: 0 });

/// The figures of this frame and the streamed textures' heaps' bytes at the
/// look that gave them; the system is asked at the first call of a frame
/// (and after [`HELD`] where none begins). `None`: the system reports none,
/// or no host is made yet (the frame line's telemetry asks too, and must
/// not make one).
fn look() -> (Option<Figures>, u64) {
    // Before the look is kept: a later caller with a host gets its own.
    let Some(host) = crate::host::host_if_initialized() else {
        return (None, 0);
    };
    let frame = crate::frame::current();
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return (l.figures, l.heaps);
    }
    let asked = ASKED.load(Relaxed);
    let vm = host.video_memory();
    let shared_used = vm.map_or(0, |[_, _, _, su]| su);
    SHARED_USED_BYTES.store(shared_used, Relaxed);
    l.figures = vm.map(|[system, used, ..]| Figures {
        budget: if asked == 0 { system } else { system.min(asked) },
        system,
        used,
    });
    l.heaps = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps);
    PLACED_SINCE.store(0, Relaxed);
    (l.frame, l.at) = (frame, Some(Instant::now()));
    add(LOOKS, 1);
    if let Some(f) = l.figures {
        if f.used > f.target() {
            add(LOOKS_OVER, 1);
        }
        update_governor_tier(f, shared_used);
    }
    (l.figures, l.heaps)
}

/// The card's memory as the layer goes by it this frame; `None`: the
/// system reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    look().0
}

/// The texture detail the player asked for (`larp_game` `settings.rs`
/// `Target::TextureDetail`): how many levels below the title's choice every
/// streamed texture is asked for, 0 to 2. The title's own band choice is
/// replaced whole by one that takes this many bands off its answer
/// (`apps/larp` `hooks.rs` `stream_band`); the title then drops the
/// levels through its own jobs and sets its own views. Textures loaded
/// whole with their resource have no bands and keep every level.
static TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

/// Whether the title's band choice is the layer's (`stream_band` placed).
static TEXTURE_DROP_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's texture detail: `levels` below the title's choice.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

/// The most levels [`ask_texture_drop`] takes: the bands are four, and the
/// coarsest stays.
const MOST_TEXTURE_DROP: u32 = 2;

/// The levels below the title's choice; read at every band the title
/// chooses.
pub fn texture_drop() -> u32 {
    TEXTURE_DROP.load(Relaxed) as u32
}

/// Adaptive Per-Distance 8 GB VRAM Mip Governor pressure tier:
/// 0 = Comfort, 1 = Warm, 2 = Pressure, 3 = Emergency.
static GOV_TIER: AtomicU64 = AtomicU64::new(0);
/// Latest DXGI non-local (Shared System RAM) GPU memory usage in bytes.
static SHARED_USED_BYTES: AtomicU64 = AtomicU64::new(0);
/// Lock-free LOD band distribution counters (`0 = furthest .. 3 = nearest`).
static LOD_BAND_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Latest DXGI non-local (Shared System RAM) GPU memory usage in bytes.
pub(crate) fn shared_spill_bytes() -> u64 {
    SHARED_USED_BYTES.load(Relaxed)
}

/// Active Adaptive VRAM Governor pressure tier (`0 = Comfort`, `1 = Warm`,
/// `2 = Pressure`, `3 = Emergency`), lock-free atomic read.
#[inline]
pub(crate) fn governor_tier() -> u64 {
    GOV_TIER.load(Relaxed)
}

/// True only when WDDM is genuinely spilling beyond normal D3D12 UPLOAD/READBACK
/// non-local baseline (~900–1100 MiB on Windows 11): either dedicated VRAM is
/// already at/above target alongside elevated non-local usage (`>= 1280 MiB`),
/// or non-local usage spikes above `1664 MiB`.
pub(crate) fn is_real_vram_spill(f: Figures, shared_used: u64) -> bool {
    const SPILL_UNDER_PRESSURE: u64 = 1280 << 20;
    const SPILL_EXTREME: u64 = 1664 << 20;
    shared_used >= SPILL_EXTREME || (f.used >= f.target() && shared_used >= SPILL_UNDER_PRESSURE)
}

/// Whether the Adaptive Per-Distance 8 GB VRAM Governor (`LARP_VRAM_GOVERNOR`)
/// is enabled. Default ON (`1`); set `LARP_VRAM_GOVERNOR=0` for legacy global drop.
pub fn vram_governor_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_VRAM_GOVERNOR")
            .ok()
            .as_deref()
            .map(str::trim)
            .is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false"));
        tracing::info!(enabled = on, "card memory: Adaptive Per-Distance VRAM Mip Governor (LARP_VRAM_GOVERNOR)");
        on
    })
}

fn next_governor_tier(prev: u64, f: Figures, shared_used: u64) -> u64 {
    let target = f.target();
    let budget = f.budget;
    let used = f.used;
    let emergency_hi = budget.saturating_sub(192 << 20);
    let emergency_lo = budget.saturating_sub(320 << 20);
    let pressure_lo = target.saturating_sub(128 << 20);
    let warm_hi = target.saturating_sub(384 << 20);
    let warm_lo = target.saturating_sub(512 << 20);

    // WDDM-Baseline-Aware Shared-Spill escalation (v0.5-rc2):
    // Windows DXGI QueryVideoMemoryInfo(NON_LOCAL) always includes ~900–1100 MiB of
    // normal D3D12 UPLOAD/READBACK/staging buffers even when dedicated VRAM has >1.4 GB free.
    // Only escalate on shared_used when dedicated VRAM is actually near target (>= target
    // and shared >= 1280 MiB -> Tier 2, >= 1664 MiB -> Tier 3) or shared spikes extremely
    // above WDDM baseline (>= 1792 MiB -> Tier 3).
    const SHARED_PRESS_HI: u64 = 1280 << 20;
    const SHARED_PRESS_LO: u64 = 1152 << 20;
    const SHARED_EMERG_HI: u64 = 1792 << 20;
    const SHARED_EMERG_LO: u64 = 1536 << 20;
    const SHARED_WITH_LOCAL_EMERG: u64 = 1536 << 20;

    if used >= emergency_hi
        || shared_used >= SHARED_EMERG_HI
        || (used >= target && shared_used >= SHARED_WITH_LOCAL_EMERG)
    {
        return 3;
    }
    let spill_floor = if prev == 3 && shared_used >= SHARED_EMERG_LO && used >= pressure_lo {
        3
    } else if used >= target && shared_used >= SHARED_PRESS_HI {
        2
    } else if prev >= 2 && used >= pressure_lo && shared_used >= SHARED_PRESS_LO {
        2
    } else {
        0
    };
    let local_tier = match prev {
        3 => {
            if used < emergency_lo {
                if used >= target { 2 } else if used >= warm_hi { 1 } else { 0 }
            } else {
                3
            }
        }
        2 => {
            if used < pressure_lo {
                if used >= warm_hi { 1 } else { 0 }
            } else {
                2
            }
        }
        1 => {
            if used >= target {
                2
            } else if used < warm_lo {
                0
            } else {
                1
            }
        }
        _ => {
            if used >= target {
                2
            } else if used >= warm_hi {
                1
            } else {
                0
            }
        }
    };
    local_tier.max(spill_floor)
}

fn update_governor_tier(f: Figures, shared_used: u64) {
    let prev = GOV_TIER.load(Relaxed);
    let next = next_governor_tier(prev, f, shared_used);
    if next != prev {
        GOV_TIER.store(next, Relaxed);
        tracing::debug!(
            prev,
            next,
            used_mb = f.used >> 20,
            shared_mb = shared_used >> 20,
            target_mb = f.target() >> 20,
            budget_mb = f.budget >> 20,
            "vram governor: pressure tier changed"
        );
    }
}

fn apply_governor_band(raw_band: u32, user_drop: u32, tier: u64) -> u32 {
    let raw = raw_band.min(3);
    match (tier, raw) {
        // Comfort / Warm: keep nearest textures (band 3) at full sharpness,
        // shed mid/far textures first under Warm pressure.
        (0, 3) | (1, 3) => 3,
        (0, b) => b.saturating_sub(user_drop),
        (1, b) => b.saturating_sub(user_drop.max(1)),
        // Pressure: drop nearest by 1 level and aggressively shed mid/far.
        (2, 3) => 3u32.saturating_sub(user_drop.max(1).min(1)),
        (2, b) => b.saturating_sub((user_drop.max(1) + 1).min(2)),
        // Emergency: protect 8 GB VRAM budget from Shared RAM spill.
        (_, b) => b.saturating_sub(2),
    }
}

/// Computes the governed streamed mip band from the title's camera-distance
/// `raw_band` (3 = nearest, 0 = furthest) and records LOD band telemetry.
pub fn govern_stream_band(raw_band: u32) -> u32 {
    let drop = texture_drop();
    let result = if vram_governor_enabled() {
        apply_governor_band(raw_band, drop, GOV_TIER.load(Relaxed))
    } else {
        raw_band.saturating_sub(drop)
    };
    LOD_BAND_COUNTS[result.min(3) as usize].fetch_add(1, Relaxed);
    result
}

/// Telemetry snapshot of LOD band counts (`[band0, band1, band2, band3]`)
/// and active VRAM Governor pressure tier (`0..=3`).
pub(crate) fn lod_band_snapshot() -> ([u64; 4], u64) {
    (
        std::array::from_fn(|i| LOD_BAND_COUNTS[i].load(Relaxed)),
        GOV_TIER.load(Relaxed),
    )
}

/// The title's band choice is the layer's: [`ask_texture_drop`] reaches it.
pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

/// The texture detail's line for the menu: empty when it takes effect.
pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        String::new()
    } else {
        larp_core::i18n::text("status.texture_drop_inactive").to_owned()
    }
}

/// Whether the streamed textures' heaps may grow by `bytes`: the use, with
/// what those heaps grew by since the frame's look, stays at or under the
/// target. With no figures, they may.
pub(crate) fn may_grow(bytes: u64) -> bool {
    let (Some(f), at_look) = look() else { return true };
    let grown = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps.saturating_sub(at_look));
    f.used + grown + bytes <= f.target()
}

/// Whether a copy of title memory of `bytes` may be made in the card's
/// memory instead of the PC's (`crate::shadow`): with it the use stays
/// under four fifths of the budget. Copies are made as the world loads,
/// before its textures and targets are on the card: the fifth is theirs.
/// With no figures, it may. What was allowed since the frame's look is
/// counted with the use: a load makes many copies between two looks.
pub(crate) fn may_place(bytes: u64) -> bool {
    let Some(f) = figures() else { return true };
    let may = f.used + PLACED_SINCE.load(Relaxed) + bytes <= f.budget / 10 * 8;
    if may {
        PLACED_SINCE.fetch_add(bytes, Relaxed);
    }
    may
}

/// Whether the host copies of the title's alias pool share memory as the
/// title's resources share pages (`crate::poolheap`): on a card whose
/// budget is under [`SHARE_UNDER`]. Sharing saves memory and nothing else,
/// so a card with room keeps a host copy of its own for each resource.
/// `LARP_ALIAS_SHARE=1` or `0` says it for the run, whatever the card.
pub(crate) fn share_pool() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| match std::env::var("LARP_ALIAS_SHARE").as_deref() {
            Ok("1") => Some(true),
            Ok("0") => Some(false),
            _ => None,
        });
    // By the first figures there are, and then for the run: the budget
    // moves while the title runs, and a pool laid out is not taken apart.
    static BY_BUDGET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ASKED.unwrap_or_else(|| match BY_BUDGET.get() {
        Some(&share) => share,
        None => figures().is_some_and(|f| *BY_BUDGET.get_or_init(|| f.budget < SHARE_UNDER)),
    })
}

/// The budget under which the alias pool's host copies share memory
/// ([`share_pool`]): as a Series S, with a host copy each, the layer held
/// 9.4 to 9.7 GB on the card. (The system's budget is under the card's
/// size: a card of 10 GB has about 9.)
const SHARE_UNDER: u64 = 10 << 30;

/// The bytes [`may_place`] allowed since the last look at the system.
static PLACED_SINCE: AtomicU64 = AtomicU64::new(0);

// What was given up and what went past the target, since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Kept textures dropped for the target, and their bytes.
pub(crate) const KEPT_DROPPED: usize = 2;
pub(crate) const KEPT_DROPPED_BYTES: usize = 3;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
pub(crate) const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (`crate::texheap`).
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
const COUNTS: usize = 9;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

/// The budget's part of the account's line (`crate::hostmem` `line`), with
/// `kept` bytes of kept textures and the account `a`; the counts are since
/// the last call.
pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mb = |b: u64| b >> 20;
    let Some(f) = figures() else {
        return "; the card's budget: the system reports no figures, so nothing is bounded".to_owned();
    };
    let mut by = [0u64; CLASSES.len()];
    for (pool, bytes) in a.largest(crate::hostmem::Place::Card) {
        by[class(pool) as usize] += bytes;
    }
    // The kept textures are the streamed pool's cache; the heaps' free
    // space is nobody's.
    let kept = kept.min(by[Class::TitleDemand as usize]);
    by[Class::TitleDemand as usize] -= kept;
    by[Class::Cache as usize] += kept + a.free[crate::hostmem::Place::Card as usize];
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += f.used.saturating_sub(named);
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = crate::texheap::blocks().map_or(String::new(), |[blocks, pooled, all]| {
        format!(
            "; the streamed textures' heaps: {blocks} of {} MB, {} MB in heaps of one texture",
            mb(crate::texheap::BLOCK),
            mb(all.saturating_sub(pooled))
        )
    });
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}; since the last line: {} of {} looks over the target, {} kept textures dropped for \
         it ({} MB), {} textures placed in a heap made past it, {} given a heap of their own; of {} streamed textures \
         placed {} on 4 KiB, {} MB less than at 64 KiB",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
    )
}

#[cfg(test)]
mod governor_tests {
    use super::*;

    #[test]
    fn governor_preserves_near_band_in_comfort_and_warm_and_sheds_far_first() {
        // Comfort (tier 0) with user_drop=1: nearest stays 3, far drops by 1.
        assert_eq!(apply_governor_band(3, 1, 0), 3);
        assert_eq!(apply_governor_band(2, 1, 0), 1);
        assert_eq!(apply_governor_band(1, 1, 0), 0);

        // Warm (tier 1) even with user_drop=0: nearest stays 3, mid/far shed by 1.
        assert_eq!(apply_governor_band(3, 0, 1), 3);
        assert_eq!(apply_governor_band(2, 0, 1), 1);
        assert_eq!(apply_governor_band(1, 0, 1), 0);

        // Pressure (tier 2): nearest drops 1, far drops 2.
        assert_eq!(apply_governor_band(3, 1, 2), 2);
        assert_eq!(apply_governor_band(2, 1, 2), 0);

        // Emergency (tier 3): all bands drop 2 to stop Shared RAM spill.
        assert_eq!(apply_governor_band(3, 0, 3), 1);
        assert_eq!(apply_governor_band(2, 0, 3), 0);
    }

    #[test]
    fn governor_hysteresis_prevents_tier_oscillation() {
        let budget = 6400u64 << 20; // 6400 MB (target = 6000 MB)
        let f = |used_mb: u64| Figures { budget, system: budget, used: used_mb << 20 };

        // Enter Warm at 5650 MB (target - 350 MB >= target - 384 MB)
        assert_eq!(next_governor_tier(0, f(5650), 0), 1);
        // Dropping slightly to 5550 MB stays in Warm (hysteresis floor = 5488 MB)
        assert_eq!(next_governor_tier(1, f(5550), 0), 1);
        // Dropping below 5488 MB returns to Comfort
        assert_eq!(next_governor_tier(1, f(5400), 0), 0);
        // Crossing target (6010 MB) enters Pressure
        assert_eq!(next_governor_tier(1, f(6010), 0), 2);
        // Slight dip to 5920 MB stays in Pressure (hysteresis floor = 5872 MB)
        assert_eq!(next_governor_tier(2, f(5920), 0), 2);
        // Crossing 6220 MB (budget - 180 MB) enters Emergency
        assert_eq!(next_governor_tier(2, f(6220), 0), 3);
        // Normal Windows WDDM UPLOAD/READBACK non-local baseline (~1020 MB) must NOT
        // lock Comfort/Warm VRAM (5200 MB of 6400 MB) into Tier 2/3.
        assert_eq!(next_governor_tier(0, f(5200), 1020 << 20), 0);
        assert!(!is_real_vram_spill(f(5200), 1020 << 20));
        // Real spill: local >= target (6010 MB) + shared >= 1536 MB -> Tier 3 Emergency.
        assert_eq!(next_governor_tier(0, f(6010), 1550 << 20), 3);
        assert!(is_real_vram_spill(f(6010), 1300 << 20));
        // Extreme shared spike (>= 1792 MB) escalates to Tier 3 regardless of local.
        assert_eq!(next_governor_tier(0, f(5200), 1800 << 20), 3);
        assert!(is_real_vram_spill(f(5200), 1700 << 20));
    }
}
