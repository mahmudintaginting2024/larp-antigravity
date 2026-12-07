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

### `v0.3` (Branch: `antigravity-v0.3` & `main`, Tag: `v0.3`)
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
git checkout v0.3   # or: git checkout v0.2 / v0.1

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
