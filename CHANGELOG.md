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

## [1.0.9] - 2026-12-13

### Added

- Rich bilingual `ZRAM & CASCADE ENGINE` panel in `ramshared top` whenever no GPU VRAM cache surface or history is active (such as integrated-GPU/UMA hosts, CPU-only VMs, or origin-only deployments), replacing the empty `not measured` VRAM cache grid with live ZRAM compression bars, allocator (`zsmalloc`) overhead, `same_pages`/`huge_pages` anatomy, spill-pump posture, Tier 1/2/3 summaries, and RamShared safety guards (#51).
- Live kernel ZRAM CPU utilization telemetry (`ZramCpuObservation` from unprivileged `/sys/block/zram*/stat` counters, emitted in `ramshared monitor --jsonl` and rendered in `ramshared top` with host %, 1-core %, sparkline, read/write MiB/s, and per-op `µs/op` compression/decompression latency) (#51).
- Native `--memory-max-mb <64-65536>` stress flag in `ramshared stress`, writing `memory.high` (75%, floored at 32 MiB) and `memory.max` (100%) directly inside the isolated `ramshared-stress-<pid>` leaf cgroup so three-tier saturation runs need no external `systemd-run` wrapper (#51).
- `vm.page-cluster = 0` in `packaging/systemd/99-ramshared-performance.conf` together with `ramshared check` / `doctor` detection, warnings, recommendations, JSON/TTY reporting, and a live `zram compression` efficiency line in `ramshared status` TTY (#51).

### Fixed

- Tightened `HEARTBEAT_FRESHNESS_URGENT` from `3 s` to `1.5 s` in `ramshared-block`, flushed due telemetry ticks in `ramshared-wsl2d::nbd_runtime::drive_nbd_loop` before every worker-pool job submission, and added throughput-capped adaptive spill micro-batching (`EffectiveSchedule::for_utilization_and_rate`, bounding cycles to `last_effective_mib_per_s * 2 s`) to keep GPU telemetry fresh under simultaneous Tier 2/Tier 3 VHDX contention (#51).
- Switched post-wave SHA-256 verification in `ramshared stress` to streaming verify-and-drop (`verify_and_drop_chunks_sha256`), bounding readback RSS to a single chunk instead of faulting an entire multi-GiB wave back into RAM at once (#51).
- Cross-checked installed Vulkan ICD manifests against live DRM PCI vendor IDs (`/sys/class/drm/card*/device/vendor`) and WSL2 `/dev/dxg`, eliminating false-positive hardware Vulkan admission and contradictory `GPU: unavailable (ready)` TTY lines on GPU-less and integrated-GPU-only hosts (#51).
- Fixed `ramshared top` `NOW` footer `zram_ratio_line()` parity so fully spilled zero-resident ZRAM displays `zram 0 B` instead of `not measured` (#51).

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
