// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/customer/install_lifecycle/tests/quiescence_and_outputs.rs
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::cascade::posture::Posture;

#[test]
fn default_trait_hooks_and_auto_update_outputs_format_json_and_key_values() {
    let mut noop = NoopLifecycleHost;
    assert_eq!(noop.observe_foreign_predecessor_baseline().unwrap(), None);
    let mut sink = Vec::new();
    noop.ensure_recommended_config(&mut sink);
    assert!(sink.is_empty());
    assert!(noop.upgrade_stop().is_none());
    assert!(noop.start_install_progress("verify_release", 4).is_none());

    let mut json_out = Vec::new();
    write_up_to_date_output("v1.0.9", "v1.0.9", true, &mut json_out);
    let parsed: serde_json::Value = serde_json::from_slice(&json_out).unwrap();
    assert_eq!(parsed["state"], "up_to_date");
    assert_eq!(parsed["running"], "v1.0.9");

    let mut kv_out = Vec::new();
    write_up_to_date_output("v1.0.9", "v1.0.9", false, &mut kv_out);
    assert_eq!(
        String::from_utf8(kv_out).unwrap(),
        "NBD_AUTO_UPDATE_STATE=UP_TO_DATE\n"
    );

    let mut def_json = Vec::new();
    write_deferred_output("v1.0.10-rc.4", "SWAP_BUSY", true, &mut def_json);
    let def_parsed: serde_json::Value = serde_json::from_slice(&def_json).unwrap();
    assert_eq!(def_parsed["state"], "deferred");
    assert_eq!(def_parsed["reason"], "SWAP_BUSY");

    let mut def_kv = Vec::new();
    write_deferred_output("v1.0.10-rc.4", "SWAP_BUSY", false, &mut def_kv);
    let def_text = String::from_utf8(def_kv).unwrap();
    assert!(def_text.contains("NBD_AUTO_UPDATE_STATE=DEFERRED"));
    assert!(def_text.contains("NBD_AUTO_UPDATE_REASON=SWAP_BUSY"));

    let log_dir =
        std::env::temp_dir().join(format!("ramshared-auto-update-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&log_dir);
    let log_path = log_dir.join("auto-update.log");
    let committed = CommittedInstall {
        release: "v1.0.10-rc.4".into(),
        selector: log_dir.join("current"),
        posture: Posture::Swap,
        enroll_outcome: None,
    };
    let mut commit_buf = Vec::new();
    finalize_auto_update_outcome(
        &log_path,
        "v1.0.10-rc.4",
        false,
        Ok((
            committed,
            ActivationOutcome::Refused {
                unit: CASCADE_UNIT,
                detail: "mce".into(),
            },
        )),
        &mut commit_buf,
    )
    .unwrap();
    let fail_res = finalize_auto_update_outcome(
        &log_path,
        "v1.0.10-rc.4",
        false,
        Err(fs_error(
            CustomerReason::ActiveSession,
            "busy",
            CustomerState::Active,
        )),
        &mut commit_buf,
    );
    assert!(fail_res.is_err());
    let log_contents = std::fs::read_to_string(&log_path).unwrap();
    assert!(log_contents.contains("activation=REFUSED"));
    assert!(log_contents.contains("FAILED rc="));
    let _ = std::fs::remove_dir_all(&log_dir);
}

#[test]
fn seamless_quiescence_rollback_and_attended_upgrade_enrollment_preserve_safety() {
    let mut units = FakeUnits {
        states: BTreeMap::new(),
    };
    let boot = FakeBoot {
        enabled: BTreeMap::new(),
    };

    // 1. `prepare_seamless_auto_update` + `finish_seamless_auto_update` round-trip cleanly.
    let mut seamless_lc = FakeLifecycle {
        live: LiveRuntimeState {
            supervisor_active: true,
            host_gate_active: true,
            health_active: true,
            health_enabled: true,
            boot_enrolled: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let prep = prepare_seamless_auto_update(&units, &boot, &mut seamless_lc).unwrap();
    let PrepareUpgradeOutcome::Ready(quiescence) = prep else {
        panic!("expected Ready quiescence");
    };
    assert!(quiescence.was_host_gate_active && quiescence.was_health_enabled);
    let (tag, activation) =
        finish_seamless_auto_update(&quiescence, &mut seamless_lc, Ok("applied")).unwrap();
    assert_eq!(tag, "applied");
    assert_eq!(activation, ActivationOutcome::Off);

    // 2. Mid-quiescence disable failure rolls back disabled units and escalates restore failures.
    let mut rollback_lc = FakeLifecycle {
        live: LiveRuntimeState {
            supervisor_active: true,
            host_gate_active: true,
            health_active: true,
            health_enabled: true,
            boot_enrolled: true,
            ..Default::default()
        },
        fail_disable_on: Some(HEALTH_UNIT),
        fail_enable_on: Some(CASCADE_UNIT),
        fail_start_on: Some(SUPERVISOR_UNIT),
        ..Default::default()
    };
    let rb_err = prepare_seamless_auto_update(&units, &boot, &mut rollback_lc).unwrap_err();
    assert_eq!(rb_err.reason, CustomerReason::RecoveryRequired);
    assert!(rb_err.detail.contains("runtime restore failed"));

    // 3. Attended upgrade over an existing selector maps pending drain jobs to DRAIN_DEFERRED,
    // unsafe drain verdicts to DRAIN_UNSAFE, and carries prior boot enrollment into `apply_req`.
    let dir =
        std::env::temp_dir().join(format!("ramshared-attended-upgrade-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let selector = dir.join("current");
    std::fs::write(&selector, "v1.0.10-rc.3").unwrap();

    for (reason_in, expected_code) in [
        (
            "DRAIN_PENDING_JOB_STOP",
            "NBD_INSTALL_REASON=DRAIN_DEFERRED",
        ),
        ("SWAP_HEADROOM_LOW", "NBD_INSTALL_REASON=DRAIN_UNSAFE"),
    ] {
        let mut defer_lc = FakeLifecycle {
            live: LiveRuntimeState {
                cascade_active: true,
                active_managed_swap: true,
                ..Default::default()
            },
            drain: Some(DrainSafetyVerdict {
                safe: false,
                reason: reason_in.into(),
            }),
            ..Default::default()
        };
        let req = base_req(false, false);
        let err = run_attended_apply_with(
            &req,
            &selector,
            None,
            &mut units,
            &boot,
            &mut defer_lc,
            &mut Vec::new(),
            |_, _, _, _| unreachable!(),
        )
        .unwrap_err();
        assert!(err.detail.contains(expected_code), "{}", err.detail);
    }

    // Carry-over of `was_boot_enrolled` when neither `--enroll` nor `--no-enroll` was forced.
    let mut carry_req = base_req(false, false);
    carry_req.no_enroll = false;
    carry_req.approved_version = Some("v1.0.10-rc.4".into());
    let mut carry_lc = FakeLifecycle {
        live: LiveRuntimeState {
            boot_enrolled: true,
            health_active: true,
            supervisor_active: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut saw_enrolled_flag = false;
    run_attended_apply_with(
        &carry_req,
        &selector,
        None,
        &mut units,
        &boot,
        &mut carry_lc,
        &mut Vec::new(),
        |applied_req, _, _, _| {
            saw_enrolled_flag = applied_req.enroll_default;
            Ok(CommittedInstall {
                release: "v1.0.10-rc.4".into(),
                selector: selector.clone(),
                posture: Posture::Swap,
                enroll_outcome: Some(EnrollmentOutcome::Enrolled {
                    warnings: Vec::new(),
                }),
            })
        },
    )
    .unwrap();
    assert!(saw_enrolled_flag);

    // 4. Fresh install with enrollment and `no_activate = false` runs immediate activation.
    let fresh_selector = dir.join("fresh-current");
    let fresh_req = base_req(true, false);
    let mut fresh_lc = FakeLifecycle::default();
    let mut fresh_out = Vec::new();
    run_attended_apply_with(
        &fresh_req,
        &fresh_selector,
        None,
        &mut units,
        &boot,
        &mut fresh_lc,
        &mut fresh_out,
        |_, _, _, _| {
            Ok(CommittedInstall {
                release: "v1.0.10-rc.4".into(),
                selector: fresh_selector.clone(),
                posture: Posture::Swap,
                enroll_outcome: Some(EnrollmentOutcome::Enrolled {
                    warnings: Vec::new(),
                }),
            })
        },
    )
    .unwrap();
    assert!(
        fresh_lc
            .events
            .iter()
            .any(|ev| ev == &format!("start:{CASCADE_UNIT}"))
    );

    // 5. Selector observation error (`ENOTDIR`), `InstallerLock` custody branches,
    // `complete_drain_custody`, `observe_committed_activation`, and post-apply restore failure.
    use crate::customer::install_drain::InstallerLock;
    use crate::customer::transition::TransitionPaths;
    use std::os::unix::fs::PermissionsExt;

    let file_parent = dir.join("regular-file");
    std::fs::write(&file_parent, "not a directory").unwrap();
    let bad_selector = file_parent.join("current");
    let obs_err = run_attended_apply_with(
        &fresh_req,
        &bad_selector,
        None,
        &mut units,
        &boot,
        &mut FakeLifecycle::default(),
        &mut Vec::new(),
        |_, _, _, _| unreachable!(),
    )
    .unwrap_err();
    assert_eq!(obs_err.reason, CustomerReason::ObservationUnavailable);

    let lock_base = dir.join("custody");
    let tpaths = TransitionPaths::under(&lock_base);
    std::fs::create_dir_all(&tpaths.lock_root).unwrap();
    std::fs::create_dir_all(&tpaths.transactions_root).unwrap();
    std::fs::set_permissions(&tpaths.lock_root, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(
        &tpaths.transactions_root,
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let lock = InstallerLock::acquire(&tpaths).unwrap();

    // `prepare_auto_update_quiescence` with `Some((&lock, None))` checks `lock.active_inputs()`.
    let _ = prepare_auto_update_quiescence(
        LiveRuntimeState::default(),
        &mut FakeLifecycle::default(),
        Some((&lock, None)),
    )
    .unwrap();

    // `prepare_upgrade_from_state` with `drained = true` skips direct stop/down calls.
    let drained_ready = prepare_upgrade_from_state(
        LiveRuntimeState {
            cascade_active: true,
            active_managed_swap: true,
            ..Default::default()
        },
        &mut FakeLifecycle::default(),
        true,
    )
    .unwrap();
    assert!(matches!(drained_ready, PrepareUpgradeOutcome::Ready(_)));

    // Fresh install with `Some((&lock, None))` validates no prior install (`line 499`).
    let custody_fresh_sel = dir.join("custody-fresh-current");
    run_attended_apply_with(
        &base_req(false, true),
        &custody_fresh_sel,
        Some((&lock, None)),
        &mut units,
        &boot,
        &mut FakeLifecycle::default(),
        &mut Vec::new(),
        |_, _, _, _| {
            Ok(CommittedInstall {
                release: "v1.0.10-rc.4".into(),
                selector: custody_fresh_sel.clone(),
                posture: Posture::Swap,
                enroll_outcome: None,
            })
        },
    )
    .unwrap();

    // Legacy predecessor with `Some((&lock, None))` on `!installed` and `observe_foreign_predecessor_baseline` error.
    let mut pred_req = base_req(false, true);
    pred_req.allow_legacy_zram_predecessor = true;
    let mut err_pred_lc = FakeLifecycle {
        predecessor: Some(Err(fs_error(
            CustomerReason::ObservationUnavailable,
            "baseline read error",
            CustomerState::UnknownBlocked,
        ))),
        ..Default::default()
    };
    let pred_err = run_attended_apply_with(
        &pred_req,
        &dir.join("pred-fresh-current"),
        Some((&lock, None)),
        &mut units,
        &boot,
        &mut err_pred_lc,
        &mut Vec::new(),
        |_, _, _, _| unreachable!(),
    )
    .unwrap_err();
    assert!(pred_err.detail.contains("baseline read error"));

    // Attended upgrade over existing selector with `Some((&lock, None))` exercises `complete_drain_custody`.
    let mut upgrade_lc = FakeLifecycle {
        live: LiveRuntimeState {
            health_active: true,
            ..Default::default()
        },
        ..Default::default()
    };
    run_attended_apply_with(
        &base_req(false, true),
        &selector,
        Some((&lock, None)),
        &mut units,
        &boot,
        &mut upgrade_lc,
        &mut Vec::new(),
        |_, _, _, _| {
            Ok(CommittedInstall {
                release: "v1.0.10-rc.4".into(),
                selector: selector.clone(),
                posture: Posture::Swap,
                enroll_outcome: None,
            })
        },
    )
    .unwrap();

    complete_drain_custody::<()>(
        Some((&lock, None)),
        &Err(fs_error(
            CustomerReason::ActiveSession,
            "busy",
            CustomerState::Active,
        )),
        &units,
    )
    .unwrap();

    // `observe_committed_activation` for active, inactive+no_activate, and unexpected inactive.
    assert_eq!(
        observe_committed_activation(&units, true).unwrap(),
        ActivationOutcome::Off
    );
    assert!(observe_committed_activation(&units, false).is_err());
    let mut active_units = FakeUnits {
        states: BTreeMap::new(),
    };
    active_units.states.insert(
        CASCADE_UNIT.into(),
        UnitRuntimeStatus {
            active_state: "active".into(),
            file_state: "enabled".into(),
        },
    );
    assert_eq!(
        observe_committed_activation(&active_units, false).unwrap(),
        ActivationOutcome::Active
    );

    // `finish_upgrade_lifecycle` rollback records enable failures on boot-enrolled units.
    let mut fail_restore_lc = FakeLifecycle {
        fail_enable_on: Some(HOST_GATE_UNIT),
        fail_start_on: Some(HEALTH_UNIT),
        ..Default::default()
    };
    let restore_err = finish_upgrade_lifecycle::<()>(
        &UpgradeQuiescenceState {
            was_boot_enrolled: true,
            was_health_enabled: true,
            was_health_active: true,
            ..Default::default()
        },
        &mut fail_restore_lc,
        Err(fs_error(
            CustomerReason::ActiveSession,
            "stage failed",
            CustomerState::Active,
        )),
        |_| false,
        false,
        &mut Vec::new(),
    )
    .unwrap_err();
    assert_eq!(restore_err.reason, CustomerReason::RecoveryRequired);

    // 6. Exercise all `run_attended_apply_with` and `finish_upgrade_lifecycle` arms through one
    // shared concrete closure instantiation so generic region accounting covers the full union.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    let call_attended = |req_arg: &InstallRequest,
                         sel_arg: &Path,
                         cust_arg: Option<(&InstallerLock, Option<&DrainInputs>)>,
                         uh_arg: &mut dyn UnitHost,
                         bh_arg: &dyn BootPolicyHost,
                         lc_arg: &mut dyn LifecycleHost,
                         cb: &mut dyn FnMut(
        &InstallRequest,
        &mut dyn UnitHost,
        Option<&PinnedBaseline>,
        &mut dyn Write,
    ) -> Result<CommittedInstall, CustomerError>| {
        let mut sink = Vec::new();
        run_attended_apply_with(
            req_arg,
            sel_arg,
            cust_arg,
            uh_arg,
            bh_arg,
            lc_arg,
            &mut sink,
            |r, u, p, o| cb(r, u, p, o),
        )
    };

    // (a) Selector ENOTDIR error.
    assert!(
        call_attended(
            &fresh_req,
            &bad_selector,
            None,
            &mut units,
            &boot,
            &mut FakeLifecycle::default(),
            &mut |_, _, _, _| unreachable!(),
        )
        .is_err()
    );

    // (b) Predecessor mode: active runtime refusal, unproved baseline refusal, and installed success.
    let baseline = sample_foreign_baseline();
    assert!(
        call_attended(
            &pred_req,
            &selector,
            Some((&lock, None)),
            &mut units,
            &boot,
            &mut FakeLifecycle {
                live: LiveRuntimeState {
                    cascade_active: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            &mut |_, _, _, _| unreachable!(),
        )
        .is_err()
    );
    assert!(
        call_attended(
            &pred_req,
            &dir.join("unproved-sel"),
            Some((&lock, None)),
            &mut units,
            &boot,
            &mut FakeLifecycle {
                predecessor: Some(Ok(None)),
                ..Default::default()
            },
            &mut |_, _, _, _| unreachable!(),
        )
        .is_err()
    );
    call_attended(
        &pred_req,
        &selector,
        Some((&lock, None)),
        &mut units,
        &boot,
        &mut FakeLifecycle {
            live: LiveRuntimeState {
                active_managed_swap: true,
                ..Default::default()
            },
            predecessor: Some(Ok(Some(baseline))),
            ..Default::default()
        },
        &mut |_, _, _, _| {
            Ok(CommittedInstall {
                release: "v1.0.10-rc.4".into(),
                selector: selector.clone(),
                posture: Posture::Swap,
                enroll_outcome: None,
            })
        },
    )
    .unwrap();

    // (c) Installed host upgrade: deferred drain and successful enrolled upgrade.
    assert!(
        call_attended(
            &carry_req,
            &selector,
            Some((&lock, None)),
            &mut units,
            &boot,
            &mut FakeLifecycle {
                live: LiveRuntimeState {
                    cascade_active: true,
                    ..Default::default()
                },
                drain: Some(DrainSafetyVerdict {
                    safe: false,
                    reason: "DRAIN_PENDING_JOB_STOP".into(),
                }),
                ..Default::default()
            },
            &mut |_, _, _, _| unreachable!(),
        )
        .is_err()
    );
    call_attended(
        &carry_req,
        &selector,
        Some((&lock, None)),
        &mut units,
        &boot,
        &mut FakeLifecycle {
            live: LiveRuntimeState {
                boot_enrolled: true,
                health_active: true,
                ..Default::default()
            },
            ..Default::default()
        },
        &mut |_, _, _, _| {
            Ok(CommittedInstall {
                release: "v1.0.10-rc.4".into(),
                selector: selector.clone(),
                posture: Posture::Swap,
                enroll_outcome: Some(EnrollmentOutcome::Enrolled {
                    warnings: Vec::new(),
                }),
            })
        },
    )
    .unwrap();

    // (d) Fresh install with custody and post-install activation.
    let unified_fresh_sel = dir.join("unified-fresh-sel");
    call_attended(
        &fresh_req,
        &unified_fresh_sel,
        Some((&lock, None)),
        &mut units,
        &boot,
        &mut FakeLifecycle::default(),
        &mut |_, _, _, _| {
            Ok(CommittedInstall {
                release: "v1.0.10-rc.4".into(),
                selector: unified_fresh_sel.clone(),
                posture: Posture::Swap,
                enroll_outcome: Some(EnrollmentOutcome::Enrolled {
                    warnings: Vec::new(),
                }),
            })
        },
    )
    .unwrap();

    // (e) Unified `finish_upgrade_lifecycle` across full activate, no_activate, restore,
    // RecoveryRequired pass-through, and rollback restore failure.
    let call_finish = |q: &UpgradeQuiescenceState,
                       lc_arg: &mut dyn LifecycleHost,
                       res: Result<CommittedInstall, CustomerError>,
                       act_flag: bool,
                       no_act: bool| {
        let mut sink = Vec::new();
        finish_upgrade_lifecycle(q, lc_arg, res, |_| act_flag, no_act, &mut sink)
    };
    let sample_commit = || CommittedInstall {
        release: "v1.0.10-rc.4".into(),
        selector: selector.clone(),
        posture: Posture::Swap,
        enroll_outcome: None,
    };
    let q_health = UpgradeQuiescenceState {
        was_health_enabled: true,
        was_health_active: true,
        ..Default::default()
    };
    assert!(
        call_finish(
            &q_health,
            &mut FakeLifecycle::default(),
            Ok(sample_commit()),
            true,
            false
        )
        .is_ok()
    );
    assert!(
        call_finish(
            &q_health,
            &mut FakeLifecycle::default(),
            Ok(sample_commit()),
            false,
            true
        )
        .is_ok()
    );
    assert!(
        call_finish(
            &q_health,
            &mut FakeLifecycle::default(),
            Ok(sample_commit()),
            false,
            false
        )
        .is_ok()
    );
    assert!(
        call_finish(
            &q_health,
            &mut FakeLifecycle::default(),
            Err(fs_error(
                CustomerReason::RecoveryRequired,
                "already broken",
                CustomerState::RecoveryRequired,
            )),
            false,
            false,
        )
        .is_err()
    );
    assert!(
        call_finish(
            &UpgradeQuiescenceState {
                was_boot_enrolled: true,
                was_health_enabled: true,
                was_health_active: true,
                ..Default::default()
            },
            &mut FakeLifecycle {
                fail_enable_on: Some(HOST_GATE_UNIT),
                fail_start_on: Some(HEALTH_UNIT),
                ..Default::default()
            },
            Err(fs_error(
                CustomerReason::ActiveSession,
                "apply failed",
                CustomerState::Active,
            )),
            false,
            false,
        )
        .is_err()
    );

    let _ = std::fs::remove_dir_all(&dir);
}
