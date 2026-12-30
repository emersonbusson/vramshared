# vRamShared
<!--
Author: Emerson Busson
Email: emersonbusson@gmail.com
GitHub: https://github.com/emersonbusson
LinkedIn: https://www.linkedin.com/in/emersonbusson
Source: https://github.com/emersonbusson/vramshared
File: README.md
-->

**Running out of RAM in WSL2 or Linux while your GPU sits idle?**

**vRamShared** (`ramshared` / `ramsharedd`) puts idle GPU VRAM to work as a
crash-safe, compressed read cache inside a three-tier system memory cascade
(`ZRAM -> GPU VRAM + SSD -> Fallback Swap`). It lets memory-constrained Linux
and WSL2 machines absorb heavy builds, containers, and large working sets
without OOM kills — and without risking data loss if a game, LLM, or driver
reclaims your GPU.

> **Looking for GPU-to-GPU VRAM pooling?** vRamShared is **system RAM / swap
> tiering** (expanding host or VM memory with idle VRAM), not multi-GPU
> peer-to-peer VRAM sharing between graphics cards.

## What You Get

- **Up to 2x addressable memory on constrained WSL2/Linux hosts:** On an
  `11.7 GiB` WSL2 guest with an RTX 2060 (6 GiB VRAM), vRamShared combined
  `23.7 GiB` of addressable memory (`11.7 GiB` RAM + `4.0 GiB` ZRAM + `8.0 GiB`
  fallback, backed by a `4.0 GiB` SSD origin and `416.1 MiB` VRAM cache) and
  absorbed `5,194 MiB` peak swap with `0` OOMs and `0` SHA-256 readback
  mismatches across `3,584 MiB` verified.
- **Zero data loss on GPU eviction or contention:** Every dirty page persists
  to the authoritative SSD origin. GPU VRAM acts strictly as a volatile
  read-through accelerator — if an external GPU workload starts, WDDM reclaims
  memory, or no discrete GPU is present, vRamShared yields VRAM immediately and
  continues serving from `ZRAM + SSD`.
- **Safe teardown and signed live upgrades:** `ramshared down --plan` verifies
  free RAM headroom before draining swap, and `ramshared install` performs
  OpenPGP-verified live upgrades with swapoff-first drain while preserving
  verified foreign ZRAM predecessors on inactive hosts without disturbing active
  swap.
- **Interactive terminal hub & monitor:** Browse commands and monitor all three
  tiers live with `ramshared menu` and `ramshared top` (English and Português
  (Brasil), toggled live with `[l]`).

## Check Your Machine First (Read-Only)

Install the CLI and run the read-only pre-flight checks — nothing on your
system is modified until you explicitly approve a plan:

```bash
cargo install ramshared-cli
ramshared check
ramshared doctor
ramshared menu
```

For sealed installation, OpenPGP signature verification, and setup workflows,
see [Documentation/admin-guide/install-and-wizard.rst](Documentation/admin-guide/install-and-wizard.rst).

## When It Helps — and When It Won't

| Scenario | Fit for vRamShared |
| --- | --- |
| **WSL2 or Linux host with 8–16 GiB RAM and idle discrete GPU VRAM** running Rust/C++ builds, Docker, browsers, or heavy dev workloads | **Strong fit** — compresses hot RAM in ZRAM (`~3.48:1`), spills cold/incompressible pages to SSD, and serves hot spill reads from VRAM (`~4.93:1` CUDA/PTX LZ4) |
| **Integrated GPU (UMA / AMD iGPU)** | **Origin-only (`ZRAM + SSD`) for live swap today** — reports adapter topology truthfully with `0 B` admitted without verified host placement authority; supports isolated non-swap-mutating `ramshared bench --gpu-d3d12` carve-out placement verification and signed HLSL `cs_6_0` DXIL GPU Compute LZ4 qualification |
| **Machine with no GPU** wanting structured ZRAM + SSD swap management, safe teardown, and `ramshared top` observability | **Works** — runs cleanly in origin-only mode (`ZRAM -> SSD`) with full fail-closed safety |
| **Workstation with plenty of free RAM** that never hits swap | **Not needed** — if you are not paging, a swap cascade adds no benefit |
| **GPU VRAM 100% saturated continuously** (e.g., full-VRAM LLM training/inference) | **Limited VRAM cache benefit** — vRamShared automatically yields VRAM headroom to your GPU workload and falls back to `ZRAM + SSD` |
| **Pooling VRAM across two GPUs for a single CUDA/LLM model** | **Different problem** — vRamShared expands system memory, not cross-GPU P2P VRAM |

## Live Demo (`ramshared top` & `ramshared menu`)

[Open the live dashboard and release history](https://ramshared.vercel.app/#changelog).
For a stale frame, press `r` in `ramshared top`. See the [operator guide](Documentation/admin-guide/operations.rst) for automatic redraw, passive monitoring and optional foreground build limits.


https://github.com/user-attachments/assets/c3cab228-a013-40be-b0f2-78dc820f84ee

*Full `3m 48s` 1080p real-terminal capture (`v1.0.8-rc.2`, clean tree `0a30a61e`, 11.7 GiB WSL2 guest + NVIDIA RTX 2060 6 GiB VRAM):
fail-closed lifecycle states (`STANDBY` -> `NOT INSTALLED` -> live `IN PROGRESS` signed
installation banner -> `HEALTHY`), interactive `ramshared menu` in English and
Português (Brasil) with `/` live filter and confirmation modal, `ramshared top`
hotkeys (`[p]`/`[d]`/`[?]`/`[l]`), live 3-tier stress wave (`3,584 MiB`, `3,457 MiB` Tier 1 ZRAM
at `3.29:1`–`3.47:1`, `416.1 MiB` GPU VRAM slab compressing `1.02 MiB -> 0.21 MiB` at `4.93:1`,
`0/66` stale GPU telemetry ticks, `3,584 MiB` SHA-256 bit-exact readback with `0` mismatches),
and post-stress `ramshared status` + `ramshared down --plan [SAFE]`.
[Direct 1080p MP4 download](https://github.com/emersonbusson/vramshared/releases/download/v1.0.8/ramshared-v1.0.8-demo-1080p.mp4).*

<details>
<summary>Compact auto-playing preview (GIF, 2.2 MiB)</summary>

![RamShared v1.0.8 live lifecycle states, interactive command hub, and 3-tier cascade stress](assets/ramshared-top-demo.gif)

</details>

## How It Works (Architecture)

*You do not need these internals to use vRamShared, but if you want the systems
design behind the safety guarantees:*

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
with an **NVIDIA GeForce RTX 2060 (6 GiB VRAM)** running `v1.0.8-rc.2` (`0a30a61e`,
`recomp_algorithm=#1: [zstd]` armed) during a `259.76 s` (`4m 20s`) cgroup-bounded
(`memory.max=768M`) three-tier realistic-entropy stress run (`60%` compressible,
`25%` medium, `15%` incompressible):

| Layer | Physical Footprint | Peak Logical / Absorbed | Measured Compression | Effective Memory / Acceleration Gain |
| --- | --- | --- | --- | --- |
| **Guest RAM** | `11.7 GiB` VM cap (`768 MiB` stress cgroup cap) | Base working set (`min MemAvailable = 3,893 MiB`) | `1.00:1` | `control_state = HEALTHY` across `216/216` ticks (`0` `CRITICAL`/`EMERGENCY`); `5.53 GiB` (`5,665 MiB`) available after `294.4 ms` drop |
| **Tier 1 — ZRAM (`prio 200`, `lzo-rle` primary; `zstd` cold recomp armed)** | `1.00 GiB` host RAM (`1,003 MiB` `mem_used`) | **`4.00 GiB`** (`4,096 MiB`, **`99%`** of `4.0 GiB` tier; `3,317 MiB` resident + `782 MiB` backed) | **`3.48:1`** (`lzo-rle` at peak: `3,317 -> 952 MiB`) | **`+2.26 GiB` net extra logical RAM** from `1.00 GiB` physical RAM (`119.1 MB/s` peak / `49.2 MB/s` avg; `huge_pages` drained down to `14,373`) |
| **Tier 2 — GPU VRAM CUDA/PTX LZ4 + SSD Origin (`writeback`)** | `416.1 MiB` GPU VRAM slab (volatile) + `4.0 GiB` SSD origin | **`292.19 MiB`** live cached payload in VRAM (**`70.2%`** of slab, **`164`** VRAM hits); **`782 MiB`** peak backed to `/dev/nbd0` (`400 MiB` written in wave @ `11.4 MB/s`) | **`4.93:1`** CUDA/PTX LZ4 on compressible blocks; `1:1` raw fallback on ZRAM-spilled incompressible `huge` pages | Absorbed incompressible spills out of Tier 1 while serving **`164` VRAM read hits** with `0` codec/timeout/integrity errors (`215/216` ticks `ACTIVE`) |
| **Tier 3 — Fallback Swap (`prio -2`)** | `8.0 GiB` disk partition | **`1,105 MiB`** peak (`13%`, **`+385 MiB`** overflow above `720 MiB` baseline; `396 MiB` written @ `42.8 MB/s` peak) | `1.00:1` | Last-resort overflow engaged only once Tier 1 reached `99%` (`0` premature spills while upper tiers had free space) |

- **Combined addressable memory on this 11.7 GiB guest:** `11.7 GiB RAM + 4.0 GiB ZRAM + 8.0 GiB Fallback = 23.7 GiB` (`2.0x` raw VM RAM), plus `4.0 GiB` SSD-authoritative writeback backing accelerated by a `416.1 MiB` GPU CUDA/PTX LZ4 read-through cache.
- **Honest capacity & contention boundaries:** GPU VRAM is strictly a volatile read-through accelerator over the authoritative SSD origin and is never counted as durable swap capacity. When Tier 2 NBD writeback and Tier 3 SSD swap contend simultaneously on the same shared WSL2 VHDX (`42.8 MB/s` SSD + `11.4 MB/s` NBD), `1/216` monitor ticks observed a transient `5,767 ms` GPU telemetry age spike (`writeback_p99_ms` rose from `3,197 ms` to `5,216 ms` at `4 MiB/s`), which cleanly triggered `safety_halt` before Tier 3 exceeded `13%`.

## Verified Hardware Qualification Summary

Host: WSL2 `6.18.64.1-microsoft-standard-WSL2` (`11.7 GiB` guest RAM, NVIDIA GeForce RTX 2060 6 GiB VRAM, `writeback` posture, `v1.0.8-rc.2`, clean source tree `0a30a61e`, `recomp_algorithm=#1: [zstd]` armed).

| Category | Metric | Measured Result |
| --- | --- | --- |
| **1. Workload & Capacity** | Three-tier residency (`259.76 s` bounded run) | `5,194 MiB` peak combined swap (`Tier 1 ZRAM: 4,096 MiB / 99%` @ `3.48:1` `lzo-rle`; `Tier 2 NBD origin: 782 MiB` peak backed / `400 MiB` written in wave; `Tier 2 VRAM cache: 292.19 MiB` live cached payload inside `416.1 MiB` slab / `70.2%` occupancy / `164` hits; `Tier 3 fallback SSD: 720 -> 1,105 MiB` / `13%` / `+385 MiB` delta) |
| **2. Speed & Transfer Latency** | Tier throughput & writeback tail | Tier 1 ZRAM `119.1 MB/s` peak (`49.2 MB/s` avg, `3,794 MiB` written); Tier 2 NBD `11.4 MB/s` peak (`5.1 MB/s` avg; `writeback_p99_ms = 3,197–3,988 ms` without SSD contention, `5,216 ms` during simultaneous SSD writeback); Tier 3 fallback SSD `42.8 MB/s` peak (`396 MiB` written); allocation probe `p50 = 0.0010 ms`, `p99 = 0.0024 ms`, `max = 0.0024 ms`; buffer drop `294.4 ms` |
| **3. Pressure & Stalls** | Control-plane stability & freshness | `control_state = HEALTHY` on `216/216` ticks (`min MemAvailable = 3,893 MiB`, `0` `CRITICAL`/`EMERGENCY`); `GPU Cache = ACTIVE` on `215/216` ticks (`1/216` transient `5,767 ms` stale tick under simultaneous `42.8 MB/s` SSD + `11.4 MB/s` NBD VHDX contention); `tier3_spill_with_free_upper_tiers = 0`; `kernel_d_state_hung_tasks = 0` |
| **4. Integrity & Stability** | End-to-end correctness & host safety | **SHA-256 bit-exact:** `52` chunks / `1,856.0 MiB` verified (`0` mismatches; plus `3,584.0 MiB` / `0` mismatches in the video wave); GPU codec `0` timeouts, `0` integrity errors, `0` decode errors; `0` kernel faults in test window; `BINARY_MATCH=PASS`, `topology_ok=true`, unchanged `boot_id` and container runtime PID — **Verdict: `PASS_ZERO_PANIC`** |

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
| `ramshared stress` / `bench` | Multi-wave fill-compress-verify-drain stress governor (`--waves`, `--drain-sec`, `--entropy-profile`) and isolated non-swap-mutating AMD/WSL2 D3D12 carve-out + DXIL GPU LZ4 benchmark (`bench --gpu-d3d12 --mib 64..=512 --mode compute\|copy\|both`) |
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
RAMSHARED_PACKAGE_VERSION=v1.0.9 ./scripts/package/build-linux-bundle.sh
./scripts/package/build-deb-package.sh v1.0.9
./scripts/package/build-rpm-package.sh v1.0.9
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
