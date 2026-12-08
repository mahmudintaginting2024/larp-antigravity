# Larp - Antigravity

**This repository contains source code only — no game files, binaries, keys, secrets, or commercial assets.**

## Overview
`Larp - Antigravity` is an open-source fork of [`larpcity/larp`](https://github.com/larpcity/larp), designed to study performance telemetry, shader optimization, and memory management within the D3D12 compatibility layer. This fork is licensed under **GPL-3.0-or-later** (see [`LICENSE`](../LICENSE)).

## Version Archive (Branches & Tags for Study & Rollback)

### `v0.1` (Branch: `antigravity-v0.1`, Tag: `v0.1`)
- **Base Commit:** `ed3d31d` (post-`v1.1.12`)
- **Key Modifications:**
  - PR `#432`: Exact `wave32` tiled shadow & hair shader lowering.
  - PR `#1537`: Lock-free `bufobj.rs` per-heap bounds fast path & zero-`Arc` `in_one`.
  - `crates/larp-gpu/src/telemetry.rs`: Zero-overhead telemetry module (`Larp-Antigravity-0.1.0`).
- **Checkout / Rollback:**
  ```bash
  git checkout v0.1
  ```

### `v0.2` (Branch: `antigravity-v0.2`, Tag: `v0.2`)
- **Base Commit:** Rebased onto `larpcity/larp` CNF `main` @ `5807999` (242 upstream commits post-`v1.1.12`), including:
  - PR `#1858`: Deterministic Windows NVIDIA static sampler ordering (permanent square-shadow fix across restarts).
  - PR `#1450`: WDDM 4-tier VRAM residency priorities (`residency.rs`).
  - PR `#1717`: Shared 16 MiB slab allocator for small GPU-owned host copies (`ownedslab.rs`).
  - PR `#2100`: `mimalloc` v3 global allocator.
  - PR `#2007`: `warm-manifest-v1.bin` pipeline warm manifest, seeded catalog index, cached root signatures, and worker priority boosts.
  - PR `#1448`: Zero-alloc `execute_own` fast path & redundant backbuffer barrier removal.
  - PR `#2233`: 27% (`wave32`) / 34% (`wave64`) faster bit-exact shader translation.
  - PR `#1691`: Wave32 reflection/probe fixes.
- **Custom Additions:**
  - `crates/larp-gpu/src/telemetry.rs`: Zero-overhead telemetry module (`Larp-Antigravity-0.2.0`), wired safely via `host_if_initialized()` and `cfg!(test)` isolation.
- **Checkout / Rollback:**
  ```bash
  git checkout v0.2
  ```

### `v0.3` (Branch: `antigravity-v0.3`, Tag: `v0.3`)
- **Base Commit:** Rebased onto `larpcity/larp` CNF `v1.2.4` @ `709f863` (**10 upstream commits above `v0.2`**, **`Cache: NONE`** — zero shader/pipeline cache invalidation when upgrading from `v0.2`), including:
  - PR `#1230` (`d964563`): Skip submitting untouched empty command lists.
  - PR `#1557` (`54bf91a`): Deduplicate redundant fixed-function state calls & avoid unnecessary depth-bounds `QueryInterface` (`QI`) calls.
  - PR `#2537` (`7d92e86`): Fix big-block allocator reallocation entry handling.
  - PR `#2761` (`de9b7f4`), `#1453` (`4541604`), `#2288` (`709f863`): Stability, copy-stat, and fence refinements.
- **Custom Additions & Tuning Presets:**
  - `crates/larp-gpu/src/telemetry.rs`: Zero-overhead telemetry module (`Larp-Antigravity-0.3.0`), wired safely via `host_if_initialized()` and `cfg!(test)` isolation.
  - **Pause/Map/Settings Streaming Starvation Fix (`#846` / `#2026`):** Raised recommended `--stream-budget` from `2200` MB to `2800` MB with `LARP_KEPT_MIPS_MB=512` (restoring default preload thread count for 16 GB RAM systems) to eliminate pager refusal loops when opening Pause/Map/Settings.
  - **8 GB RTX 4060 Balanced 60-FPS Preset (`docs/presets/`):**
    - [`docs/presets/rtx4060-8gb-balanced-settings.ini`](presets/rtx4060-8gb-balanced-settings.ini): Balanced CPU draw-call & GPU shader load preset (`1920x1080` + DLSS Quality `1280x720` internal + DLSS FG 2x + Reflex Boost; `lod_scale=0.5`, `grass_lod=0.5`, `small_cull_threshold=2`, `vehicle_hd_count=2`, `bvh_quality=low`, `volumetrics_quality=low`, `water_reflection_res=512x256`). Intentionally keeps `global_illumination_quality = default` and `lighting_quality = default` to avoid upstream `#2627` shimmering, and uses exact `16:9` multiples (`1280x720`) with `upscaler_sharpening = off` to mitigate night-time haloing (`#1816`).
    - [`docs/presets/americaslauncher-v0.3-nvidia.json`](presets/americaslauncher-v0.3-nvidia.json): Ready-to-use AmericasLauncher runner configuration template (replace `<RUNNER_DIR>` with your extracted runner folder).
- **Checkout / Rollback:**
  ```bash
  git checkout v0.3
  ```

### `v0.4` (Branch: `antigravity-v0.4`, Tag: `v0.4`)
- **Base Commit:** Built cleanly atop `v0.3` (`larpcity/larp` CNF `v1.2.4` @ `709f863`, **`Cache: NONE`** — zero shader/pipeline cache invalidation when upgrading from `v0.2`/`v0.3`).
- **Blueprint Realization (All 6 Remaining Architecture Items):**
  - **True Async Compute Queue (`LARP_ASYNC_COMPUTE=1`, opt-in):** Dedicated hardware `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue (`queues.rs`), separate compute command allocators (`allocators.rs`) & idle compute list pool (`list.rs`), plus automatic D3D12 enhanced barrier sanitization (`barriers.rs`) stripping graphics-only sync/access/layout states.
  - **Single Memory-Mapped Pipeline Pack (`pipelines.lib`, `LARP_PIPELINE_PACK=1` default ON):** Win32 `CreateFileMappingW`/`MapViewOfFile` (`pipeline/pack.rs`) providing O(1) zero-syscall reads with BLAKE3-16 validation, crash-safe append-only writes, and automatic background migration from legacy loose `.blob` files.
  - **Adaptive Per-Distance 8 GB VRAM Mip Governor (`LARP_VRAM_GOVERNOR=1` default ON):** Hooks camera-distance `stream_band` (`cardmem.rs` + `apps/larp/src/hooks.rs`) with 4-tier VRAM pressure + 128 MiB hysteresis — keeps nearest textures (`band 3`) sharp in Comfort/Warm tiers while shedding distant mips first to prevent Shared RAM spill.
  - **HDR NaN/Inf/Negative Sanitizer (`NIS_Scaler.h`):** Guards `NIS_HDR_MODE_LINEAR` against non-finite/negative night water-edge pixels (`#1816`/`#577` mitigation).
  - **Telemetry v0.4 (`Larp-Antigravity-0.4.0`):** Dynamic `nvml.dll` sensors (`nvml.rs`: temp/power/clock/throttle), Win32 `GetProcessIoCounters` disk `io_mb_s`, LOD band distribution, BVH build/refit counts, XMA audio underruns, DirectStorage store throughput, queue submit stats, and Top-10 hotspot pipelines in `session_summary.json`.
  - **Hardware Capability Probe (`capabilities.rs`) & RT Build Mode (`LARP_RT_BUILD_MODE`):** Live D3D12 feature checks (Raytracing Tier, Mesh Shader Tier, Enhanced Barriers, `nvngx_dlssd.dll`, NVML) + opt-in RT build hints (`default` | `fast_trace` | `fast_build`). *(Honest scope note: Full DLSS-RR G-Buffer hijack, SER `NvHitObject`, and OMM alpha-micromap baking remain long-term v2.0 research requiring proprietary render-graph reverse engineering.)*
- **Checkout / Rollback:**
  ```bash
  git checkout v0.4
  ```

### `v0.5` (Branch: `antigravity-v0.5` & `main`, Tag: `v0.5`)
- **Base Commit:** Built atop `v0.4` (`larpcity/larp` CNF `v1.2.4` @ `709f863`, **`Cache: FULL 1×`** — triggers one automatic shader/pipeline cache rebuild on first launch due to `PR #2811`, `PR #2187`, and `PR #3251`).
- **Permanent Interior Black-Flicker Fix (Fase 5.2 — `#433` / `#1938` / `#2637`):**
  - **PR `#2811` (Primary Fix):** Adds a host-supplied dynamic-zero dword (`USER_ZERO`) to every graphics-stage user-data row read on Windows NVIDIA hosts, eliminating NVIDIA's stale constant `cbufferLoadLegacy` mesh-shader pixel pipeline bug with **zero FPS loss**.
  - **PR `#2187` (`slotfree` + `t255` `SFENCE` Guard):** Holds freed buffer and non-registry view slots in `slotfree` until GPU work completes, preserves null descriptor kinds, writes `SLOT_STRIDE_CBV` to `t255`, guards `ResourceHeap` buffer loads against null/texture slots, and orders write-combined stores with hardware `SFENCE` (`wc_store_fence`).
  - **PR `#3196` & `#3033`:** Converts lingering sampler records in recycled view heaps to null views (fixes AMD `amdxc64.dll` fault) and retains `FenceRef` across `Held`/`Late` fence waits & signals (prevents fence UAF).
  - **PR `#2665` (`LARP_SETTLE_AT_PRESENT=0`):** Opt-in safety fallback settling flights at present (default OFF / 0 overhead, listed in `RUNTIME_ONLY` so toggling preserves the warm manifest).
  - **PR `#3251` (SSR 4×4 Square Fix):** Reciprocal rounding correction (`v_rcp_f32`) so SSR reflections stop quantizing into 4×4 squares.
- **Visual Clarity, Ray Tracing, CPU/GPU Overlap & 8 GB VRAM Stability (Fase 5.1 + 5.1-r2):**
  - **Opt-in DLSS Ray Reconstruction (`LARP_RR=1`, `PR #930` + anti-`#2561` clamp):** Full `NGX_FEATURE_SUPER_SAMPLING_DENOISING` integration with G-buffer MRT extraction, synthetic HDR reactive mask, and specular `f0sq` / hit-distance clamps (requires `bin/dlss/nvngx_dlssd.dll`).
  - **PR `#2814` Split BVH Build (`LARP_RT_STATIC_FAST_TRACE=1`):** Upgrades static non-updateable BLASes to `PREFER_FAST_TRACE` while keeping dynamic TLAS and updateable/refit BLASes on `PREFER_FAST_BUILD` for faster foliage/urban frames.
  - **Hybrid BCPack AVX2 SIMD (`PR #1881`) & DirectStorage Scratch Reuse (`PR #1544`):** Faster asset streaming decompression with reduced allocation churn.
  - **CPU-GPU Overlap & Descriptor Throughput (`PR #2606`, `#3043`, `#3326`, `#2640`, `#1864`, `#2478`, `#1209`):** Draw scratch reuse & bind early-exit, zero-clone `ExecuteIndirect`, `sendprep.rs` CPU-GPU overlap, and O(ended) descriptor slot sweeping (safely gated with `slotfree`).
  - **Anti-Outline & Exact 16:9 Grid (`PR #1416`, `LARP_CLEAN_RENDER_GRID=1`, visibility-buffer NaN fixes):** IEEE-754 `asuint` NaN sanitizer in `NIS_Scaler.h` + `dlss.rs` scalar sanitizer, visibility-buffer NaN fixes (`b96880482a17f632`, `c4183d3cbee28e8e`), and exact 16:9 render grid (`1024×576` Balanced) eliminating sunset purple/blue water-edge halos (`#1269`/`#1816`).
  - **WDDM-Aware Shared-Spill VRAM Governor v0.5 & AMD 4 GiB Guard (`f5642cc`):** Accounts for Windows ~1 GB `NON_LOCAL` baseline (`UPLOAD`/`READBACK`) in `cardmem.rs`/`mips.rs`/`telemetry.rs`, auto-evicts kept mips under real spill, adds `byteviews.rs` 4 GiB saturation & null SRV guard, full NVML throttle bitmask decode, and DXR 1.2 + SER probe.
- **PC Keyboard & Mouse Controls (`5e7f1b6`):**
  - Classic PC `controls.ini` profile with `R = right_stick_drag` (trunk/car-theft puzzle drag) and configurable **4.5 s** camera auto-center idle hold (`LARP_VEHICLE_AUTO_CENTER=auto`, `LARP_VEHICLE_AUTO_CENTER_DELAY=4.5`) for both vehicles and on-foot (`F8` cycle).
- **Updated `v0.5` 60-FPS Cap Presets (`docs/presets/`):**
  - [`docs/presets/americaslauncher-v0.5-nvidia.json`](presets/americaslauncher-v0.5-nvidia.json) & [`docs/presets/americaslauncher-v0.5-amd.json`](presets/americaslauncher-v0.5-amd.json) (`LARP_FRAME_RATE=60`, `LARP_UPSCALER_SCALE=balanced`, `LARP_CLEAN_RENDER_GRID=1`, `LARP_RT_STATIC_FAST_TRACE=1`, `LARP_SETTLE_AT_PRESENT=0`).
- **Telemetry:** `Larp-Antigravity-0.5.0`.
- **Checkout / Rollback:**
  ```bash
  git checkout v0.5
  ```

## Zero-Overhead Telemetry Module
Located in `crates/larp-gpu/src/telemetry.rs`, this module provides structured runtime diagnostics without impacting frame rendering:

- **Non-blocking I/O:** Uses a bounded `sync_channel` with `try_send` to offload JSON formatting and disk writes to a dedicated `larp-telemetry` background thread.
- **Outputs:**
  - `telemetry.jsonl`: 5-second periodic samples + automatic stutter snapshots (> 50 ms) with `stall_cause` classification.
  - `session_summary.json`: End-of-session aggregate metrics (average FPS, 1% & 0.1% lows, peak VRAM & shared GPU memory, stutter counts, peak draws).
- **Environment Controls:**
  - `LARP_TELEMETRY=0` disables telemetry collection.
  - `LARP_TELEMETRY_DIR=<path>` overrides the output directory.

## Build & Verification

```bash
# 1. Switch to the desired version
git checkout v0.5   # or: git checkout v0.4 / v0.3 / v0.2 / v0.1

# 2. Run telemetry & shader unit tests
cargo test -p larp-gpu --lib telemetry
cargo test -p larp-shader

# 3. Build the release binary
cargo build --release -p larp
```

## Security & Repository Hygiene
The repository `.gitignore` is hardened to prevent accidental commits of sensitive or disallowed files:
- Blocks `.env` files, private keys, API tokens, and credential files.
- Excludes runtime logs, telemetry dumps, shader/pipeline caches, and save directories.
- Excludes vendored crates (`/vendor`), build artifacts (`/target`), and compiled/proprietary binaries.
