# Changelog
<!--
Author: Emerson Busson
Email: emersonbusson@gmail.com
GitHub: https://github.com/emersonbusson
LinkedIn: https://www.linkedin.com/in/emersonbusson
Source: https://github.com/emersonbusson/vramshared
File: CHANGELOG.md
-->

All notable changes to RamShared are documented in this file.
The project adheres to Semantic Versioning (`MAJOR.MINOR.PATCH`).

## [1.0.9] - 2026-12-21

### Added

- Live AMD/WSL2 DirectX 12 carve-out Tier 2 VRAM cache activation in `ramsharedd`'s isolated GPU worker (`D3d12CarveoutVramProvider`, `SharedLiveD3d12Ops`, reconciled `max(768 MiB, 40%) + 32 MiB` carve-out reserve floor capped at `<= 512 MiB`, eager HLSL `cs_6_0` DXIL compute LZ4 pipeline initialization, and `250 ms` compute codec deadline) as a strict fallback below CUDA and Vulkan (#59).
- Explicit opt-in `ramshared up --coexist-foreign-zram` (requiring `--zram 0 --accept-wsl2-nbd` in swap posture) pinning pre-existing foreign `/dev/zram*` devices as immutable `preserved_foreign_zram` in `LifecycleBinding` so Tier 2 `/dev/nbd0` activates strictly between foreign ZRAM and fallback swap and `ramshared down` detaches only `/dev/nbd0` and `ramsharedd` without touching foreign ZRAM (#59).
- Isolated AMD/WSL2 DirectX 12 carve-out placement verification (`HostPlacementAuthority::from_verified_probe`, `PlacementVerificationEvidence`, 5-tuple DXGI host LUID correspondence, and locale-invariant Windows WDDM `Dedicated Usage` / `Shared Usage` segment observation) gated behind `d3d12::open_verified` while keeping legacy `d3d12::open` permanently fail-closed (#58).
- Signed HLSL `cs_6_0` DXIL GPU compute shaders (`ramshared_lz4_compress_cs`, `ramshared_lz4_decompress_cs`) and `D3d12ComputeLz4Codec` (`d3d12-compute-lz4`) with bit-exact CPU LZ4 + IEEE CRC32 interoperability and isolated non-swap-mutating `ramshared bench --gpu-d3d12 [--mib 64..=512] [--mode compute|copy|both] [--json]` qualification (#58).
- Live foreign standalone ZRAM predecessor observation and pre-publication revalidation inside `CustomerTransitionGuard`, enabling zero-feel inactive upgrades (`--allow-legacy-zram-predecessor --no-enroll --no-activate`) and unattended `--auto-update` runs on inactive hosts without running `swapoff` on occupied foreign `/dev/zram0` (#55).
- Installed release version display, exact AMD Radeon Vega APU model + PCI GPU/board identification (`Adapter:` / `Board:`), live read-only Windows host WDDM VRAM/engine bars, accurate `carveout-igpu` safety floor (`~845 MiB` on `2.0 GiB` carve-out), and `RamShared D3D12 worker` labeling in `ramshared top` in English and Portuguese (Brazil) (#57, #59).

### Fixed

- Fixed `ramshared top` standalone-ZRAM standby presentation (calm yellow `STANDBY` header with honest `inactive (daemon off)` status while keeping red `BLOCKED` with explicit `blocked_cause` for real faults), width-responsive `ZRAM & CASCADE ENGINE` rows eliminating orphan text wraps, and sub-millisecond `0.0µs/op` ZRAM latency guards (#59).
- Added backward-compatible custody-checked WSL host-memory fallback in `swapoff_headroom` strictly when an authenticated `vsock_leased` daemon's older Windows host service omits `host_memory` (`null`), unblocking `down --plan`, `down`, and `--auto-update` without weakening stale or unleased refusals (#59).
- Initialized `D3D12VramProvider::from_ops` strictly above the underlying fence's already-completed value (poisoning immediately on `FENCE_DEVICE_REMOVED_SENTINEL`), eliminating premature DMA fence completions after placement canary probes (#58).
- Added bounded transient network retries in `scripts/ci/check-kernel-checkpatch.sh` and normalized all public `Source:` header URLs across the repository to `https://github.com/emersonbusson/vramshared` (#55, #58).
- Refreshed `README.md` with a problem-first introduction, explicit GPU-to-GPU pooling disambiguation, read-only pre-flight quickstart, and candid hardware fit matrix (#56).

## [1.0.8] - 2026-12-07

### Added

- Intelligent fail-closed lifecycle presentation in `ramshared top` (`NOT INSTALLED` cyan setup view, `IN PROGRESS` / `UPGRADING` cyan live operation banner, `STANDBY` / `STOPPING` yellow state, and `HEALTHY` green dashboard), replacing alarming red `BLOCKED` and `not measured` screens before or during installation while strictly preserving red `BLOCKED` verdicts on ghost swap, stale samples, and faulted stress or benchmark runs (#49).
- Best-effort per-epoch cold-page `zstd` recompression (`type=idle threshold=2048` with `EINVAL` fallback to `type=idle`) in the ZRAM spill pump whenever the kernel exposes `CONFIG_ZRAM_MULTI_COMP` (`/sys/block/<zram>/recompress`) (#49).
- Redesigned `ramshared menu` command hub with dark-slate, Rust amber, cyan, and emerald developer styling, grouped sections (`OBSERVE`, `DIAGNOSE`, `OPERATE`, `SYSTEM`) with hit-tested mouse row mapping, structured `COMMAND` / `WHAT IT DOES` / `WHEN TO USE` / `CASCADE ARCHITECTURE` inspector cards, and keycap footer in English and Portuguese (Brazil) (#49).

### Fixed

- Added urgent GPU worker heartbeat yielding (`HEARTBEAT_FRESHNESS_URGENT = 3 s` inside the `5 s` freshness window) in `ramshared-block` and pre-inline due status publication in `ramshared-wsl2d`, eliminating transient `gpu_*_telemetry_invalid_or_stale` ticks during sustained NBD writeback (#49).
- Switched the adaptive ZRAM spill pump from 128/256 MiB bursts to responsive micro-batches (`16 MiB` @ `1 s` elevated, `24 MiB` @ `500 ms` saturated, `256`-page floor), cutting `writeback_p99_ms` from `7,361 ms` to `3,988 ms` (`-45.8%`) with zero slow-cycle stalls (#49).
- Subtracted deduplicated ZRAM `same_pages * 4096` alongside `backed_data_bytes` when calculating resident ZRAM bytes in `ramshared top`, preventing fully spilled ZRAM with zero/same-filled pages from displaying `zram: not measured` (#49).

## [1.0.7] - 2026-12-07

### Added

- Interactive Command Hub (`ramshared menu [--lang en|pt-BR]`) providing a single discoverable terminal interface to browse, filter (`/`), toggle language (`l`), hover/scroll/click with mouse or navigate with keyboard (`↑`/`↓`, `j`/`k`, `PageUp`/`PageDown`, `Home`/`End`, `Tab`/`BackTab`, `Enter`), and execute RamShared commands via unique single-letter hotkeys with strict `[y]` confirmation on mutating actions, zero shell expansion, zero-subprocess header refreshes, and fail-closed non-TTY refusal (exit `2`).
- Scannable ANSI TTY formatting (`tty_format`) for `status`, `check`, `doctor`, `down --plan`, `swap-rebalance --plan`, and `service status` when attached to an interactive terminal (honoring `NO_COLOR=1` while preserving byte-identical plain text on pipes and `--json`).
- Full crates.io packaging metadata (`publish = true`, explicit workspace dependency versions, descriptions, categories, and docs.rs links) across all workspace crates (`cargo install ramshared-cli`).

### Fixed

- Non-fatal read-only observer subprocess containment (`run_capture_command_nonfatal`, `OBSERVER_REAP_GRACE = 2 s`, `ReturnErrorController`) wired across read-only `systemctl` / `nvidia-smi` / inventory probes so transient observer reap delays under `EMERGENCY` memory/swap pressure degrade gracefully instead of aborting `ramshared top` with exit code `125` and skipping terminal restoration.
- Passed unlocked `stdout`/`stderr` handles in `ramshared-cli/src/main.rs` so multi-threaded interactive commands launched from `ramshared menu` cannot deadlock on a held `StdoutLock`.

### Security & Dependencies

- Resolved all 57 CodeQL static-analysis findings at the root: replaced stack zero-init nonce buffers with `MaybeUninit` in `ramshared-ipc::random_nonce()` and moved `gpu_catalog` integration tests to OS CSPRNG nonces; eliminated cleartext logging of raw partition identifiers in `ramsharedd` and renamed internal block-device ID / capture fields to avoid PII-taint collisions while preserving CLI/JSON contracts; standardized zero-argument Windows StorPort C prototypes to ISO C `(void)`; and removed dynamic `ref:` checkouts from `.github/workflows/release-packaging.yml` so every release job checks out the immutable workflow commit and verifies `HEAD` explicitly.
- Updated workspace dependencies (`sha2` `0.11.3`, `io-uring` `0.7.17`, `windows-sys` `0.101.0`, `serde_json` `1.0.157`, `libc` `0.2.191`, `rustix` `1.1.6`, `toml` `1.2.3`).

## [1.0.6] - 2026-12-06

### Added

- Multi-wave fill-and-drain stress testing (`--waves`, `--drain-sec`, `--entropy-profile compressible|mixed|realistic`) with end-to-end cryptographic SHA-256 readback verification across all three memory tiers (#46).
- Continuous `poll(2)` host GPU catalog streaming thread in `ramsharedd` so multi-adapter WDDM process bursts never stall the main loop or evict active adapters (#46).
- Two-phase ZRAM spill pump (`huge` incompressible pages before aged `idle` pages within a single bounded per-tick budget) unified through `spill_pump::plan()` (#46).
- Producer-to-consumer JSON schema round-trip contract test suite covering status, supervisor, and hardware-health envelopes (#46).
- Live `ramshared top` terminal demo GIF, effective memory multiplication table, and refreshed admin-guide CLI documentation (#46).

### Fixed

- Calibrated WDDM GPU codec deadlines (`120 ms` codec / `180 ms` cache read / `350 ms` IPC) with spin-then-yield pacing to eliminate spurious CUDA/PTX LZ4 timeouts under host contention (#46).
- Calibrated the control-plane reserve floor (`2 GiB` minimum / `total / 4` above `8 GiB`) to remove false-positive critical pressure alerts on `8–12 GiB` WSL2 guests while preserving `4 GiB+` reserves on larger hosts (#46).
- Bounded writeback stress admission in `pressure_refusals()`, hardened `read_hardware_health()` fail-closed checks on contradictory `clean` records with nonzero hardware fault counters, and replaced unbounded `mpsc::channel()` queues in `ramshared-winsvc` with bounded `sync_channel(1)` (#46).
- Hardened `ramshared-host-gate.service` ordering (`Wants=/After=ramshared-cascade-health.service`), stabilized `ramshared top` GPU process panel rendering (explicit `RamShared CUDA worker` row, 6 s smoothed WDDM host PIDs, fixed panel height), and replaced misleading `zram: not measured` text with honest `0 B resident` / `0 B in RAM` wording (#46).

## [1.0.5] - 2026-11-27

### Added

- Opt-in selectable Hyper-V pooled VRAM read cache (`RSCP` v1 over `AF_VSOCK` / `AF_HYPERV` port `2762`, `ramshared-pooled-cache`, `ramshared setup cache-mode stage --mode pooled`, and `hv_storvsc` storage discovery), keeping `Independent` as the default profile while enforcing host RAM and GPU VRAM reserves (#35).

### Fixed

- Raised the 7-day hardware-health journal boot-scan ceiling from 8 to 32 boots while continuing to fail closed on overflow or any machine-check event, and hardened WSL boot-canary scripts (#33).
- Enforced single-component release-name path confinement across installer transition pending records, selector effect journals, and transaction reconciliation, binding rollback cleanup to the durable stage journal (#34).

## [1.0.4] - 2026-11-27

### Added

- Signed same-series patch update acquisition and staging (`v1.0.x`) using verified digests and detached OpenPGP signatures (#30).
- Interactive update wake trigger from installed `ramshared top` with fail-closed enrollment path preparation (#31).
- Live swap-drain context and measured package installation progress banners in `ramshared top` during upgrades (#29).

## [1.0.3] - 2026-11-27

### Added

- Authenticated per-engine GPU and hardware video encode/decode activity in `ramshared top` (#27).
- Hosted Windows runtime CI qualification (#17).

### Fixed

- Preserved GPU worker exit diagnostics and reported worker codec deadlines before exit (#16, #23).
- Distinguished cache read timeouts from disconnects and preserved IPC heartbeats when GPU observations expire (#12, #13).
- Reported accurate resident ZRAM compression during writeback, observed the unbounded native cgroup hierarchy root, and bound writeback tiers in pressure evidence (#14, #20, #21).
- Preserved cascade and zram/NBD startup custody across upgrades, explained managed workload admission privileges, and hid update notices in standalone clients (#18, #19, #24, #25).
- Ignored HCS VM rows without running-state proof during automatic routing, isolated authority-only Windows installs from StorPort storage state, and bound the Arch `PKGBUILD` source archive to the checked-in commit (#15, #22, #26).

## [1.0.2] - 2026-11-25

### Fixed

- Show the busiest measured NVIDIA engine in the GPU panel, including video
  encode and decode when NVML supplies them.
- Keep cache history visible during worker recovery and explain GPU-only
  telemetry delays without changing the reported swap protection state.
- Preserve cascade activation across Linux upgrades and start release packaging
  automatically after CI and Security pass on the release commit.

## [1.0.1] - 2026-11-24

### Fixed & Security

- Upgraded `rustix` `1.1.4` -> `1.1.6` to resolve `RUSTSEC-2026-0486` (zero-length xattr buffer unsoundness).
- Made `cascade_io` daemon fixture and `package_trust` failing verifier fixture portable across Ubuntu 26.04 multicall `uutils` coreutils.
- Updated `scripts/ci/check-kernel-sparse.sh` to invoke `kbuild` (`make C=2`) against modern Linux 7.0+ kernel headers.
- Provisioned `checkpatch.pl` in guest-safety CI and scoped `.gitleaks.toml` allowlists to synthetic sequential test GPU UUIDs.

## [1.0.0] - 2026-11-24

### Added

- Unified interactive Setup & Configuration Assistant (`ramshared config wizard [--json]`,
  `ramshared setup wizard [--json]`, and `w` inside `ramshared config`) implemented in safe Rust.
- Read-only kernel capability prober (`CONFIG_ZRAM_MULTI_COMP`, `CONFIG_ZRAM_BACKEND_LZ4`,
  `CONFIG_ZRAM_BACKEND_ZSTD`, `CONFIG_ZRAM_TRACK_ENTRY_ACTIME`, `CONFIG_LRU_GEN`, `CONFIG_PSI`,
  `CONFIG_BLK_DEV_UBLK`, `CONFIG_ZRAM_WRITEBACK`) with `O_NOFOLLOW` descriptor custody.
- Adaptive ZRAM secondary recompression (`recomp_algorithm=zstd`) when the booted kernel
  advertises `CONFIG_ZRAM_MULTI_COMP` and Zstd backend support.
- Full SemVer release ordering (`v0.14.1` -> `v1.0.0` -> `v1.0.1`) across the native Rust
  updater and shell release helpers, refusing `-dirty`/`+dirty` candidates.
- Linux-kernel-standard `Documentation/` tree (`admin-guide`, `architecture`, `block`,
  `security`, `process`, and `ABI/fixtures`) and `MAINTAINERS`.

### Changed

- Kept Tier 2 VRAM cache active under `CRITICAL` host memory pressure instead of forcing a
  premature demote loop, reporting honest pause reasons when admission is temporarily gated.
- Lowered GPU runtime free-buffer margin from `640 MiB` to `256 MiB` with admission/abort
  hysteresis and post-CUDA-context re-clamp to eliminate allocation busy-loops on 6 GiB GPUs.
- Added pressure-aware adaptive ZRAM writeback spill pumping (`ramsharedd`).
- Bounded Windows host GPU catalog heartbeat probe cadence to `500 ms`.
- Updated WSL2 kernel builder defaults (`scripts/kernel/build-wsl-kernel.sh`) to enable
  LZ4/Zstd ZRAM backends, multi-compression (`CONFIG_ZRAM_MULTI_COMP`), and MGLRU (`CONFIG_LRU_GEN`).
