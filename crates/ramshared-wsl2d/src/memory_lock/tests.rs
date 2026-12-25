// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-wsl2d/src/memory_lock/tests.rs
//! Unit and live `/proc/self/smaps` tests for targeted worker VMA locking and
//! daemon anti-deadlock residency helpers.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use vma_policy::{PlannedVmaLock, VmaLockTier};

const MIB: usize = 1024 * 1024;

struct MunlockAllGuard;
impl Drop for MunlockAllGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::munlockall();
        }
    }
}

#[test]
fn apply_plan_handles_enosys_fallback_budget_skips_and_critical_failures_honestly() {
    let plan = WorkerVmaLockPlan {
        entries: vec![
            PlannedVmaLock {
                start: 0x1000_0000,
                len: 4 * MIB,
                tier: VmaLockTier::CriticalHeapStack,
            },
            PlannedVmaLock {
                start: 0x2000_0000,
                len: 8 * MIB,
                tier: VmaLockTier::CriticalAnonArena,
            },
            PlannedVmaLock {
                start: 0x3000_0000,
                len: 16 * MIB,
                tier: VmaLockTier::SecondaryLibText,
            },
        ],
        planned_span_bytes: 28 * MIB,
        excluded_vmas: 2,
        budget_skipped_vmas: 0,
        budget_skipped_critical_vmas: 0,
    };

    // 1. Happy path with MLOCK_ONFAULT
    let ok_report = apply_worker_vma_lock_plan(&plan, 96 * MIB, &mut |_, _, onfault| {
        assert!(onfault);
        Ok(())
    });
    assert!(ok_report.critical_protected());
    assert!(ok_report.used_onfault);
    assert_eq!(ok_report.locked_vmas, 3);
    assert_eq!(ok_report.locked_span_kib(), 28 * 1024);
    assert_eq!(ok_report.skipped_vmas, 2);

    // 2. ENOSYS falls back to eager mlock only for critical tiers within cap;
    //    secondary .so text is skipped; failed eager call does not consume cap.
    let mut calls = Vec::new();
    let enosys_report = apply_worker_vma_lock_plan(&plan, 10 * MIB, &mut |start, len, onfault| {
        calls.push((start, len, onfault));
        if onfault {
            Err(libc::ENOSYS)
        } else if start == 0x1000_0000 {
            Err(libc::ENOMEM)
        } else {
            Ok(())
        }
    });
    assert!(!enosys_report.used_onfault);
    assert!(!enosys_report.critical_protected());
    assert_eq!(enosys_report.failed_critical_vmas, 1);
    assert_eq!(enosys_report.locked_critical_vmas, 1);
    assert_eq!(enosys_report.locked_span_bytes, 8 * MIB);
    assert_eq!(enosys_report.skipped_vmas, 3);
    assert!(calls.iter().all(|(start, _, _)| *start != 0x3000_0000));

    // 3. ENOSYS eager cap skip marks skipped_critical_vmas > 0 -> critical_protected() == false
    let cap_report = apply_worker_vma_lock_plan(&plan, 6 * MIB, &mut |_, _, onfault| {
        if onfault { Err(libc::ENOSYS) } else { Ok(()) }
    });
    assert!(!cap_report.critical_protected());
    assert_eq!(cap_report.locked_critical_vmas, 1);
    assert_eq!(cap_report.skipped_critical_vmas, 1);

    // 4. Budget-skipped critical VMA from planner forces critical_protected() == false
    let budget_plan = WorkerVmaLockPlan {
        budget_skipped_vmas: 1,
        budget_skipped_critical_vmas: 1,
        ..plan.clone()
    };
    let budget_report = apply_worker_vma_lock_plan(&budget_plan, 96 * MIB, &mut |_, _, _| Ok(()));
    assert!(!budget_report.critical_protected());
    assert_eq!(budget_report.skipped_critical_vmas, 1);

    // 5. ENOMEM on onfault critical & secondary entries records honest counts
    let err_report = apply_worker_vma_lock_plan(&plan, 96 * MIB, &mut |start, _, _| {
        if start == 0x2000_0000 || start == 0x3000_0000 {
            Err(libc::ENOMEM)
        } else {
            Ok(())
        }
    });
    assert!(!err_report.critical_protected());
    assert_eq!(err_report.failed_vmas, 2);
    assert_eq!(err_report.failed_critical_vmas, 1);
    assert_eq!(err_report.locked_vmas, 1);
}

#[test]
fn read_bounded_proc_maps_fails_closed_on_oversized_and_decodes_lossy_utf8() {
    let mut raw = b"00400000-00402000 rw-p 00000000 00:00 0 /tmp/bad".to_vec();
    raw.push(0xFF);
    raw.extend_from_slice(b"name\n");
    let mut slice = raw.as_slice();
    let decoded = read_bounded_proc_maps(&mut slice, 128).expect("within bound");
    assert!(decoded.contains("00400000-00402000"));
    assert!(decoded.contains('\u{FFFD}'));
    let mut slice2 = raw.as_slice();
    assert!(read_bounded_proc_maps(&mut slice2, 16).is_none());

    // Exercise fail-closed branches of relock_worker_targeted_vmas_from.
    let mut empty = b"".as_slice();
    let neg_ps = relock_worker_targeted_vmas_from(
        -1,
        Some(&mut empty),
        MAX_PROC_MAPS_BYTES,
        None,
        &mut |_, _, _| Ok(()),
    );
    assert!(!neg_ps.maps_read_ok);

    let mut empty2 = b"".as_slice();
    let bad_ps = relock_worker_targeted_vmas_from(
        3000,
        Some(&mut empty2),
        MAX_PROC_MAPS_BYTES,
        None,
        &mut |_, _, _| Ok(()),
    );
    assert!(!bad_ps.maps_read_ok);

    let missing =
        relock_worker_targeted_vmas_from(4096, None, MAX_PROC_MAPS_BYTES, None, &mut |_, _, _| {
            Ok(())
        });
    assert!(!missing.maps_read_ok);

    let mut slice3 = raw.as_slice();
    let oversized =
        relock_worker_targeted_vmas_from(4096, Some(&mut slice3), 8, None, &mut |_, _, _| Ok(()));
    assert!(!oversized.maps_read_ok);
}

fn read_smaps_vma_metrics(target_start: usize) -> Option<(u64, u64, String)> {
    let smaps = std::fs::read_to_string("/proc/self/smaps").ok()?;
    let prefix = format!("{target_start:x}-");
    let mut in_vma = false;
    let mut rss = 0u64;
    let mut locked = 0u64;
    let mut flags = String::new();
    for line in smaps.lines() {
        if line.contains('-') && line.split_whitespace().count() >= 5 {
            if in_vma {
                return Some((rss, locked, flags));
            }
            in_vma = line.starts_with(&prefix);
        } else if in_vma {
            if let Some(rest) = line.strip_prefix("Rss:") {
                rss = rest.split_whitespace().next()?.parse().ok()?;
            } else if let Some(rest) = line.strip_prefix("Locked:") {
                locked = rest.split_whitespace().next()?.parse().ok()?;
            } else if let Some(rest) = line.strip_prefix("VmFlags:") {
                flags = rest.trim().to_string();
            }
        }
    }
    in_vma.then_some((rss, locked, flags))
}

#[test]
fn mlock2_onfault_pins_resident_pages_without_faulting_untouched_and_cleans_up() {
    let _guard = MunlockAllGuard;
    let map_len = 4 * MIB;
    let ptr = unsafe {
        libc::mmap(
            core::ptr::null_mut(),
            map_len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(ptr, libc::MAP_FAILED, "anonymous test mmap must succeed");
    let addr = ptr as usize;

    // Touch only 512 KiB of the 4 MiB mapping.
    let slice = unsafe { core::slice::from_raw_parts_mut(ptr.cast::<u8>(), map_len) };
    slice[..512 * 1024].fill(0x5A);

    let before = read_smaps_vma_metrics(addr).expect("test VMA present in smaps");
    assert_eq!(before.0, 512);
    assert_eq!(before.1, 0);

    let lock_res = lock_vma_range(addr, map_len, true);
    let after = read_smaps_vma_metrics(addr).expect("test VMA present after mlock2");
    if lock_res.is_ok() {
        assert_eq!(after.0, 512, "MLOCK_ONFAULT must not fault untouched pages");
        assert_eq!(after.1, 512, "already-resident pages must be locked");
        assert!(
            after.2.contains("lo") && after.2.contains("lf"),
            "{}",
            after.2
        );

        // Touch +256 KiB and confirm automatic on-fault pinning.
        slice[512 * 1024..768 * 1024].fill(0xA5);
        let grown = read_smaps_vma_metrics(addr).expect("test VMA after growth");
        assert_eq!(grown.0, 768);
        assert_eq!(grown.1, 768);
    } else {
        assert_eq!(after.0, 512);
        assert_eq!(after.1, 0);
    }

    // Exercise eager mlock on 1 page, invalid-address error path, and live targeted pass.
    let _ = lock_vma_range(addr, 4096, false);
    assert!(lock_vma_range(usize::MAX - 4095, 4096, true).is_err());
    let report = relock_worker_targeted_vmas();
    assert!(report.maps_read_ok);
    assert!(report.locked_vmas > 0 || report.failed_vmas > 0);

    let unmap_rc = unsafe { libc::munmap(ptr, map_len) };
    assert_eq!(unmap_rc, 0);

    // Exercise lock_memory_with Protected / ForcedDegraded / MCL_FUTURE branches and lock_memory.
    assert!(lock_memory_with(false, true, || true, || true, || true).is_err());
    assert!(lock_memory_with(false, false, || true, || true, || true).is_ok());
    assert!(lock_memory_with(true, false, || false, || true, || false).is_ok());
    assert!(lock_memory_with(true, false, || true, || false, || false).is_ok());
    assert!(lock_memory(false, true).is_err());
    assert!(lock_memory(true, false).is_ok());

    // Exercise ResidencyLockHealth transitions.
    let mut health = ResidencyLockHealth::initial(true);
    assert!(!health.optional_allocations_restricted);
    health.record_relock(false);
    assert!(health.optional_allocations_restricted);
    assert_eq!(health.lock_failures, 1);
    health.record_relock(true);
    assert!(!health.optional_allocations_restricted);
}
