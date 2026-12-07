# vRamShared
<!--
Author: Emerson Busson
Email: emersonbusson@gmail.com
GitHub: https://github.com/emersonbusson
LinkedIn: https://www.linkedin.com/in/emersonbusson
Source: https://github.com/emersonbusson/vramshared
File: README.md
-->

vRamShared (CLI/daemon: `ramshared` / `ramsharedd`) is a hardware-accelerated
three-tier memory cascade and experimental Linux kernel block driver stack for
Linux and WSL2. It places idle GPU VRAM (with GPU-side CUDA/PTX LZ4
compression) as a volatile, bounded, write-through read cache between
compressed RAM (`zram`) and an authoritative SSD origin.

## Live Demo (`ramshared top` & `ramshared menu`)

https://github.com/user-attachments/assets/c3cab228-a013-40be-b0f2-78dc820f84ee

*Full `3m 48s` 1080p real-terminal capture (`v1.0.8-rc.2`, clean tree `0a30a61e`, 11.7 GiB WSL2 guest + NVIDIA RTX 2060 6 GiB VRAM):
fail-closed lifecycle states (`STANDBY` -> `NOT INSTALLED` -> live `IN PROGRESS` signed
installation banner -> `HEALTHY`), interactive `ramshared menu` in English and
Português (Brasil) with `/` live filter and confirmation modal, `ramshared top`
hotkeys (`[p]`/`[d]`/`[?]`/`[l]`), live 3-tier stress reaching `3,457 MiB` Tier 1 ZRAM
(`3.29:1`–`3.47:1`), `4.93:1` GPU CUDA/PTX LZ4 cache, `0` stale GPU telemetry ticks,
`3,584 MiB` SHA-256 bit-exact readback (`0` mismatches), and post-stress `ramshared status`
+ `ramshared down --plan [SAFE]`.
[Direct 1080p MP4 download](https://github.com/emersonbusson/vramshared/releases/download/v1.0.8/ramshared-v1.0.8-demo-1080p.mp4).*

<details>
<summary>Compact auto-playing preview (GIF, 2.2 MiB)</summary>

![RamShared v1.0.8 live lifecycle states, interactive command hub, and 3-tier cascade stress](assets/ramshared-top-demo.gif)

</details>

## Architecture

```text
Tier 1 (prio 200)   zram (compressed RAM: lzo-rle/lz4 + optional zstd multi-comp)
        |             bounded two-phase spill pump (huge incompressible -> idle cold)
        v
Tier 2 (writeback   ramsharedd (NBD / ublk block server + isolated GPU worker)
  or prio 100)      |- Volatile read-through GPU VRAM cache (CUDA/PTX LZ4 slab)
                    `- Authoritative SSD origin (4.0 GiB durable correctness boundary)
        |
        v
Tier 3 (prio -2)    OS / WSL2 fallback disk swap (last-resort overflow)
```

- **Fail-closed correctness:** Every dirty page persists to the authoritative
  SSD origin. GPU VRAM acts strictly as a volatile read-through accelerator
  that yields immediately when external GPU workloads or control-plane memory
  pressure need headroom.
- **Process-isolated GPU worker & CUDA/PTX LZ4 codec:** CUDA/NVML/Vulkan/DXG
  calls run inside a dedicated child worker with continuous `poll(2)` host GPU
  catalog streaming, urgent `3 s` heartbeat yielding inside the `5 s` freshness
  window, pre-inline status publication, and calibrated WDDM codec deadlines
  (`120 ms` codec / `180 ms` cache read / `350 ms` IPC), so sustained writeback
  or transient driver stalls never starve telemetry or block the block server.
- **Two-phase ZRAM spill pump & cold `zstd` recompression:** In `writeback`
  posture, `ramsharedd` uses responsive micro-batches (`16 MiB` @ `1 s`
  elevated, `24 MiB` @ `500 ms` saturated) to drain incompressible `huge` pages
  before aged `idle` pages and triggers per-epoch `CONFIG_ZRAM_MULTI_COMP` cold
  `zstd` recompression (`type=idle threshold=2048`), keeping Tier 1 dense and
  writeback tail latency bounded.
- **Swapoff-first teardown, live signed upgrades & lifecycle-aware TUI:**
  `ramshared down --plan` verifies resident RAM headroom before draining;
  `ramshared install` performs OpenPGP-verified live upgrades with swapoff-first
  drain, atomic release switching, and automatic flicker-free `ramshared top`
  in-place re-exec; `ramshared top` distinguishes `NOT INSTALLED`, `IN PROGRESS`
  / `UPGRADING`, `STANDBY` / `STOPPING`, and `HEALTHY` states while preserving
  strict fail-closed `BLOCKED` verdicts on real faults.
- **Safe Rust control plane:** `ramshared` and `ramsharedd` enforce
  `#![deny(unsafe_code)]` / `#![forbid(unsafe_code)]` with FFI confined to
  dedicated provider crates (`ramshared-cuda`, `ramshared-vulkan`, `ramshared-dxg`).

## Effective Memory Multiplication

Measured live on an **11.7 GiB WSL2 guest** (`6.18.64.1-microsoft-standard-WSL2`)
with an **NVIDIA RTX 2060 (6 GiB VRAM)** running `v1.0.8-rc.2` (`0a30a61e`,
`recomp_algorithm=#1: [zstd]`) during a `64.46 s` realistic-entropy stress wave
(`3,584 MiB` peak allocated, `60%` compressible, `25%` medium, `15%`
incompressible):

| Layer | Physical Footprint | Peak Logical / Absorbed | Measured Compression | Effective Memory / Acceleration Gain |
| --- | --- | --- | --- | --- |
| **Guest RAM** | `11.7 GiB` VM cap | Base working set (`55%` peak wave) | `1.00:1` | Control-plane guard protected host cleanly; returned to **`4.02 GiB`** (`4,120 MiB`) available RAM after `538.6 ms` buffer drop |
| **Tier 1 — ZRAM (`prio 200`, `lzo-rle` + `zstd` cold recomp)** | `1.00 GiB` host RAM (`1,027 MiB` `mem_used`) | **`3.38 GiB`** (`3,457 MiB`, `84%` of `4.0 GiB` tier) | **`3.29:1`** at peak (`3.47:1` @ `3.1 GiB`) | **`+2.28 GiB` net extra logical RAM** from `1.00 GiB` physical RAM (`132.0 MB/s` peak / `110.7 MB/s` avg) |
| **Tier 2 — GPU VRAM CUDA/PTX LZ4 + SSD Origin (`writeback`)** | `416.1 MiB` GPU VRAM slab (volatile) + `4.0 GiB` SSD origin | `106 MiB` written during wave (`108.5 MiB` backed, `311.3 MiB` cumulative NBD writes); peak **`417 MiB`** (`99%`) VRAM slab | **`4.93:1`** GPU CUDA/PTX LZ4 | Bounded `writeback_p99_ms = 3,988 ms` (`-45.8%` vs `v1.0.7`) at `10 MiB/s` effective writeback (`24,577` batched writes in wave, `0` codec timeouts, `0` stale telemetry ticks) |
| **Tier 3 — Fallback Swap (`prio -2`)** | `8.0 GiB` disk partition | **`740 MiB` -> `740 MiB`** (`9%`, **`0 MiB`** growth) | `1.00:1` | Last-resort overflow stayed untouched (`0.0 MB/s`, `0` premature spills) while Tier 1 + Tier 2 absorbed the full wave |

- **Combined addressable memory on this 11.7 GiB guest:** `11.7 GiB RAM + 4.0 GiB ZRAM + 8.0 GiB Fallback = 23.7 GiB` (`2.0x` raw VM RAM), plus `4.0 GiB` SSD-authoritative writeback backing accelerated by a `416 MiB` GPU CUDA/PTX LZ4 read-through cache.
- **Honest capacity boundary:** GPU VRAM is strictly a volatile read-through accelerator over the authoritative SSD origin and is never counted as durable swap capacity.

## Verified Hardware Qualification Summary

Host: WSL2 `6.18.64.1-microsoft-standard-WSL2` (`11.7 GiB` guest RAM, NVIDIA GeForce RTX 2060 6 GiB VRAM, `writeback` posture, `v1.0.8-rc.2`, clean source tree `0a30a61e`, `recomp_algorithm=#1: [zstd]`).

| Category | Metric | Measured Result |
| --- | --- | --- |
| **1. Workload & Capacity** | Active wave & tier residency | `3,584 MiB` peak realistic wave (`55%` RAM, `64.46 s`), `Tier 1 ZRAM: 3,457 MiB / 84%` (`3.29:1` at peak, `3.47:1` @ `3.1 GiB`), `Tier 2 VRAM slab: 417 MiB / 99%` (`4.93:1` GPU CUDA/PTX LZ4), `Tier 2 origin: 106 MiB` written in wave (`108.5 MiB` backed / `311.3 MiB` cumulative NBD writes), `Tier 3 fallback SSD: 740 -> 740 MiB` (`9%`, `0 MiB` growth) |
| **2. Speed & Transfer Latency** | Throughput & writeback tail | Tier 1 ZRAM `132.0 MB/s` peak (`110.7 MB/s` avg); Tier 2 spill pump `writeback_p99_ms = 3,988 ms` max (`3,546 ms` median, `-45.8%` vs `v1.0.7`) at `10 MiB/s` effective writeback (`9.5 MB/s` NBD peak); Tier 3 fallback SSD `0.0 MB/s` (`0 MiB` R/W); allocation latency `p50 = 0.0011 ms`, `p99 = 0.0025 ms`, `max = 0.0025 ms`; buffer drop `538.6 ms` |
| **3. Pressure & Stalls** | Freshness, discipline & recovery | `0/66` stale/invalid GPU telemetry ticks (`0` `UNAVAILABLE`), `consecutive_slow_cycles = 0`, `tier3_spill_with_free_upper_tiers = 0`, `kernel_d_state_hung_tasks = 0`; control-plane guard cleanly paused GPU cache at `2.11/2.92 GiB` reserve and auto-recovered to `Overall: HEALTHY` (`cache=ACTIVE`) |
| **4. Integrity & Stability** | End-to-end correctness & host safety | **SHA-256 bit-exact:** `28` chunks / `3,584.0 MiB` verified, **`0` mismatches**; GPU codec `0` timeouts, `0` integrity errors, `0` decode errors; `0` kernel faults in test window; `BINARY_MATCH=PASS`, `ok=true`, `topology_ok=true`, unchanged `boot_id` and container runtime PID — **Verdict: `PASS_ZERO_PANIC`** |

## Requirements

- Linux kernel >= 5.15 or WSL2 (Windows 10 19044+ / Windows 11)
- Optional custom kernel symbols for optimal tiering: `CONFIG_ZRAM_MULTI_COMP`,
  `CONFIG_ZRAM_BACKEND_ZSTD`, `CONFIG_ZRAM_TRACK_ENTRY_ACTIME`,
  `CONFIG_ZRAM_WRITEBACK`, `CONFIG_LRU_GEN`, `CONFIG_PSI`, `CONFIG_BLK_DEV_UBLK`
- Rust toolchain pinned in `rust-toolchain.toml` (when building from source)
- NVIDIA GPU with runtime CUDA/NVML driver (or compatible Vulkan 1.1+ adapter);
  operates origin-only without a GPU

## Quick Start

Install from crates.io or build the CLI and block tiering daemon from source:

```bash
cargo install ramshared-cli
# or build both CLI and daemon from source:
git clone https://github.com/emersonbusson/vramshared.git
cd vramshared
cargo build --release --locked -p ramshared-cli -p ramshared-wsl2d
```

Launch the **Minimal-Command Interactive Operations Hub** to browse, filter, and run diagnostics, plans, and `ramshared top` from one screen without memorizing flags:

```bash
ramshared menu
ramshared menu --lang pt-BR
```

Or run individual read-only readiness and monitoring commands directly:

```bash
ramshared check
ramshared doctor
ramshared status
ramshared top
ramshared stress --cascade --waves 3 --duration-sec 225 --drain-sec 18 --entropy-profile realistic
```

## CLI Command Reference

| Command | Purpose |
| --- | --- |
| `ramshared menu [--lang en\|pt-BR]` | Interactive command hub: browse, filter (`/`), toggle EN/PT-BR (`l`), and execute commands via single-letter hotkeys with `[y]` confirmation on mutating verbs |
| `ramshared install --plan` / `--approve-nbd-product-install ...` | Inspect or apply OpenPGP-signed sealed releases under `/opt/ramshared/releases/<ver>` with live swapoff-first drain |
| `ramshared config` / `config wizard` / `config plan` / `config benchmark` | Interactive resource editor, read-only 6-surface setup assistant, profile planning, and native storage benchmarking |
| `ramshared setup wizard` / `plan` / `apply` / `reconcile` | Native Linux prepared-origin planning and transactional setup |
| `ramshared check [--json]` / `doctor [--json]` | Fail-closed pre-flight admission gate and repair diagnostics |
| `ramshared up` / `boot` | Arm the 3-tier cascade (`zram` + `ramsharedd` NBD/ublk origin/VRAM cache + fallback swap) |
| `ramshared down --plan [--json]` / `down` | Read-only teardown headroom verification and strict swapoff-first cascade teardown |
| `ramshared status [--json]` | Snapshot of release coherence, tier occupancy, origin state, GPU cache state, and control plane |
| `ramshared top` | Interactive real-time TUI dashboard (English & `pt-BR` via `[l]`, pressure `[p]`, details `[d]`, flicker-free live upgrade re-exec) |
| `ramshared monitor [--jsonl] [--compact] [--once]` | Scriptable JSONL / plain-text telemetry stream and heartbeat publisher |
| `ramshared stress` / `bench` | Multi-wave fill-compress-verify-drain stress governor with `--waves`, `--drain-sec`, `--entropy-profile`, and SHA-256 verification |
| `ramshared swap-rebalance --plan \| --apply --target <DEV>` | Drain a single fallback swap device back into higher-priority tiers without tearing down the cascade |
| `ramshared run --class <CLASS> -- <CMD>` / `session` | Launch memory-bounded workloads inside `ramshared-workloads.slice` |
| `ramshared diagnose export --output <FILE>` | Export a bounded (`<= 16 MiB`), redacted diagnostic bundle or summarize event logs |
| `ramshared recover --status \| --resume \| --nbd-peer` | Inspect or perform bounded recovery after a peer or transition interruption |
| `ramshared service enable-boot \| disable-boot \| status` | Manage opt-in systemd boot integration |
| `ramshared package check-quiescent --action <upgrade\|remove>` | Native package-manager lifecycle safety gate ensuring zero active managed swap before removal/upgrade |
| `ramshared release-sync` | Synchronize active systemd units with the selected release symlink |

Run `ramshared --help` for the complete flag synopsis.

## Packaging

Release bundles and packages (`.deb`, `.rpm`, sealed Linux bundle) are built
from a single payload manifest (`scripts/package/package-payload-manifest.sh`):

```bash
RAMSHARED_PACKAGE_VERSION=v1.0.8 ./scripts/package/build-linux-bundle.sh
./scripts/package/build-deb-package.sh v1.0.8
./scripts/package/build-rpm-package.sh v1.0.8
```

## Documentation

Technical documentation follows the Linux kernel `Documentation/` layout:

- [Documentation/index.rst](Documentation/index.rst) — Documentation index
- [Documentation/admin-guide/install-and-wizard.rst](Documentation/admin-guide/install-and-wizard.rst) — Sealed installation, signed live upgrades, setup wizard, and kernel tuning
- [Documentation/admin-guide/operations.rst](Documentation/admin-guide/operations.rst) — Lifecycle operations, `ramshared top`, multi-wave stress qualification, teardown headroom, and recovery
- [Documentation/admin-guide/configuration.rst](Documentation/admin-guide/configuration.rst) — CLI surface, environment variables, runtime JSON contracts, and exit codes
- [Documentation/architecture/three-tier-cascade.rst](Documentation/architecture/three-tier-cascade.rst) — Three-tier cascade, writeback spill pump, CUDA/PTX LZ4 VRAM worker, and crate map
- [Documentation/block/ramshared.rst](Documentation/block/ramshared.rst) — Experimental Linux PCIe BAR0 block driver (`drivers/block/ramshared`)
- [Documentation/security/trust-model.rst](Documentation/security/trust-model.rst) — Sealed bundles, OpenPGP signatures, and process custody
- [Documentation/process/submitting-patches.rst](Documentation/process/submitting-patches.rst) — Contributing, coding style, and patch checklist

## License

Userspace crates and documentation are licensed under the MIT License (`LICENSE`).
The Linux kernel block driver (`drivers/block/ramshared`) and GPL-tagged packaging
and safety scripts are licensed under `GPL-2.0-only`.
