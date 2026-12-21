// SPDX-License-Identifier: MIT
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/customer/install_apply/priority.rs
//! Isolated low-priority short-lived staging worker (`contract requirement`).
//!
//! Lowers niceness and best-effort I/O priority strictly inside a short-lived
//! worker thread that is always joined before return, leaving the parent
//! process, watchdog, unit manager, and serving daemon priorities untouched.

use std::process::Command;
use std::time::{Duration, Instant};

use rustix::process::{getpriority_process, setpriority_process};

use super::super::install_fs::fs_error;
use super::super::{CustomerError, CustomerReason, CustomerState};
use crate::bounded_process::run_capture_command;

pub(crate) const TARGET_STAGE_NICE: i32 = 10;
pub(crate) const IOPRIO_CLASS_NONE: u32 = 0;
pub(crate) const IOPRIO_CLASS_BE: u32 = 2;
pub(crate) const IOPRIO_CLASS_IDLE: u32 = 3;
pub(crate) const TARGET_BE_LEVEL: u32 = 7;

const IONICE_BIN: &str = "/usr/bin/ionice";
const IONICE_TIMEOUT: Duration = Duration::from_secs(2);
const IONICE_MAX_OUTPUT: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PrioritySnapshot {
    pub(crate) nice: i32,
    pub(crate) ioprio_class: u32,
    pub(crate) ioprio_data: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VerifiedStage<T> {
    pub(crate) original: PrioritySnapshot,
    pub(crate) effective: PrioritySnapshot,
    pub(crate) output: T,
}

/// Pure target selection: never raises priority and never promotes an IDLE task (`contract requirement`).
pub(crate) fn compute_target_priority(current: PrioritySnapshot) -> PrioritySnapshot {
    let nice = current.nice.clamp(TARGET_STAGE_NICE, 19);
    let (ioprio_class, ioprio_data) = match current.ioprio_class {
        IOPRIO_CLASS_IDLE => (IOPRIO_CLASS_IDLE, current.ioprio_data.min(7)),
        IOPRIO_CLASS_BE => (
            IOPRIO_CLASS_BE,
            current.ioprio_data.clamp(TARGET_BE_LEVEL, 7),
        ),
        _ => (IOPRIO_CLASS_BE, TARGET_BE_LEVEL),
    };
    PrioritySnapshot {
        nice,
        ioprio_class,
        ioprio_data,
    }
}

fn parse_tid_from_stat(stat: &str) -> Result<u32, CustomerError> {
    stat.split_whitespace()
        .next()
        .and_then(|raw| raw.parse::<u32>().ok())
        .filter(|tid| *tid > 0)
        .ok_or_else(|| priority_err("parse linux tid failed"))
}

fn read_tid_from_path(path: &std::path::Path) -> Result<u32, CustomerError> {
    let stat = std::fs::read_to_string(path)
        .map_err(|_| priority_err("read /proc/thread-self/stat failed"))?;
    parse_tid_from_stat(&stat)
}

fn current_tid() -> Result<u32, CustomerError> {
    read_tid_from_path(std::path::Path::new("/proc/thread-self/stat"))
}

pub(crate) fn parse_ionice_output(text: &str) -> Result<(u32, u32), CustomerError> {
    let trimmed = text.trim();
    if trimmed == "idle" || trimmed.starts_with("idle:") {
        return Ok((IOPRIO_CLASS_IDLE, 0));
    }
    let (class_str, rest) = trimmed
        .split_once(':')
        .ok_or_else(|| priority_err("malformed ionice output"))?;
    let class = match class_str.trim() {
        "none" => IOPRIO_CLASS_NONE,
        "best-effort" => IOPRIO_CLASS_BE,
        "realtime" => 1,
        _ => return Err(priority_err("unknown ionice class")),
    };
    let level = rest
        .trim()
        .strip_prefix("prio ")
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|lvl| *lvl <= 7)
        .ok_or_else(|| priority_err("malformed ionice priority level"))?;
    Ok((class, level))
}

fn query_thread_ioprio(tid: u32) -> Result<(u32, u32), CustomerError> {
    let mut cmd = Command::new(IONICE_BIN);
    cmd.env("LC_ALL", "C").args(["-p", &tid.to_string()]);
    let out = run_capture_command(
        &mut cmd,
        "ionice query",
        IONICE_TIMEOUT,
        IONICE_MAX_OUTPUT,
        |_| {},
    )
    .map_err(|_| priority_err("ionice query execution failed"))?;
    if !out.status.success() {
        return Err(priority_err("ionice query denied"));
    }
    let text = std::str::from_utf8(&out.stdout).map_err(|_| priority_err("ionice non-utf8"))?;
    parse_ionice_output(text)
}

fn set_thread_ioprio(tid: u32, class: u32, level: u32) -> Result<(), CustomerError> {
    let mut cmd = Command::new(IONICE_BIN);
    cmd.env("LC_ALL", "C").args(["-c", &class.to_string()]);
    if class != IOPRIO_CLASS_IDLE {
        cmd.args(["-n", &level.to_string()]);
    }
    cmd.args(["-p", &tid.to_string()]);
    let out = run_capture_command(
        &mut cmd,
        "ionice set",
        IONICE_TIMEOUT,
        IONICE_MAX_OUTPUT,
        |_| {},
    )
    .map_err(|_| priority_err("ionice set execution failed"))?;
    if !out.status.success() {
        return Err(priority_err("ionice change denied"));
    }
    Ok(())
}

pub(crate) fn current_thread_priority() -> Result<PrioritySnapshot, CustomerError> {
    let nice = getpriority_process(None).map_err(|_| priority_err("getpriority failed"))?;
    let tid = current_tid()?;
    let (ioprio_class, ioprio_data) = query_thread_ioprio(tid)?;
    Ok(PrioritySnapshot {
        nice,
        ioprio_class,
        ioprio_data,
    })
}

fn verify_effective_priority(
    target: PrioritySnapshot,
    effective: PrioritySnapshot,
) -> Result<PrioritySnapshot, CustomerError> {
    if effective.ioprio_data != target.ioprio_data
        || effective.nice < target.nice
        || effective.ioprio_class != target.ioprio_class
    {
        return Err(priority_err(
            "effective staging priority verification failed",
        ));
    }
    Ok(effective)
}

fn apply_thread_priority(target: PrioritySnapshot) -> Result<PrioritySnapshot, CustomerError> {
    setpriority_process(None, target.nice).map_err(|_| priority_err("setpriority denied"))?;
    let tid = current_tid()?;
    set_thread_ioprio(tid, target.ioprio_class, target.ioprio_data)?;
    let effective = current_thread_priority()?;
    verify_effective_priority(target, effective)
}

fn prepare_staged_priority(
    deadline: Instant,
    get_prio: fn() -> Result<PrioritySnapshot, CustomerError>,
    apply_prio: fn(PrioritySnapshot) -> Result<PrioritySnapshot, CustomerError>,
) -> Result<(PrioritySnapshot, PrioritySnapshot), CustomerError> {
    let original = get_prio()?;
    let target = compute_target_priority(original);
    let effective = apply_prio(target)?;
    if Instant::now() >= deadline {
        return Err(priority_err("staging deadline expired before effect"));
    }
    Ok((original, effective))
}

fn priority_err(detail: &str) -> CustomerError {
    fs_error(
        CustomerReason::AuthorizationRequired,
        format!("NBD_INSTALL_REASON=STAGE_PRIORITY_FAILED ({detail})"),
        CustomerState::InstalledOff,
    )
}

/// Runs `work` inside a short-lived low-priority worker thread and always joins it (`contract requirement`).
pub(crate) fn stage<T, F>(deadline: Instant, work: F) -> Result<VerifiedStage<T>, CustomerError>
where
    T: Send,
    F: FnOnce() -> Result<T, CustomerError> + Send,
{
    if Instant::now() >= deadline {
        return Err(priority_err("staging deadline expired before worker start"));
    }
    std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .name("ramshared-stage".into())
            .spawn_scoped(scope, move || {
                let (original, effective) = prepare_staged_priority(
                    deadline,
                    current_thread_priority,
                    apply_thread_priority,
                )?;
                let output = work()?;
                Ok(VerifiedStage {
                    original,
                    effective,
                    output,
                })
            })
            .map_err(|_| priority_err("spawn staging worker failed"))?;
        handle
            .join()
            .map_err(|_| priority_err("staging worker panicked"))?
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::cascade::cascade_io::page_cluster::{
        Consent, SettingReceipt, apply_at, read_page_cluster, read_receipt, restore_at,
        verify_page_cluster_reread, write_and_verify_page_cluster, write_durable_receipt,
    };
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn priority_exit_and_page_cluster_restore_respect_other_writers() {
        // 1. Pure target math + tid/ionice parser + priority verification & post-apply deadline.
        assert!(read_tid_from_path(std::path::Path::new("/nonexistent/ramshared/stat")).is_err());
        assert!(parse_tid_from_stat("").is_err());
        assert!(parse_tid_from_stat("0 (zero)").is_err());
        assert_eq!(parse_tid_from_stat("1234 (worker) R").unwrap(), 1234);
        assert!(
            verify_effective_priority(
                PrioritySnapshot {
                    nice: TARGET_STAGE_NICE,
                    ioprio_class: IOPRIO_CLASS_BE,
                    ioprio_data: TARGET_BE_LEVEL,
                },
                PrioritySnapshot {
                    nice: 0,
                    ioprio_class: IOPRIO_CLASS_BE,
                    ioprio_data: TARGET_BE_LEVEL,
                },
            )
            .is_err()
        );
        assert!(
            verify_effective_priority(
                PrioritySnapshot {
                    nice: TARGET_STAGE_NICE,
                    ioprio_class: IOPRIO_CLASS_BE,
                    ioprio_data: TARGET_BE_LEVEL,
                },
                PrioritySnapshot {
                    nice: TARGET_STAGE_NICE,
                    ioprio_class: IOPRIO_CLASS_NONE,
                    ioprio_data: 0,
                },
            )
            .is_err()
        );
        assert!(
            prepare_staged_priority(
                Instant::now() - Duration::from_millis(1),
                || Ok(PrioritySnapshot {
                    nice: 0,
                    ioprio_class: IOPRIO_CLASS_NONE,
                    ioprio_data: 0,
                }),
                Ok,
            )
            .is_err()
        );
        assert_eq!(
            parse_ionice_output("none: prio 0\n").unwrap(),
            (IOPRIO_CLASS_NONE, 0)
        );
        assert_eq!(
            parse_ionice_output("best-effort: prio 7\n").unwrap(),
            (IOPRIO_CLASS_BE, 7)
        );
        assert_eq!(
            parse_ionice_output("idle\n").unwrap(),
            (IOPRIO_CLASS_IDLE, 0)
        );
        assert_eq!(
            parse_ionice_output("idle: prio 0\n").unwrap(),
            (IOPRIO_CLASS_IDLE, 0)
        );
        assert_eq!(parse_ionice_output("realtime: prio 4\n").unwrap(), (1, 4));
        assert!(parse_ionice_output("garbage").is_err());
        assert!(parse_ionice_output("unknown: prio 0").is_err());
        assert!(parse_ionice_output("best-effort: prio 9").is_err());

        let target = PrioritySnapshot {
            nice: TARGET_STAGE_NICE,
            ioprio_class: IOPRIO_CLASS_BE,
            ioprio_data: TARGET_BE_LEVEL,
        };
        assert!(
            verify_effective_priority(
                target,
                PrioritySnapshot {
                    ioprio_data: 0,
                    ..target
                }
            )
            .is_err()
        );
        let be_mid = PrioritySnapshot {
            nice: 5,
            ioprio_class: IOPRIO_CLASS_BE,
            ioprio_data: 2,
        };
        assert_eq!(
            compute_target_priority(be_mid),
            PrioritySnapshot {
                nice: TARGET_STAGE_NICE,
                ioprio_class: IOPRIO_CLASS_BE,
                ioprio_data: TARGET_BE_LEVEL,
            }
        );
        assert!(query_thread_ioprio(u32::MAX).is_err());
        assert!(set_thread_ioprio(u32::MAX, IOPRIO_CLASS_BE, 7).is_err());
        assert!(set_thread_ioprio(u32::MAX, IOPRIO_CLASS_IDLE, 0).is_err());
        assert!(
            stage(
                Instant::now() + Duration::from_secs(5),
                || -> Result<(), CustomerError> { panic!("simulated worker panic") },
            )
            .is_err()
        );

        let idle = PrioritySnapshot {
            nice: 15,
            ioprio_class: IOPRIO_CLASS_IDLE,
            ioprio_data: 0,
        };
        assert_eq!(compute_target_priority(idle), idle);
        let normal = PrioritySnapshot {
            nice: 0,
            ioprio_class: IOPRIO_CLASS_NONE,
            ioprio_data: 0,
        };
        assert_eq!(compute_target_priority(normal), target);

        // 2. Live short-lived staging worker lowers its own priority while parent stays unchanged.
        let parent_before = current_thread_priority().unwrap();
        let mut staged_value = 0;
        let staged = stage(Instant::now() + Duration::from_secs(5), || {
            staged_value = 42usize;
            current_thread_priority()
        })
        .unwrap();
        let parent_after = current_thread_priority().unwrap();
        assert_eq!(staged_value, 42);
        assert_eq!(staged.output, staged.effective);
        assert_eq!(staged.original, parent_before);
        assert_eq!(staged.effective.nice, target.nice.max(parent_before.nice));
        // contract requirement preserves an inherited idle class instead of promoting it to best effort.
        if parent_before.ioprio_class == IOPRIO_CLASS_IDLE {
            assert_eq!(staged.effective.ioprio_class, IOPRIO_CLASS_IDLE);
            assert_eq!(staged.effective.ioprio_data, parent_before.ioprio_data);
        } else {
            assert_eq!(staged.effective.ioprio_class, IOPRIO_CLASS_BE);
            assert_eq!(staged.effective.ioprio_data, TARGET_BE_LEVEL);
        }
        assert_eq!(
            parent_before, parent_after,
            "parent priority must remain completely untouched"
        );
        assert!(stage(Instant::now() - Duration::from_millis(1), || Ok(())).is_err());

        // 3. Page-cluster tuning receipt: consent, reread, external writer race, reboot, replay 2x.
        let tmp = std::env::temp_dir().join(format!("ramshared-t7b-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let sysctl_dir = tmp.join("vm");
        std::fs::create_dir_all(&sysctl_dir).unwrap();
        let pc_file = sysctl_dir.join("page-cluster");
        let receipt_path = tmp.join("page-cluster-receipt.json");
        let boot_a = "11111111-2222-4333-8444-555555555555";
        let boot_b = "99999999-2222-4333-8444-555555555555";

        std::fs::write(&pc_file, "0\n").unwrap();
        let no_consent = Consent {
            attended_zram_activation: false,
            allow_page_cluster_zero: false,
            boot_id: boot_a.into(),
            generation: 1,
        };
        let zero_rec = apply_at(&sysctl_dir, &receipt_path, &no_consent, boot_a).unwrap();
        assert!(!zero_rec.owned_change);
        assert_eq!(zero_rec.prior_value, 0);

        std::fs::write(&pc_file, "3\n").unwrap();
        assert!(apply_at(&sysctl_dir, &receipt_path, &no_consent, boot_a).is_err());
        assert_eq!(std::fs::read_to_string(&pc_file).unwrap().trim(), "3");

        let consent = Consent {
            attended_zram_activation: true,
            allow_page_cluster_zero: true,
            boot_id: boot_a.into(),
            generation: 7,
        };
        let applied = apply_at(&sysctl_dir, &receipt_path, &consent, boot_a).unwrap();
        assert!(applied.owned_change);
        assert_eq!(applied.prior_value, 3);
        assert_eq!(std::fs::read_to_string(&pc_file).unwrap().trim(), "0");
        assert_eq!(read_receipt(&receipt_path).unwrap(), applied);

        assert!(restore_at(&sysctl_dir, &receipt_path, boot_b).is_err());
        assert_eq!(std::fs::read_to_string(&pc_file).unwrap().trim(), "0");

        std::fs::write(&pc_file, "2\n").unwrap();
        assert!(restore_at(&sysctl_dir, &receipt_path, boot_a).is_err());
        assert_eq!(std::fs::read_to_string(&pc_file).unwrap().trim(), "2");

        std::fs::write(&pc_file, "0\n").unwrap();
        assert!(restore_at(&sysctl_dir, &receipt_path, boot_a).unwrap());
        assert_eq!(std::fs::read_to_string(&pc_file).unwrap().trim(), "3");
        assert!(!restore_at(&sysctl_dir, &receipt_path, boot_a).unwrap());

        std::fs::write(&receipt_path, b"{\"schema_version\":1").unwrap();
        assert!(read_receipt(&receipt_path).is_err());
        std::fs::write(&receipt_path, b"").unwrap();
        assert!(read_receipt(&receipt_path).is_err());
        std::fs::write(&receipt_path, vec![b' '; 5000]).unwrap();
        assert!(read_receipt(&receipt_path).is_err());
        let bad_schema = serde_json::to_vec(&SettingReceipt {
            schema_version: 99,
            boot_id: boot_a.into(),
            generation: 1,
            prior_value: 3,
            requested_value: 0,
            owned_change: true,
        })
        .unwrap();
        std::fs::write(&receipt_path, &bad_schema).unwrap();
        assert!(read_receipt(&receipt_path).is_err());
        let unowned_rec = serde_json::to_vec(&SettingReceipt {
            schema_version: 1,
            boot_id: boot_a.into(),
            generation: 1,
            prior_value: 0,
            requested_value: 0,
            owned_change: false,
        })
        .unwrap();
        std::fs::write(&receipt_path, &unowned_rec).unwrap();
        assert!(!restore_at(&sysctl_dir, &receipt_path, boot_a).unwrap());
        assert!(!receipt_path.exists());
        assert!(read_receipt(&tmp.join("missing-receipt.json")).is_err());

        // Missing sysctl dir, malformed non-integer page-cluster, and symlink page-cluster refuse.
        assert!(apply_at(&tmp.join("missing-vm"), &receipt_path, &consent, boot_a).is_err());
        std::fs::write(&pc_file, "not-a-number\n").unwrap();
        assert!(apply_at(&sysctl_dir, &receipt_path, &consent, boot_a).is_err());
        std::fs::remove_file(&pc_file).unwrap();
        assert!(apply_at(&sysctl_dir, &receipt_path, &consent, boot_a).is_err());
        let link_target = tmp.join("outside-pc");
        std::fs::write(&link_target, "3\n").unwrap();
        std::os::unix::fs::symlink(&link_target, &pc_file).unwrap();
        assert!(apply_at(&sysctl_dir, &receipt_path, &consent, boot_a).is_err());

        // Direct read/write/reread/receipt adverse cases (EISDIR, EACCES, mismatch, missing parent).
        std::fs::remove_file(&pc_file).unwrap();
        std::fs::create_dir(&pc_file).unwrap();
        assert!(read_page_cluster(&sysctl_dir).is_err());
        std::fs::remove_dir(&pc_file).unwrap();
        std::fs::write(&pc_file, "3\n").unwrap();
        std::fs::set_permissions(&pc_file, std::fs::Permissions::from_mode(0o444)).unwrap();
        assert!(write_and_verify_page_cluster(&sysctl_dir, 0).is_err());
        std::fs::set_permissions(&pc_file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(write_and_verify_page_cluster(&tmp.join("missing-vm"), 0).is_err());
        assert!(verify_page_cluster_reread(0, 3).is_err());
        assert!(write_durable_receipt(std::path::Path::new("/"), &applied).is_err());
        assert!(
            write_durable_receipt(&tmp.join("no-such-dir").join("receipt.json"), &applied).is_err()
        );

        let _ = SettingReceipt::default();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
