// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-wsl2d/src/memory_lock.rs
//! Anti-deadlock residency locking (`mlockall`, targeted `mlock2(MLOCK_ONFAULT)`,
//! `oom_score_adj`, `PR_SET_IO_FLUSHER`).

use core::ffi::{c_int, c_ulong, c_void};
use std::io::Read;

mod vma_policy;
use vma_policy::{
    MAX_PROC_MAPS_BYTES, MAX_WORKER_EAGER_FALLBACK_BYTES, WorkerVmaLockPlan, WorkerVmaLockPolicy,
    parse_proc_maps, plan_worker_vma_locks,
};

// Discipline 3 (anti-deadlock): the daemon serves swap, so it cannot be swapped out.
unsafe extern "C" {
    fn mlockall(flags: c_int) -> c_int;
    pub(crate) fn prctl(
        option: c_int,
        arg2: c_ulong,
        arg3: c_ulong,
        arg4: c_ulong,
        arg5: c_ulong,
    ) -> c_int;
}
const PR_SET_IO_FLUSHER: c_int = 57;
const MCL_CURRENT: c_int = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MemoryLockStatus {
    Protected,
    ForcedDegraded { locked: bool, oom_ok: bool },
}

/// Live anti-deadlock residency lock health tracked across heartbeat relocks (`A09`).
///
/// When `relock_resident()` fails, newly allocated pages may no longer be locked
/// in RAM, so optional allocations are restricted until a subsequent relock
/// succeeds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ResidencyLockHealth {
    pub(crate) last_lock_ok: bool,
    pub(crate) lock_failures: u64,
    pub(crate) optional_allocations_restricted: bool,
}

impl ResidencyLockHealth {
    pub(crate) const fn initial(locked: bool) -> Self {
        Self {
            last_lock_ok: locked,
            lock_failures: 0,
            optional_allocations_restricted: !locked,
        }
    }

    pub(crate) fn record_relock(&mut self, ok: bool) {
        self.last_lock_ok = ok;
        if ok {
            self.optional_allocations_restricted = false;
        } else {
            self.lock_failures = self.lock_failures.saturating_add(1);
            self.optional_allocations_restricted = true;
        }
    }
}

/// Outcome of one targeted VMA lock pass inside the isolated `__gpu_worker`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct WorkerVmaLockReport {
    pub(crate) locked_vmas: usize,
    pub(crate) locked_critical_vmas: usize,
    pub(crate) locked_span_bytes: usize,
    pub(crate) skipped_vmas: usize,
    pub(crate) skipped_critical_vmas: usize,
    pub(crate) failed_vmas: usize,
    pub(crate) failed_critical_vmas: usize,
    pub(crate) used_onfault: bool,
    pub(crate) maps_read_ok: bool,
}

impl WorkerVmaLockReport {
    pub(crate) const fn critical_protected(&self) -> bool {
        self.maps_read_ok
            && self.locked_critical_vmas > 0
            && self.failed_critical_vmas == 0
            && self.skipped_critical_vmas == 0
    }

    pub(crate) const fn locked_span_kib(&self) -> usize {
        self.locked_span_bytes.div_ceil(1024)
    }
}

/// Pure fail-closed decision after the two process-local protection attempts.
/// `--force` is the sole explicit opt-in to a degraded anti-deadlock posture.
pub(crate) fn memory_lock_status(
    locked: bool,
    oom_ok: bool,
    force: bool,
) -> Result<MemoryLockStatus, &'static str> {
    if !locked && !force {
        return Err("mlockall failed; run as root or use --force");
    }
    if !oom_ok && !force {
        return Err("could not set oom_score_adj=-1000; run as root or use --force");
    }
    if locked && oom_ok {
        Ok(MemoryLockStatus::Protected)
    } else {
        Ok(MemoryLockStatus::ForcedDegraded { locked, oom_ok })
    }
}

/// Requests the calling thread's IO-flusher state via `PR_SET_IO_FLUSHER`.
/// Success alone does not prove that the complete daemon or its storage path
/// is free of reclaim deadlocks.
pub(crate) fn enable_anti_deadlock_io_flusher() -> bool {
    // SAFETY: prctl with PR_SET_IO_FLUSHER only affects memory allocation flags of the calling thread.
    unsafe { prctl(PR_SET_IO_FLUSHER, 1, 0, 0, 0) == 0 }
}

/// Re-locks whatever is resident now.
///
/// `mlockall(MCL_CURRENT)` locks only the pages that are resident at the
/// instant it runs. Pages the daemon allocates afterwards are not covered,
/// and any of them can be swapped to the very device this process serves —
/// which is how it can fault on its own memory and die.
///
/// Re-applying it on the daemon's existing heartbeat cadence shrinks that
/// window: each pass locks what has become resident since the last one. It
/// is deliberately `MCL_CURRENT` and not `MCL_FUTURE`, which
/// [`lock_memory`] rejects because inheriting the lock into CUDA, DXG and
/// thread-stack mappings can turn memory pressure into a host stall.
///
/// Returns whether the re-lock succeeded. A failure is reported, not
/// hidden: the caller decides what a daemon that cannot hold its own pages
/// should do.
pub(crate) fn relock_resident() -> bool {
    // SAFETY: mlockall is a syscall with no unsafe memory side effects.
    let result = unsafe { mlockall(MCL_CURRENT) };
    result == 0
}

/// Reads up to `max_bytes` from `/proc/self/maps`, failing closed if the
/// snapshot exceeds `max_bytes` and decoding non-UTF-8 paths lossily.
pub(crate) fn read_bounded_proc_maps(reader: &mut dyn Read, max_bytes: u64) -> Option<String> {
    let mut buf = Vec::new();
    reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if (buf.len() as u64) > max_bytes {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Applies a planned VMA lock pass via `lock_fn(start, len, onfault)`.
///
/// On `ENOSYS`, falls back to eager `mlock` strictly for critical tiers up to
/// `eager_fallback_cap` (charging the cap only on successful locks) and skips
/// secondary shared-library tiers so cold GPU driver code is never faulted in.
pub(crate) fn apply_worker_vma_lock_plan(
    plan: &WorkerVmaLockPlan,
    eager_fallback_cap: usize,
    lock_fn: &mut dyn FnMut(usize, usize, bool) -> Result<(), i32>,
) -> WorkerVmaLockReport {
    let mut report = WorkerVmaLockReport {
        skipped_vmas: plan.excluded_vmas.saturating_add(plan.budget_skipped_vmas),
        skipped_critical_vmas: plan.budget_skipped_critical_vmas,
        used_onfault: true,
        maps_read_ok: true,
        ..WorkerVmaLockReport::default()
    };
    let mut onfault_supported = true;
    let mut eager_locked_bytes = 0usize;

    for entry in &plan.entries {
        if onfault_supported {
            match lock_fn(entry.start, entry.len, true) {
                Ok(()) => {
                    report.locked_vmas += 1;
                    report.locked_span_bytes = report.locked_span_bytes.saturating_add(entry.len);
                    if entry.tier.is_critical() {
                        report.locked_critical_vmas += 1;
                    }
                    continue;
                }
                Err(errno) if errno == libc::ENOSYS => {
                    onfault_supported = false;
                    report.used_onfault = false;
                }
                Err(_) => {
                    report.failed_vmas += 1;
                    if entry.tier.is_critical() {
                        report.failed_critical_vmas += 1;
                    }
                    continue;
                }
            }
        }
        if !entry.tier.is_critical() {
            report.skipped_vmas += 1;
            continue;
        }
        let next_eager = match eager_locked_bytes.checked_add(entry.len) {
            Some(next) if next <= eager_fallback_cap => next,
            _ => {
                report.skipped_vmas += 1;
                report.skipped_critical_vmas += 1;
                continue;
            }
        };
        match lock_fn(entry.start, entry.len, false) {
            Ok(()) => {
                eager_locked_bytes = next_eager;
                report.locked_vmas += 1;
                report.locked_critical_vmas += 1;
                report.locked_span_bytes = report.locked_span_bytes.saturating_add(entry.len);
            }
            Err(_) => {
                report.failed_vmas += 1;
                report.failed_critical_vmas += 1;
            }
        }
    }
    report
}

fn lock_vma_range(start: usize, len: usize, onfault: bool) -> Result<(), i32> {
    // SAFETY: `start` and `len` come from a page-aligned user-space VMA entry
    // validated by `vma_policy`; `mlock2`/`mlock` only update kernel VMA flags
    // and return `ENOMEM` cleanly if a VMA was concurrently unmapped.
    let rc = if onfault {
        unsafe {
            libc::syscall(
                libc::SYS_mlock2,
                start as *const c_void,
                len,
                libc::MLOCK_ONFAULT as c_ulong,
            ) as c_int
        }
    } else {
        unsafe { libc::mlock(start as *const c_void, len) }
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO))
    }
}

fn relock_worker_targeted_vmas_from(
    page_size_raw: libc::c_long,
    reader: Option<&mut dyn Read>,
    max_maps_bytes: u64,
    self_exe: Option<&str>,
    lock_fn: &mut dyn FnMut(usize, usize, bool) -> Result<(), i32>,
) -> WorkerVmaLockReport {
    let Ok(page_size) = usize::try_from(page_size_raw) else {
        return WorkerVmaLockReport::default();
    };
    if page_size == 0 || !page_size.is_power_of_two() {
        return WorkerVmaLockReport::default();
    }
    let Some(maps) = reader.and_then(|r| read_bounded_proc_maps(r, max_maps_bytes)) else {
        return WorkerVmaLockReport::default();
    };
    let vmas = parse_proc_maps(&maps, page_size);
    let plan = plan_worker_vma_locks(&vmas, self_exe, &WorkerVmaLockPolicy::default());
    apply_worker_vma_lock_plan(&plan, MAX_WORKER_EAGER_FALLBACK_BYTES, lock_fn)
}

/// Locks only eligible worker VMAs using `mlock2(MLOCK_ONFAULT)` so resident
/// Rust metadata, stacks, heap, and driver RELRO pages stay non-swappable
/// without faulting in hundreds of MiB of untouched GPU driver code.
pub(crate) fn relock_worker_targeted_vmas() -> WorkerVmaLockReport {
    let page_size_raw = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let self_exe = std::fs::read_link("/proc/self/exe")
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let mut file = std::fs::File::open("/proc/self/maps").ok();
    let reader = file.as_mut().map(|f| f as &mut dyn Read);
    relock_worker_targeted_vmas_from(
        page_size_raw,
        reader,
        MAX_PROC_MAPS_BYTES,
        self_exe.as_deref(),
        &mut lock_vma_range,
    )
}

fn lock_memory_with(
    force: bool,
    lock_future: bool,
    lock_fn: fn() -> bool,
    oom_fn: fn() -> bool,
    io_flusher_fn: fn() -> bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if lock_future {
        return Err("MCL_FUTURE is forbidden before runtime GPU/DXG mappings".into());
    }
    let locked = lock_fn();
    let oom_ok = oom_fn();

    if io_flusher_fn() {
        eprintln!("[ramsharedd] anti-deadlock: PR_SET_IO_FLUSHER active (PF_MEMALLOC_NOIO)");
    }

    match memory_lock_status(locked, oom_ok, force)? {
        MemoryLockStatus::Protected => {
            eprintln!("[ramsharedd] memory locked (mlockall) + oom_score_adj=-1000");
        }
        MemoryLockStatus::ForcedDegraded { locked, oom_ok } => {
            eprintln!(
                "[ramsharedd] WARNING --force: mlockall={} oom_score_adj={} (anti-deadlock NOT guaranteed)",
                if locked { "ok" } else { "FAILED" },
                if oom_ok { "ok" } else { "FAILED" }
            );
        }
    }
    Ok(())
}

/// Locks memory (`mlockall`) + protects from OOM killer (`oom_score_adj=-1000`) BEFORE
/// serving swap (Discipline 3, anti-deadlock). `--force` continues without protection, warning.
///
/// `MCL_FUTURE` is deliberately rejected. CUDA, DXG, cache growth, thread
/// stacks, and runtime libraries can all create mappings after this frontier;
/// inheriting the lock into those mappings can turn memory pressure into a
/// process or host stall.
pub(crate) fn lock_memory(
    force: bool,
    lock_future: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    lock_memory_with(
        force,
        lock_future,
        relock_resident,
        || std::fs::write("/proc/self/oom_score_adj", "-1000").is_ok(),
        enable_anti_deadlock_io_flusher,
    )
}

#[cfg(test)]
mod tests;
