// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/customer/install_lifecycle/tests.rs
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use super::*;
use crate::customer::install_args::{InstallMode, InstallRequest};
use crate::customer::install_units::UnitRuntimeStatus;

mod native_observation;
mod quiescence_and_outputs;

pub(in crate::customer) struct NoopLifecycleHost;

impl LifecycleHost for NoopLifecycleHost {
    fn observe_live_state(
        &self,
        _unit_host: &dyn UnitHost,
        _boot_host: &dyn BootPolicyHost,
    ) -> Result<LiveRuntimeState, CustomerError> {
        Ok(LiveRuntimeState::default())
    }
    fn evaluate_drain_safety(&self) -> Result<DrainSafetyVerdict, CustomerError> {
        Ok(DrainSafetyVerdict {
            safe: true,
            reason: "noop".to_owned(),
        })
    }
    fn stop_unit(&mut self, _unit: &str) -> Result<(), CustomerError> {
        Ok(())
    }
    fn start_unit(&mut self, _unit: &str) -> Result<(), CustomerError> {
        Ok(())
    }
    fn disable_unit(&mut self, _unit: &str) -> Result<(), CustomerError> {
        Ok(())
    }
    fn enable_unit(&mut self, _unit: &str) -> Result<(), CustomerError> {
        Ok(())
    }
    fn run_ordered_down(&mut self) -> Result<(), CustomerError> {
        Ok(())
    }
}

struct FakeUnits {
    states: BTreeMap<String, UnitRuntimeStatus>,
}

impl UnitHost for FakeUnits {
    fn query_unit(&self, unit: &str) -> Result<UnitRuntimeStatus, CustomerError> {
        Ok(self.states.get(unit).cloned().unwrap_or(UnitRuntimeStatus {
            active_state: "inactive".to_owned(),
            file_state: "disabled".to_owned(),
        }))
    }
    fn daemon_reload(&mut self) -> Result<(), CustomerError> {
        Ok(())
    }
    fn sync_selected_release(&mut self) -> Result<(), CustomerError> {
        Ok(())
    }
}

struct FakeBoot {
    enabled: BTreeMap<String, bool>,
}

impl BootPolicyHost for FakeBoot {
    fn enable_unit(&self, _unit: &str) -> Result<(), String> {
        Ok(())
    }
    fn disable_unit(&self, _unit: &str) -> Result<(), String> {
        Ok(())
    }
    fn unit_is_enabled(&self, unit: &str) -> Result<bool, String> {
        Ok(*self.enabled.get(unit).unwrap_or(&false))
    }
}

#[derive(Default)]
struct FakeLifecycle {
    live: LiveRuntimeState,
    predecessor: Option<Result<Option<PinnedBaseline>, CustomerError>>,
    drain: Option<DrainSafetyVerdict>,
    fail_start_on: Option<&'static str>,
    fail_stop_on: Option<&'static str>,
    fail_disable_on: Option<&'static str>,
    fail_enable_on: Option<&'static str>,
    fail_down: bool,
    events: Vec<String>,
}

impl LifecycleHost for FakeLifecycle {
    fn observe_live_state(
        &self,
        _unit_host: &dyn UnitHost,
        _boot_host: &dyn BootPolicyHost,
    ) -> Result<LiveRuntimeState, CustomerError> {
        Ok(self.live.clone())
    }
    fn observe_foreign_predecessor_baseline(
        &self,
    ) -> Result<Option<PinnedBaseline>, CustomerError> {
        match &self.predecessor {
            Some(Ok(opt)) => Ok(opt.clone()),
            Some(Err(err)) => Err(err.clone()),
            None => Ok(None),
        }
    }
    fn evaluate_drain_safety(&self) -> Result<DrainSafetyVerdict, CustomerError> {
        Ok(self.drain.clone().unwrap_or(DrainSafetyVerdict {
            safe: true,
            reason: "safe".to_owned(),
        }))
    }
    fn stop_unit(&mut self, unit: &str) -> Result<(), CustomerError> {
        self.events.push(format!("stop:{unit}"));
        if self.fail_stop_on == Some(unit) {
            return Err(fs_error(
                CustomerReason::ActiveSession,
                format!("stop failed on {unit}"),
                CustomerState::Active,
            ));
        }
        Ok(())
    }
    fn start_unit(&mut self, unit: &str) -> Result<(), CustomerError> {
        self.events.push(format!("start:{unit}"));
        if self.fail_start_on == Some(unit) {
            return Err(fs_error(
                CustomerReason::UnsupportedSurface,
                format!("hardware-health refused {unit}"),
                CustomerState::InstalledOff,
            ));
        }
        Ok(())
    }
    fn disable_unit(&mut self, unit: &str) -> Result<(), CustomerError> {
        self.events.push(format!("disable:{unit}"));
        if self.fail_disable_on == Some(unit) {
            return Err(fs_error(
                CustomerReason::RecoveryRequired,
                format!("disable failed on {unit}"),
                CustomerState::RecoveryRequired,
            ));
        }
        Ok(())
    }
    fn enable_unit(&mut self, unit: &str) -> Result<(), CustomerError> {
        self.events.push(format!("enable:{unit}"));
        if self.fail_enable_on == Some(unit) {
            return Err(fs_error(
                CustomerReason::RecoveryRequired,
                format!("enable failed on {unit}"),
                CustomerState::RecoveryRequired,
            ));
        }
        Ok(())
    }
    fn run_ordered_down(&mut self) -> Result<(), CustomerError> {
        self.events.push("down".to_owned());
        if self.fail_down {
            return Err(fs_error(
                CustomerReason::ActiveSession,
                "swapoff refused".to_owned(),
                CustomerState::Active,
            ));
        }
        Ok(())
    }
}

fn base_req(enroll_default: bool, no_activate: bool) -> InstallRequest {
    InstallRequest {
        mode: InstallMode::Apply,
        approved_version: None,
        approved_manifest_sha256: None,
        lower_sink: None,
        posture: None,
        enroll_default,
        no_enroll: !enroll_default,
        no_activate,
        allow_legacy_zram_predecessor: false,
        bundle_root: None,
        target_release: None,
        running: None,
        previous_bundle: None,
        keyring: None,
        policy: None,
        legacy_unit_approvals: Vec::new(),
        json: false,
    }
}

#[test]
fn should_activate_after_install_honors_enrollment_and_no_activate() {
    let enrolled = EnrollmentOutcome::Enrolled {
        warnings: Vec::new(),
    };
    let warned = EnrollmentOutcome::Warned {
        warning: "enrollment-boot-policy",
    };
    assert!(should_activate_after_install(
        &base_req(true, false),
        Some(&enrolled)
    ));
    assert!(!should_activate_after_install(
        &base_req(true, true),
        Some(&enrolled)
    ));
    assert!(!should_activate_after_install(
        &base_req(false, false),
        Some(&enrolled)
    ));
    assert!(!should_activate_after_install(
        &base_req(true, false),
        Some(&warned)
    ));
    assert!(!should_activate_after_install(&base_req(true, false), None));
}

#[test]
fn observe_systemd_runtime_maps_active_enabled_and_boot_enrollment() {
    let mut states = BTreeMap::new();
    states.insert(
        CASCADE_UNIT.to_owned(),
        UnitRuntimeStatus {
            active_state: "active".to_owned(),
            file_state: "enabled".to_owned(),
        },
    );
    states.insert(
        SUPERVISOR_UNIT.to_owned(),
        UnitRuntimeStatus {
            active_state: "activating".to_owned(),
            file_state: "enabled".to_owned(),
        },
    );
    states.insert(
        HEALTH_UNIT.to_owned(),
        UnitRuntimeStatus {
            active_state: "inactive".to_owned(),
            file_state: "enabled-runtime".to_owned(),
        },
    );
    let units = FakeUnits { states };
    let mut enabled = BTreeMap::new();
    for u in [HOST_GATE_UNIT, SUPERVISOR_UNIT, CASCADE_UNIT] {
        enabled.insert(u.to_owned(), true);
    }
    let boot = FakeBoot { enabled };
    let obs = observe_systemd_runtime(&units, &boot, true).unwrap();
    assert!(obs.cascade_active);
    assert!(obs.supervisor_active);
    assert!(!obs.health_active);
    assert!(obs.health_enabled);
    assert!(obs.boot_enrolled);
    assert!(obs.active_managed_swap);
}

#[test]
fn legacy_unenrolled_install_observes_missing_prerequisites_only_while_inert() {
    struct UnavailableBoot;
    impl BootPolicyHost for UnavailableBoot {
        fn enable_unit(&self, _unit: &str) -> Result<(), String> {
            panic!("observation must never enable a unit")
        }
        fn disable_unit(&self, _unit: &str) -> Result<(), String> {
            panic!("observation must never disable a unit")
        }
        fn unit_is_enabled(&self, unit: &str) -> Result<bool, String> {
            Err(format!("{unit} unavailable"))
        }
    }
    let mut units = FakeUnits {
        states: [SUPERVISOR_UNIT, HOST_GATE_UNIT]
            .into_iter()
            .map(|unit| {
                (
                    unit.to_owned(),
                    UnitRuntimeStatus {
                        active_state: "inactive".to_owned(),
                        file_state: String::new(),
                    },
                )
            })
            .collect(),
    };
    assert_eq!(
        observe_systemd_runtime(&units, &UnavailableBoot, false).unwrap(),
        LiveRuntimeState::default()
    );
    assert!(observe_systemd_runtime(&units, &UnavailableBoot, true).is_err());
    units.states.remove(HOST_GATE_UNIT);
    assert!(observe_systemd_runtime(&units, &UnavailableBoot, false).is_err());
}

#[test]
fn prepare_upgrade_quiesces_and_restores_a_standalone_host_gate() {
    let mut lifecycle = FakeLifecycle::default();
    let prior = LiveRuntimeState {
        host_gate_active: true,
        ..LiveRuntimeState::default()
    };
    assert!(prior.needs_upgrade_quiescence());
    let PrepareUpgradeOutcome::Ready(saved) =
        prepare_upgrade_from_state(prior, &mut lifecycle, false).unwrap()
    else {
        panic!("expected quiescence");
    };
    assert_eq!(lifecycle.events, [format!("stop:{HOST_GATE_UNIT}")]);
    assert!(saved.was_host_gate_active);
    lifecycle.events.clear();
    assert_eq!(
        restore_runtime(&saved, &mut lifecycle),
        ActivationOutcome::Off
    );
    assert_eq!(lifecycle.events, [format!("start:{HOST_GATE_UNIT}")]);
}

#[test]
fn activate_installed_units_starts_in_strict_order_and_fails_closed() {
    let mut host = FakeLifecycle::default();
    assert_eq!(
        activate_installed_units(&mut host, false),
        ActivationOutcome::Active
    );
    assert_eq!(
        host.events,
        vec![
            format!("start:{HEALTH_UNIT}"),
            format!("start:{SUPERVISOR_UNIT}"),
            format!("start:{HOST_GATE_UNIT}"),
            format!("start:{CASCADE_UNIT}"),
        ]
    );

    let mut no_supervisor = FakeLifecycle {
        fail_start_on: Some(SUPERVISOR_UNIT),
        ..Default::default()
    };
    assert!(matches!(
        activate_installed_units(&mut no_supervisor, false),
        ActivationOutcome::Refused {
            unit: SUPERVISOR_UNIT,
            ..
        }
    ));
    assert_eq!(
        no_supervisor.events,
        [
            format!("start:{HEALTH_UNIT}"),
            format!("start:{SUPERVISOR_UNIT}")
        ]
    );
    let mut refused_host = FakeLifecycle {
        fail_start_on: Some(HOST_GATE_UNIT),
        ..Default::default()
    };
    let outcome = activate_installed_units(&mut refused_host, false);
    assert!(matches!(
        outcome,
        ActivationOutcome::Refused {
            unit,
            ..
        } if unit == HOST_GATE_UNIT
    ));
    // Must stop before starting supervisor or cascade after host-gate refuses.
    assert_eq!(
        refused_host.events,
        vec![
            format!("start:{HEALTH_UNIT}"),
            format!("start:{SUPERVISOR_UNIT}"),
            format!("start:{HOST_GATE_UNIT}")
        ]
    );

    let mut health_host = FakeLifecycle::default();
    assert_eq!(
        activate_installed_units(&mut health_host, true),
        ActivationOutcome::Active
    );
    assert_eq!(health_host.events, vec![format!("start:{HEALTH_UNIT}")]);
}

#[test]
fn seamless_auto_update_defers_with_zero_mutations_when_drain_is_unsafe() {
    let units = FakeUnits {
        states: BTreeMap::new(),
    };
    let boot = FakeBoot {
        enabled: BTreeMap::new(),
    };
    let mut host = FakeLifecycle {
        live: LiveRuntimeState {
            cascade_active: false,
            supervisor_active: true,
            host_gate_active: false,
            health_active: true,
            health_enabled: true,
            boot_enrolled: true,
            active_managed_swap: true,
        },
        drain: Some(DrainSafetyVerdict {
            safe: false,
            reason: "host_memory_unverified".to_owned(),
        }),
        ..Default::default()
    };
    let outcome = prepare_seamless_auto_update(&units, &boot, &mut host).unwrap();
    assert_eq!(
        outcome,
        PrepareUpgradeOutcome::Deferred("host_memory_unverified".to_owned())
    );
    assert!(host.events.is_empty());

    let mut text = Vec::new();
    write_deferred_output("v0.15.0-2", "host_memory_unverified", false, &mut text);
    let s = String::from_utf8(text).unwrap();
    assert!(s.contains("NBD_AUTO_UPDATE_STATE=DEFERRED"));
    assert!(s.contains("NBD_AUTO_UPDATE_REASON=host_memory_unverified"));

    let mut json_buf = Vec::new();
    write_deferred_output("v0.15.0-2", "host_memory_unverified", true, &mut json_buf);
    let parsed: serde_json::Value = serde_json::from_slice(&json_buf).unwrap();
    assert_eq!(parsed["state"], "deferred");
    assert_eq!(parsed["reason"], "host_memory_unverified");
}

#[test]
fn installed_update_submits_stop_only_for_an_admitted_drain_route() {
    let units = FakeUnits {
        states: BTreeMap::new(),
    };
    let boot = FakeBoot {
        enabled: BTreeMap::new(),
    };
    for (safe, reason) in [
        (false, "host_memory_unverified"),
        (true, "ssd_absorber_available"),
    ] {
        let mut host = FakeLifecycle {
            live: LiveRuntimeState {
                cascade_active: true,
                supervisor_active: true,
                host_gate_active: false,
                health_active: true,
                health_enabled: true,
                boot_enrolled: true,
                active_managed_swap: true,
            },
            drain: Some(DrainSafetyVerdict {
                safe,
                reason: reason.into(),
            }),
            ..Default::default()
        };
        let outcome = prepare_seamless_auto_update(&units, &boot, &mut host).unwrap();
        if safe {
            assert!(matches!(outcome, PrepareUpgradeOutcome::Ready(_)));
            assert_eq!(
                host.events.first().unwrap(),
                &format!("stop:{CASCADE_UNIT}")
            );
            assert_eq!(host.events.get(1).map(String::as_str), Some("down"));
        } else {
            assert_eq!(outcome, PrepareUpgradeOutcome::Deferred(reason.into()));
            assert!(host.events.is_empty());
        }
    }
}

#[test]
fn seamless_auto_update_drains_quiesces_and_reactivates_on_success() {
    let units = FakeUnits {
        states: BTreeMap::new(),
    };
    let boot = FakeBoot {
        enabled: BTreeMap::new(),
    };
    let mut host = FakeLifecycle {
        live: LiveRuntimeState {
            cascade_active: true,
            supervisor_active: true,
            host_gate_active: false,
            health_active: true,
            health_enabled: true,
            boot_enrolled: true,
            active_managed_swap: true,
        },
        drain: Some(DrainSafetyVerdict {
            safe: true,
            reason: "safe".to_owned(),
        }),
        ..Default::default()
    };
    let PrepareUpgradeOutcome::Ready(quiescence) =
        prepare_seamless_auto_update(&units, &boot, &mut host).unwrap()
    else {
        panic!("expected Ready");
    };
    assert!(quiescence.was_active);
    assert!(quiescence.was_boot_enrolled);
    assert_eq!(
        host.events,
        vec![
            format!("stop:{CASCADE_UNIT}"),
            "down".to_owned(),
            format!("stop:{SUPERVISOR_UNIT}"),
            format!("stop:{HEALTH_UNIT}"),
            format!("disable:{CASCADE_UNIT}"),
            format!("disable:{SUPERVISOR_UNIT}"),
            format!("disable:{HOST_GATE_UNIT}"),
            format!("disable:{HEALTH_UNIT}"),
        ]
    );

    host.events.clear();
    let (val, act) = finish_seamless_auto_update(&quiescence, &mut host, Ok("ok")).unwrap();
    assert_eq!(val, "ok");
    assert_eq!(act, ActivationOutcome::Active);
    assert_eq!(
        host.events,
        vec![
            format!("start:{HEALTH_UNIT}"),
            format!("start:{SUPERVISOR_UNIT}"),
            format!("start:{HOST_GATE_UNIT}"),
            format!("start:{CASCADE_UNIT}"),
        ]
    );
}

#[test]
fn seamless_auto_update_restores_prior_units_and_tiers_on_apply_failure() {
    let quiescence = UpgradeQuiescenceState {
        was_active: true,
        was_supervisor_active: true,
        was_host_gate_active: false,
        was_boot_enrolled: true,
        was_health_active: true,
        was_health_enabled: true,
    };
    let mut host = FakeLifecycle::default();
    let apply_err = fs_error(
        CustomerReason::IdentityChanged,
        "staged digest mismatch",
        CustomerState::InstalledOff,
    );
    let err =
        finish_seamless_auto_update::<()>(&quiescence, &mut host, Err(apply_err)).unwrap_err();
    assert!(err.detail.contains("staged digest mismatch"));
    assert_eq!(
        host.events,
        vec![
            format!("enable:{HOST_GATE_UNIT}"),
            format!("enable:{SUPERVISOR_UNIT}"),
            format!("enable:{CASCADE_UNIT}"),
            format!("enable:{HEALTH_UNIT}"),
            format!("start:{HEALTH_UNIT}"),
            format!("start:{SUPERVISOR_UNIT}"),
            format!("start:{HOST_GATE_UNIT}"),
            format!("start:{CASCADE_UNIT}"),
        ]
    );

    // If restoration itself fails, escalate to RecoveryRequired.
    let mut broken = FakeLifecycle {
        fail_enable_on: Some(HEALTH_UNIT),
        fail_start_on: Some(HOST_GATE_UNIT),
        ..Default::default()
    };
    let apply_err2 = fs_error(
        CustomerReason::IdentityChanged,
        "apply failed",
        CustomerState::InstalledOff,
    );
    let err2 =
        finish_seamless_auto_update::<()>(&quiescence, &mut broken, Err(apply_err2)).unwrap_err();
    assert_eq!(err2.reason, CustomerReason::RecoveryRequired);
    assert!(err2.detail.contains("runtime restore failed"));

    let mut uncertain = FakeLifecycle::default();
    let rollback_err = fs_error(
        CustomerReason::RecoveryRequired,
        "package rollback incomplete",
        CustomerState::RecoveryRequired,
    );
    let err = finish_seamless_auto_update::<()>(&quiescence, &mut uncertain, Err(rollback_err))
        .unwrap_err();
    assert_eq!(err.state, CustomerState::RecoveryRequired);
    assert!(uncertain.events.is_empty());
}

#[test]
fn seamless_auto_update_handles_health_only_and_partial_disable_rollback() {
    let units = FakeUnits {
        states: BTreeMap::new(),
    };
    let boot = FakeBoot {
        enabled: BTreeMap::new(),
    };
    // Non-enrolled host with health monitor active & enabled.
    let mut health_only = FakeLifecycle {
        live: LiveRuntimeState {
            cascade_active: false,
            supervisor_active: false,
            host_gate_active: false,
            health_active: true,
            health_enabled: true,
            boot_enrolled: false,
            active_managed_swap: false,
        },
        ..Default::default()
    };
    let PrepareUpgradeOutcome::Ready(q) =
        prepare_seamless_auto_update(&units, &boot, &mut health_only).unwrap()
    else {
        panic!("expected Ready");
    };
    assert!(!q.was_active);
    assert!(!q.was_boot_enrolled);
    assert!(q.was_health_active);
    assert!(q.was_health_enabled);
    health_only.events.clear();
    let (_, act) = finish_seamless_auto_update(&q, &mut health_only, Ok(())).unwrap();
    assert_eq!(act, ActivationOutcome::Off);
    assert_eq!(
        health_only.events,
        vec![
            format!("enable:{HEALTH_UNIT}"),
            format!("start:{HEALTH_UNIT}")
        ]
    );

    // Failure during disable rolls back previously disabled units.
    let mut partial = FakeLifecycle {
        live: LiveRuntimeState {
            boot_enrolled: true,
            health_enabled: true,
            ..Default::default()
        },
        fail_disable_on: Some(SUPERVISOR_UNIT),
        ..Default::default()
    };
    assert!(prepare_seamless_auto_update(&units, &boot, &mut partial).is_err());
    assert_eq!(
        partial.events,
        vec![
            format!("disable:{CASCADE_UNIT}"),
            format!("disable:{SUPERVISOR_UNIT}"),
            format!("enable:{CASCADE_UNIT}"),
        ]
    );

    let mut failed_stop = FakeLifecycle {
        live: LiveRuntimeState {
            supervisor_active: true,
            host_gate_active: false,
            health_active: true,
            ..Default::default()
        },
        fail_stop_on: Some(HEALTH_UNIT),
        ..Default::default()
    };
    assert!(prepare_seamless_auto_update(&units, &boot, &mut failed_stop).is_err());
    assert_eq!(
        failed_stop.events,
        [
            format!("stop:{SUPERVISOR_UNIT}"),
            format!("stop:{HEALTH_UNIT}"),
            format!("start:{SUPERVISOR_UNIT}"),
        ]
    );

    // Quiescent Off host finishes Off without starting anything.
    let mut off_host = FakeLifecycle::default();
    let off_q = UpgradeQuiescenceState::default();
    let (_, off_act) = finish_seamless_auto_update(&off_q, &mut off_host, Ok(())).unwrap();
    assert_eq!(off_act, ActivationOutcome::Off);
    assert!(off_host.events.is_empty());

    // Health-only rollback failure path.
    let mut h_fail = FakeLifecycle {
        fail_start_on: Some(HEALTH_UNIT),
        ..Default::default()
    };
    let h_err = finish_seamless_auto_update::<()>(
        &q,
        &mut h_fail,
        Err(fs_error(
            CustomerReason::IdentityChanged,
            "boom",
            CustomerState::InstalledOff,
        )),
    )
    .unwrap_err();
    assert_eq!(h_err.reason, CustomerReason::RecoveryRequired);
}

#[test]
fn noop_lifecycle_host_returns_quiescent_defaults() {
    let units = FakeUnits {
        states: BTreeMap::new(),
    };
    let boot = FakeBoot {
        enabled: BTreeMap::new(),
    };
    let mut noop = NoopLifecycleHost;
    assert_eq!(
        noop.observe_live_state(&units, &boot).unwrap(),
        LiveRuntimeState::default()
    );
    assert!(noop.evaluate_drain_safety().unwrap().safe);
    noop.stop_unit(CASCADE_UNIT).unwrap();
    noop.start_unit(CASCADE_UNIT).unwrap();
    noop.disable_unit(CASCADE_UNIT).unwrap();
    noop.enable_unit(CASCADE_UNIT).unwrap();
    noop.run_ordered_down().unwrap();

    let mut text = Vec::new();
    write_up_to_date_output("v1", "v1", false, &mut text);
    assert!(String::from_utf8_lossy(&text).contains("NBD_AUTO_UPDATE_STATE=UP_TO_DATE"));

    let mut json = Vec::new();
    write_up_to_date_output("v1", "v1", true, &mut json);
    let parsed: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(parsed["state"], "up_to_date");
    assert_eq!(parsed["running"], "v1");

    assert_eq!(
        activation_log_suffix(&ActivationOutcome::Active),
        " activation=ACTIVE"
    );
    assert_eq!(activation_log_suffix(&ActivationOutcome::Off), "");
    assert_eq!(
        activation_log_suffix(&ActivationOutcome::Refused {
            unit: HOST_GATE_UNIT,
            detail: "denied".into(),
        }),
        " activation=REFUSED"
    );
}

#[test]
fn system_lifecycle_host_systemctl_wrapper_and_drain_mapping_fail_closed() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!(
        "ramshared-lifecycle-systemctl-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let marker = dir.join("systemd-present");
    let absent_marker = dir.join("systemd-absent");
    std::fs::create_dir_all(&marker).unwrap();
    let log_file = dir.join("calls.log");
    let fake_bin = dir.join("fake-systemctl.sh");
    std::fs::write(
        &fake_bin,
        format!(
            "#!/bin/sh\necho \"$1:$3\" >> \"{}\"\ncase \"$3\" in\n  fail-msg.service) echo 'gate refused' >&2; exit 1 ;;\n  fail-quiet.service) exit 1 ;;\nesac\nexit 0\n",
            log_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Missing /run/systemd/system refuses fail-closed before spawn.
    let mut no_systemd = SystemLifecycleHost::with_paths(fake_bin.clone(), absent_marker);
    let err = no_systemd.start_unit(CASCADE_UNIT).unwrap_err();
    assert_eq!(err.reason, CustomerReason::ObservationUnavailable);
    assert!(err.detail.contains("systemd unavailable"));

    // Missing binary fails closed with ObservationUnavailable.
    let mut missing_bin = SystemLifecycleHost::with_paths(dir.join("no-such-bin"), marker.clone());
    let spawn_err = missing_bin.enable_unit(CASCADE_UNIT).unwrap_err();
    assert_eq!(spawn_err.reason, CustomerReason::ObservationUnavailable);

    // Real script invocation covers stop/start/disable/enable + both cascade & non-cascade timeouts.
    let mut host = SystemLifecycleHost::with_paths(fake_bin, marker);
    host.stop_unit(CASCADE_UNIT).unwrap();
    host.stop_unit(HEALTH_UNIT).unwrap();
    host.start_unit(CASCADE_UNIT).unwrap();
    host.start_unit(HEALTH_UNIT).unwrap();
    host.disable_unit(SUPERVISOR_UNIT).unwrap();
    host.enable_unit(HOST_GATE_UNIT).unwrap();
    let logged = std::fs::read_to_string(&log_file).unwrap();
    assert!(logged.contains(&format!("stop:{CASCADE_UNIT}")));
    assert!(logged.contains(&format!("start:{HEALTH_UNIT}")));
    assert!(logged.contains(&format!("disable:{SUPERVISOR_UNIT}")));
    assert!(logged.contains(&format!("enable:{HOST_GATE_UNIT}")));

    // Nonzero exit with stderr and with empty stderr both map cleanly.
    let err_msg = host.start_unit("fail-msg.service").unwrap_err();
    assert_eq!(err_msg.reason, CustomerReason::UnsupportedSurface);
    assert!(err_msg.detail.contains("gate refused"));
    let err_quiet = host.start_unit("fail-quiet.service").unwrap_err();
    assert_eq!(err_quiet.reason, CustomerReason::UnsupportedSurface);
    assert!(err_quiet.detail.contains("exited nonzero"));

    // Pure drain-safety verdict & ordered-down error mappings.
    assert_eq!(
        map_drain_plan_verdict(Ok(None)),
        DrainSafetyVerdict {
            safe: true,
            reason: "no_lifecycle".into(),
        }
    );
    assert_eq!(
        map_drain_plan_verdict(Ok(Some((false, "insufficient_headroom".into())))),
        DrainSafetyVerdict {
            safe: false,
            reason: "insufficient_headroom".into(),
        }
    );
    assert_eq!(
        map_drain_plan_verdict(Err("binding corrupt".into())),
        DrainSafetyVerdict {
            safe: false,
            reason: "binding corrupt".into(),
        }
    );
    let down_err = map_ordered_down_error("swapoff refused".into());
    assert_eq!(down_err.reason, CustomerReason::ActiveSession);
    assert_eq!(down_err.state, CustomerState::Active);
    assert!(down_err.detail.contains("swapoff refused"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn prepare_upgrade_stops_and_restores_supervisor_even_when_cascade_is_inactive() {
    let units = FakeUnits {
        states: BTreeMap::new(),
    };
    let boot = FakeBoot {
        enabled: BTreeMap::new(),
    };
    let mut lifecycle = FakeLifecycle {
        live: LiveRuntimeState {
            supervisor_active: true,
            ..LiveRuntimeState::default()
        },
        ..FakeLifecycle::default()
    };
    let quiescence = match prepare_seamless_auto_update(&units, &boot, &mut lifecycle).unwrap() {
        PrepareUpgradeOutcome::Ready(q) => q,
        other => panic!("expected Ready, got {other:?}"),
    };
    assert!(quiescence.was_supervisor_active);
    assert!(!quiescence.was_active);
    assert!(
        lifecycle
            .events
            .contains(&format!("stop:{SUPERVISOR_UNIT}")),
        "supervisor must be stopped during quiescence even if cascade is down"
    );
    lifecycle.events.clear();
    let (_, result) = finish_upgrade_lifecycle(
        &UpgradeQuiescenceState {
            was_health_active: true,
            was_host_gate_active: true,
            ..quiescence
        },
        &mut lifecycle,
        Ok(()),
        |_| true,
        true,
        &mut std::io::sink(),
    )
    .unwrap();
    assert_eq!(result, ActivationOutcome::Off);
    assert_eq!(
        lifecycle.events,
        [
            format!("start:{HEALTH_UNIT}"),
            format!("start:{SUPERVISOR_UNIT}")
        ]
    );
    lifecycle.events.clear();
    assert_eq!(
        finish_seamless_auto_update(&quiescence, &mut lifecycle, Ok(()))
            .unwrap()
            .1,
        ActivationOutcome::Off
    );
    assert_eq!(lifecycle.events, [format!("start:{SUPERVISOR_UNIT}")]);
    lifecycle.events.clear();
    let err = finish_seamless_auto_update::<()>(
        &quiescence,
        &mut lifecycle,
        Err(fs_error(
            CustomerReason::IdentityChanged,
            "simulated apply failure",
            CustomerState::InstalledOff,
        )),
    )
    .unwrap_err();
    assert_eq!(err.reason, CustomerReason::IdentityChanged);
    assert!(
        lifecycle
            .events
            .contains(&format!("start:{SUPERVISOR_UNIT}")),
        "failed apply must restore previously running supervisor"
    );
}

/// Attended install publishes live 4-step `OperationProgressV1` phases and cleans
/// up the progress file on both success and failure.
#[test]
fn attended_apply_publishes_install_progress_phases_and_cleans_up_on_finish_and_error() {
    let dir =
        std::env::temp_dir().join(format!("ramshared-install-progress-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let progress_path = dir.join("operation-progress.json");
    let selector = dir.join("current");

    struct ProgressLifecycle {
        progress_path: std::path::PathBuf,
        observed_phases: std::cell::RefCell<Vec<(String, u16)>>,
    }
    impl LifecycleHost for ProgressLifecycle {
        fn observe_live_state(
            &self,
            _: &dyn UnitHost,
            _: &dyn BootPolicyHost,
        ) -> Result<LiveRuntimeState, CustomerError> {
            Ok(LiveRuntimeState::default())
        }
        fn evaluate_drain_safety(&self) -> Result<DrainSafetyVerdict, CustomerError> {
            Ok(DrainSafetyVerdict {
                safe: true,
                reason: "ok".into(),
            })
        }
        fn stop_unit(&mut self, _: &str) -> Result<(), CustomerError> {
            Ok(())
        }
        fn start_unit(&mut self, _: &str) -> Result<(), CustomerError> {
            if let Ok(raw) = std::fs::read_to_string(&self.progress_path)
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            {
                let phase = val["phase"].as_str().unwrap_or("").to_string();
                let step = val["step_index"].as_u64().unwrap_or(0) as u16;
                self.observed_phases.borrow_mut().push((phase, step));
            }
            Ok(())
        }
        fn disable_unit(&mut self, _: &str) -> Result<(), CustomerError> {
            Ok(())
        }
        fn enable_unit(&mut self, _: &str) -> Result<(), CustomerError> {
            Ok(())
        }
        fn run_ordered_down(&mut self) -> Result<(), CustomerError> {
            Ok(())
        }
        fn start_install_progress(
            &self,
            phase: &str,
            total_steps: u32,
        ) -> Option<OperationProgressGuard> {
            Some(OperationProgressGuard::start_with(
                self.progress_path.clone(),
                Path::new("/proc"),
                crate::operation_progress::OperationKind::SetupInstall,
                phase,
                total_steps,
                15_000,
                crate::operation_progress::unix_epoch_ms,
            ))
        }
    }

    let mut req = base_req(true, false);
    req.approved_version = Some("1.0.8-rc.1".into());
    let mut units = FakeUnits {
        states: BTreeMap::new(),
    };
    let boot = FakeBoot {
        enabled: BTreeMap::new(),
    };
    let mut lifecycle = ProgressLifecycle {
        progress_path: progress_path.clone(),
        observed_phases: std::cell::RefCell::new(Vec::new()),
    };
    let mut out = Vec::new();
    let seen_stage = std::cell::RefCell::new(None::<(String, u16)>);

    run_attended_apply_with(
        &req,
        &selector,
        None,
        &mut units,
        &boot,
        &mut lifecycle,
        &mut out,
        |_, _, _, _| {
            let raw = std::fs::read_to_string(&progress_path).unwrap();
            let val: serde_json::Value = serde_json::from_str(&raw).unwrap();
            *seen_stage.borrow_mut() = Some((
                val["phase"].as_str().unwrap().to_string(),
                val["step_index"].as_u64().unwrap() as u16,
            ));
            Ok(CommittedInstall {
                release: "1.0.8-rc.1".into(),
                selector: selector.clone(),
                posture: crate::cascade::posture::Posture::Writeback,
                enroll_outcome: Some(EnrollmentOutcome::Enrolled {
                    warnings: Vec::new(),
                }),
            })
        },
    )
    .expect("fresh install with progress");

    assert_eq!(*seen_stage.borrow(), Some(("stage_release".to_string(), 3)));
    assert!(
        lifecycle
            .observed_phases
            .borrow()
            .contains(&("activate_cascade".to_string(), 4))
    );
    assert!(
        !progress_path.exists(),
        "OperationProgressGuard must unlink progress file after completion"
    );

    // Refusal / error path also cleans up progress file on drop.
    let err = run_attended_apply_with(
        &req,
        &selector,
        None,
        &mut units,
        &boot,
        &mut lifecycle,
        &mut out,
        |_, _, _, _| {
            assert!(progress_path.exists());
            Err(fs_error(
                CustomerReason::IdentityChanged,
                "simulated failure",
                CustomerState::InstalledOff,
            ))
        },
    );
    assert!(err.is_err());
    assert!(
        !progress_path.exists(),
        "progress file must be cleaned up when apply fails"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn sample_foreign_baseline() -> PinnedBaseline {
    use crate::cascade::cascade_io::predecessor_swap::{PinnedFallbackSwap, PinnedPredecessorSwap};
    let boot = "11111111-2222-4333-8444-555555555555".to_string();
    PinnedBaseline {
        boot_id: boot.clone(),
        managed: Vec::new(),
        legacy_predecessor_swaps: vec![PinnedPredecessorSwap {
            path: "/dev/zram0".into(),
            dev_t: "252:0".into(),
            sysfs_target: "/sys/devices/virtual/block/zram0".into(),
            sysfs_dev_t: "252:0".into(),
            boot_id: boot,
            disk_generation: 31,
            size_kib: 10_485_756,
            priority: 100,
        }],
        preserved_fallbacks: vec![PinnedFallbackSwap {
            path: "/dev/sdc".into(),
            dev_t: Some("8:32".into()),
            fs_dev: None,
            inode: None,
            mount_id: None,
            size_kib: 8_388_608,
            priority: -2,
        }],
    }
}

#[test]
fn attended_predecessor_apply_and_inactive_auto_update_preserve_foreign_zram() {
    let dir = tempfile::tempdir().unwrap();
    let selector = dir.path().join("current");
    let prior = dir.path().join("v1.0.8");
    std::fs::create_dir_all(&prior).unwrap();
    std::os::unix::fs::symlink(&prior, &selector).unwrap();
    let baseline = sample_foreign_baseline();

    // 1. Attended inactive upgrade with --allow-legacy-zram-predecessor passes with zero drain/stop.
    let mut req = base_req(false, true);
    req.allow_legacy_zram_predecessor = true;
    req.approved_version = Some("v1.0.9-rc.1".into());
    let mut units = FakeUnits {
        states: BTreeMap::new(),
    };
    let boot = FakeBoot {
        enabled: BTreeMap::new(),
    };
    let mut lifecycle = FakeLifecycle {
        live: LiveRuntimeState {
            active_managed_swap: true,
            ..Default::default()
        },
        predecessor: Some(Ok(Some(baseline.clone()))),
        drain: Some(DrainSafetyVerdict {
            safe: false,
            reason: "unbound_zram".into(),
        }),
        ..Default::default()
    };
    let mut out = Vec::new();
    let mut seen_baseline = None;
    run_attended_apply_with(
        &req,
        &selector,
        None,
        &mut units,
        &boot,
        &mut lifecycle,
        &mut out,
        |_, _, pred, _| {
            seen_baseline = pred.cloned();
            Ok(CommittedInstall {
                release: "v1.0.9-rc.1".into(),
                selector: selector.clone(),
                posture: crate::cascade::posture::Posture::Swap,
                enroll_outcome: None,
            })
        },
    )
    .expect("inactive predecessor upgrade must succeed without swapoff");
    assert_eq!(seen_baseline.as_ref(), Some(&baseline));
    assert!(
        lifecycle.events.is_empty(),
        "must never touch systemd or swap"
    );
    assert!(String::from_utf8_lossy(&out).contains("NBD_INSTALL_ACTIVATION=OFF"));

    // 2. Adverse: attended predecessor apply refuses when any unit is active or enrolled.
    let mut active_lc = FakeLifecycle {
        live: LiveRuntimeState {
            cascade_active: true,
            active_managed_swap: true,
            ..Default::default()
        },
        predecessor: Some(Ok(Some(baseline.clone()))),
        ..Default::default()
    };
    let err = run_attended_apply_with(
        &req,
        &selector,
        None,
        &mut units,
        &boot,
        &mut active_lc,
        &mut Vec::new(),
        |_, _, _, _| unreachable!(),
    )
    .unwrap_err();
    assert_eq!(err.reason, CustomerReason::ActiveSession);

    // 3. Adverse: attended predecessor apply refuses when foreign baseline is absent/unproved.
    let mut unproved_lc = FakeLifecycle {
        live: LiveRuntimeState {
            active_managed_swap: true,
            ..Default::default()
        },
        predecessor: Some(Ok(None)),
        ..Default::default()
    };
    let err = run_attended_apply_with(
        &req,
        &selector,
        None,
        &mut units,
        &boot,
        &mut unproved_lc,
        &mut Vec::new(),
        |_, _, _, _| unreachable!(),
    )
    .unwrap_err();
    assert_eq!(err.reason, CustomerReason::ObservationUnavailable);

    // 4. Unattended auto-update admits verified foreign predecessor when all units are OFF/disabled.
    let outcome = prepare_auto_update_quiescence(
        LiveRuntimeState {
            active_managed_swap: true,
            ..Default::default()
        },
        &mut lifecycle,
        None,
    )
    .unwrap();
    assert_eq!(
        outcome,
        AutoUpdateQuiescence::Ready {
            quiescence: UpgradeQuiescenceState::default(),
            predecessor: Some(baseline.clone()),
        }
    );
    let mut auto_req = base_req(false, false);
    assert!(configure_auto_update_apply_request(
        &mut auto_req,
        &UpgradeQuiescenceState::default(),
        false,
        true
    ));
    assert!(auto_req.allow_legacy_zram_predecessor && auto_req.no_enroll && auto_req.no_activate);

    // 5. Adverse: auto-update MUST defer when cascade is active or boot-enrolled even if baseline exists.
    let deferred_active = prepare_auto_update_quiescence(
        LiveRuntimeState {
            cascade_active: true,
            active_managed_swap: true,
            ..Default::default()
        },
        &mut lifecycle,
        None,
    )
    .unwrap();
    assert!(matches!(deferred_active, AutoUpdateQuiescence::Deferred(_)));

    // 6. Adverse: auto-update MUST defer when foreign predecessor observation fails (e.g., orphan ZRAM).
    let mut failing_lc = FakeLifecycle {
        live: LiveRuntimeState {
            active_managed_swap: true,
            ..Default::default()
        },
        predecessor: Some(Err(fs_error(
            CustomerReason::ActiveSession,
            "orphan zram",
            CustomerState::Active,
        ))),
        drain: Some(DrainSafetyVerdict {
            safe: false,
            reason: "orphan_zram".into(),
        }),
        ..Default::default()
    };
    let deferred_err = prepare_auto_update_quiescence(
        LiveRuntimeState {
            active_managed_swap: true,
            ..Default::default()
        },
        &mut failing_lc,
        None,
    )
    .unwrap();
    assert_eq!(
        deferred_err,
        AutoUpdateQuiescence::Deferred("orphan_zram".into())
    );

    // 7. Fresh install with --allow-legacy-zram-predecessor and live read-only adapter call.
    let fresh_selector = dir.path().join("fresh-current");
    let mut fresh_lc = FakeLifecycle {
        live: LiveRuntimeState {
            active_managed_swap: true,
            ..Default::default()
        },
        predecessor: Some(Ok(Some(baseline.clone()))),
        ..Default::default()
    };
    run_attended_apply_with(
        &req,
        &fresh_selector,
        None,
        &mut units,
        &boot,
        &mut fresh_lc,
        &mut Vec::new(),
        |_, _, pred, _| {
            assert_eq!(pred, Some(&baseline));
            Ok(CommittedInstall {
                release: "v1.0.9-rc.1".into(),
                selector: fresh_selector.clone(),
                posture: crate::cascade::posture::Posture::Swap,
                enroll_outcome: None,
            })
        },
    )
    .expect("fresh predecessor install must pass");
    let _ = SystemLifecycleHost::production(false).observe_foreign_predecessor_baseline();
}
