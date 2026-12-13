.. SPDX-License-Identifier: MIT
.. Author: Emerson Busson
.. Email: emersonbusson@gmail.com
.. GitHub: https://github.com/emersonbusson
.. LinkedIn: https://www.linkedin.com/in/emersonbusson
.. Source: https://github.com/emersonbusson/vramshared
.. File: Documentation/admin-guide/operations.rst

========================
Lifecycle & Operations
========================

This document covers day-to-day RamShared operations, safety gates, monitoring,
and incident recovery on Linux and WSL2.

System Requirements
===================

* **OS:** Linux >= 5.15 or WSL2 (Windows 10 19044+ / Windows 11).
* **GPU:** NVIDIA GPU with runtime CUDA + NVML libraries, or a Vulkan 1.1+
  adapter providing transfer queues and fresh ``VK_EXT_memory_budget`` data.
  In GPU-less / headless hosts, the VRAM cache target is zero and RamShared
  operates origin-only.
* **Host RAM:** 8 GiB minimum (16 GiB+ recommended).
* **Storage:** NVMe SSD with >= 16 GiB free space for the authoritative origin.

Pre-Flight Readiness
====================

Interactive Command Hub (``menu``)
----------------------------------

RamShared follows a **Minimal-Command Interactive Operations Hub** strategy so
operators can observe status, run diagnostics, inspect dry-run plans, launch
``ramshared top``, and execute guarded actions from one interactive screen::

    $ ramshared menu
    $ ramshared menu --lang pt-BR

Inside ``ramshared menu``:

* Press any displayed single-letter hotkey (``t`` top, ``s`` status, ``c``
  check, ``o`` doctor, ``v`` service status, ``p`` down plan, ``i`` build info,
  ``h`` CLI help), move with ``Up``/``Down`` (``j``/``k``/``PageUp``/``PageDown``/``Home``/``End``/``Tab``) + ``Enter``, or hover/scroll/left-click directly with the mouse.
* Press ``/`` to filter commands live, ``l`` to toggle English / Português
  (Brasil), ``r`` to refresh the zero-subprocess header, and ``q`` to exit.
* Mutating or pressure-generating entries (``b`` bounded stress demo, ``x``
  ordered teardown) always require explicit ``[y]`` confirmation.
* Non-TTY stdin/stdout invocations fail closed with exit code ``2`` and point
  to ``ramshared --help``. Interactive terminal runs of ``status``, ``check``,
  ``doctor``, ``down --plan``, ``swap-rebalance --plan``, and ``service status``
  automatically render colored, aligned human views (honoring ``NO_COLOR=1``)
  while pipes and ``--json`` remain byte-identical.

Run ``check`` (admission gate: exit ``0`` when ready, ``1`` when blocked) or
``doctor`` (readiness plus repair guidance)::

    $ ramshared check
    $ ramshared check --json
    $ ramshared doctor
    $ ramshared config wizard --json

Interactive Resource Editor
===========================

Edit desired ZRAM, GPU VRAM, origin, fallback, and emergency tier sizes::

    $ ramshared config
    $ ramshared config plan --profile /path/to/profile.toml

Key bindings inside ``ramshared config``:

* ``Tab`` — select tier bar
* ``Left`` / ``Right`` — adjust requested size
* ``Home`` / ``End`` — clear request / select valid maximum
* ``v`` — cycle eligible storage volume
* ``p`` — cycle GPU reserve preset
* ``r`` — refresh live hardware observations
* ``w`` — open the Setup & Configuration Assistant overlay
* ``s`` — save a new private (``0600``) draft profile after typing ``SAVE``

On native Linux while idle, benchmark candidate storage volumes with::

    $ ramshared config benchmark --plan

Starting the Cascade (``up``)
=============================

::

    $ ramshared up
    $ ramshared up --vram 4096 --zram 2048

``up`` validates GPU headroom policy, verifies the sealed authoritative SSD
origin (never formatting it), initializes the block transport (``nbd`` on
standard WSL2 when explicitly acknowledged with ``--accept-wsl2-nbd``, or
``ublk`` on qualified kernels), and mounts the three-tier swap hierarchy:
**zram (prio 200) -> RamShared VRAM/SSD (writeback target or prio 100) -> fallback disk (prio -2)**.

In ``writeback`` posture (``--zram-writeback-tier``), ``/dev/nbd0`` stays out
of ``/proc/swaps`` and acts as ``zram``'s backing store. The daemon's bounded
two-phase spill pump drains incompressible ``huge`` pages before aged ``idle``
pages within a single per-tick writeback budget so Tier 1 retains dense
compression.

Status, Monitoring & Diagnostics
================================

Inspect live status, launch the interactive TUI, or stream JSONL telemetry::

    $ ramshared status
    $ ramshared status --json
    $ ramshared top
    $ ramshared monitor --once
    $ ramshared monitor --compact
    $ ramshared monitor --jsonl --output /var/log/ramshared/monitor.jsonl --heartbeat /run/ramshared/heartbeat.json

``ramshared top`` adapts fail-closed to the host's lifecycle state instead of
displaying misleading error screens before setup:

* **NOT INSTALLED (cyan):** shows live host RAM/swap, tier overview, and exact
  setup commands (``ramshared check``, ``ramshared menu``,
  ``sudo ramshared install --plan``).
* **IN PROGRESS / UPGRADING (cyan):** renders the live ``ACTIVE OPERATION``
  progress banner (step counter and elapsed time) during installation, upgrade,
  or bounded stress runs.
* **STANDBY / STOPPING (yellow):** indicates a sealed installation that is
  intentionally stopped or performing an ordered swapoff drain.
* **HEALTHY / DEGRADED / BLOCKED (green / yellow / red):** live dashboard once
  active, strictly preserving red ``BLOCKED`` verdicts on ghost swap, stale
  telemetry, or faulted stress/benchmark runs.

In live mode, ``ramshared top`` displays real-time Tier 1 ZRAM compression
(accounting for both backed origin bytes and deduplicated ``same_pages`` so
fully spilled ZRAM reports ``0 B in RAM (<backed> on origin)`` and ``zram 0 B``
in the ``NOW`` footer rather than unmeasured telemetry), the active RamShared
CUDA/PTX LZ4 worker alongside a 6-second stabilized list of Windows host WDDM
PIDs, and physical/logical VRAM slab occupancy. On hosts without a discrete GPU
VRAM cache (integrated-GPU/UMA machines, CPU-only VMs, or origin-only
deployments), the bottom panel switches automatically to a bilingual
**ZRAM & CASCADE ENGINE** view showing compression ratio, net RAM saved,
``zsmalloc`` overhead, ``same_pages``/``huge_pages`` counts, live kernel ZRAM
CPU utilization (host %, 1-core %, sparkline, read/write MiB/s, and per-op
``µs/op`` latency from ``/sys/block/zram*/stat``), spill-pump status, and Tier
1/2/3 summaries. Pressing ``[l]`` toggles English / Português (Brasil); ``[p]``
opens the pressure view and ``[d]`` opens details.

Export a bounded (<= 16 MiB, redacted) diagnostic bundle or summarize an event log::

    $ ramshared diagnose export --output ./ramshared-diag.json
    $ ramshared diagnose --events /var/log/ramshared/telemetry.jsonl --json

Multi-Wave Stress & Integrity Qualification (``stress`` / ``bench``)
====================================================================

Exercise all three tiers with configurable fill-compress-verify-drain waves
and full SHA-256 readback verification::

    $ ramshared stress --cascade --waves 3 --duration-sec 225 --drain-sec 18 --entropy-profile realistic --json

Key stress options:

* ``--cascade`` — requires a healthy 3-tier cascade at admission (supports both
  direct-swap and bound ``writeback`` postures).
* ``--waves <1-100>`` — runs repeated fill, hold, SHA-256 verification, drop,
  and drain cycles.
* ``--drain-sec <0-600>`` — post-wave settlement window sampling tier drainage
  (defaults to ``10`` seconds when ``--waves > 1``).
* ``--entropy-profile <compressible|mixed|realistic>`` — controls page
  compressibility (``realistic`` mixes 60% compressible, 25% medium-entropy,
  and 15% incompressible pages to trigger both ZRAM compression and ``huge``
  page writeback).
* ``--memory-max-mb <64-65536>`` — writes ``memory.high`` (75%, floored at
  ``32 MiB``) and ``memory.max`` (100%) inside the isolated
  ``ramshared-stress-<pid>`` leaf cgroup so three-tier saturation runs keep
  host RAM bounded without an external ``systemd-run`` wrapper.

Post-wave SHA-256 readback streams verify-and-drop chunk by chunk so readback
RSS stays bounded to a single chunk instead of faulting an entire multi-GiB
wave back into RAM simultaneously.

Control-Plane Memory Reserve Policy
===================================

``ramshared-supervisor`` protects the control plane (``ramshared-control.slice``,
``MemoryMin=512M``) with a proportional reserve of ``max(MemTotal / 4, 2 GiB)``
(keeping the exact ``4 GiB+`` floor on ``>= 16 GiB`` hosts while avoiding
false-positive ``CRITICAL`` alerts on ``8-12 GiB`` WSL2 guests):

* **GUARDED:** ``MemAvailable < reserve`` or ``PSI full >= 2%`` — closes new
  heavy workload admissions while keeping Tier 2 GPU VRAM cache ``ACTIVE``.
* **CRITICAL:** ``MemAvailable < 3/4 * reserve`` or ``PSI full >= 5%`` — freezes
  discardable scopes and requests reclaim while keeping GPU VRAM cache ``ACTIVE``.
* **EMERGENCY:** ``MemAvailable < 1/2 * reserve`` or ``PSI full >= 10%`` — pauses
  GPU VRAM cache cleanly (falling back seamlessly to the SSD origin) and
  protects the ``600 MiB`` WSL2 Hyper-V headroom floor.

Releasing GPU VRAM Cache (``demote``)
=====================================

Yield clean GPU VRAM cache chunks back to the graphics driver before starting
a heavy compute or 3D workload::

    $ ramshared demote

The authoritative SSD origin continues serving all pages without data loss.

VRAM Headroom & Reserve Policy
==============================

* **Capacity reserve:**
  ``max(gpu_reserve_min_mib, floor(capacity * gpu_reserve_percent / 100), ceil(capacity / 5))``
  (default floor ``2048 MiB`` / ``20%``).
* **Runtime free buffer:** ``256 MiB`` held back from NVML free VRAM before
  admitting new allocations, paired with admission/abort hysteresis and
  post-CUDA-context re-clamping.
* **Windows StorPort reserve:** ``max(configured_reserve, 512 MiB, 10%)``.

Restart Headroom Check (``down --plan``) & Teardown (``down``)
==============================================================

Always evaluate teardown headroom before draining active tiers::

    $ ramshared down --plan
    $ ramshared down --plan --json
    $ ramshared down

``down --plan`` is strictly read-only. ``verdict=Safe`` requires resident
``MemAvailable`` alone to cover managed swap bytes plus safety reserve and
margin (``A >= M + R + G``). Free fallback swap is never credited because
``swapoff`` must decompress pages into resident RAM first.

When ``verdict=Blocked``, ``down`` performs zero mutations and has no
``--force`` override. Free guest memory or perform an attended reboot.

On ``Safe``, ``down`` enforces strict **swapoff-first** ordering:

1. ``swapoff`` managed tier devices (``/dev/nbd*`` / ``/dev/ublk*`` / ``/dev/zram*``).
2. Flush pending blocks to the authoritative SSD origin.
3. Detach userspace block devices and terminate daemon workers.
4. Release GPU VRAM allocations cleanly.

Fallback Swap Rebalancing (``swap-rebalance``)
==============================================

When only the lowest-priority fallback swap row needs to be drained back into
higher-priority tiers without tearing down the cascade::

    $ ramshared swap-rebalance --plan --target /dev/sdX --json
    $ ramshared swap-rebalance --apply --target /dev/sdX

Peer Failure Recovery
=====================

Never stop ``ramsharedd`` while its block device is mounted in ``/proc/swaps``.
If the daemon exits abnormally while pages remain swapped on the tier,
processes touching those pages receive ``SIGBUS``. Do not re-arm the tier until
the root cause is diagnosed:

1. Inspect ``ramshared down --plan``.
2. Only when ``Safe``, ``swapoff`` orphaned ``zram`` devices and reset them
   with ``zramctl -r``.
3. Remove stale ownership files under ``/run/ramshared`` only after verifying
   the named devices are absent from ``/proc/swaps``.

Legacy Migration
================

To migrate an active earlier cascade to the current sealed lifecycle binding::

    $ ramshared migrate-cascade --from-legacy
