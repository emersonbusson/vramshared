// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/supervisor/tests/recovery_suite.rs
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

#[test]
fn runtime_pressure_keeps_admitted_scope_and_cache_requests_untouched() {
    let fixture = TestDir::new();
    let runtime = fixture.path.join("runtime");
    let ledger_root = fixture.path.join("admission");
    let state_path = fixture.path.join("state.json");
    fs::create_dir_all(&runtime).unwrap();
    fs::create_dir_all(&ledger_root).unwrap();
    fs::write(
        runtime.join("cache-status.json"),
        r#"{"schema_version":1,"daemon_instance_id":"daemon-42","written_at_unix_ms":1000,"cache_state":"ACTIVE"}"#,
    )
    .unwrap();
    let ledger = ledger_root.join("reservations.json");
    let reservation = ledger_fixture(&[("build", 4 * GIB, "ramshared-build-fixture.scope")]);
    fs::write(&ledger, &reservation).unwrap();
    let identity = OwnerIdentity::current().unwrap();
    let runner = FakeUnitRunner {
        calls: RefCell::new(Vec::new()),
        fail: false,
    };
    let mut supervisor = Supervisor::default();

    for (offset, (pressure, expected)) in [
        (sample(5, 4, 0.0, 3_000), "GUARDED"),
        (sample(2, 4, 5.0, 0), "CRITICAL"),
        (sample(1, 4, 15.0, 0), "EMERGENCY"),
        (sample(1, 4, 15.0, 0), "EMERGENCY"),
    ]
    .into_iter()
    .enumerate()
    {
        run_cycle_with(
            &runtime,
            &ledger_root,
            &state_path,
            &mut supervisor,
            &identity,
            &runner,
            || Ok((pressure, 1_000 + offset as u64 * 1_000)),
        )
        .unwrap();
        let state: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
        assert_eq!(state["control_state"], expected);
        assert_eq!(state["daemon_instance_id"], "daemon-42");
        assert_eq!(
            state["action_results"],
            serde_json::json!([{"action":"close_admission", "status":"succeeded", "error":null}])
        );
        assert_eq!(fs::read_to_string(&ledger).unwrap(), reservation);
        assert_eq!(fs::read_dir(&runtime).unwrap().count(), 1);
    }
    assert!(runner.calls.borrow().is_empty());
    let admission: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(ledger_root.join("admission-state.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(admission["admission_open"], false);
}

#[test]
fn legacy_freeze_thaws_only_the_recorded_invocation() {
    let fixture = TestDir::new();
    let runtime = fixture.path.join("runtime");
    let ledger_root = fixture.path.join("admission");
    let state_path = fixture.path.join("state.json");
    let identity = OwnerIdentity::current().unwrap();
    let runner = FakeUnitRunner {
        calls: RefCell::new(Vec::new()),
        fail: false,
    };
    let stale_runner = StaleIdentityRunner {
        calls: RefCell::new(Vec::new()),
        identity_queries: RefCell::new(0),
    };
    let older_term = runtime.join("emergency-target.json");
    let mut supervisor = Supervisor::default();
    let mut tick = |runner: &dyn UnitActionRunner, pressure, now| {
        run_cycle_with(
            &runtime,
            &ledger_root,
            &state_path,
            &mut supervisor,
            &identity,
            runner,
            || Ok((pressure, now)),
        )
        .unwrap();
        let state: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
        state["action_results"].clone()
    };

    let pending = write_legacy_freeze(&runtime, "pending");
    let healthy = sample(6, 4, 0.0, 0);
    let results = tick(&runner, healthy, 1_000);
    assert_eq!(results[0]["action"], "thaw_discardable");
    assert_eq!(results[0]["status"], "succeeded");
    assert!(!pending.exists());
    assert_eq!(tick(&runner, healthy, 2_000), serde_json::json!([]));

    let applied = write_legacy_freeze(&runtime, "applied");
    fs::write(&older_term, br#"{"phase":"termed"}"#).unwrap();
    let emergency = sample(1, 4, 12.0, 0);
    let refused = tick(&stale_runner, emergency, 9_000);
    assert_eq!(refused[0]["action"], "close_admission");
    assert_eq!(refused[1]["action"], "thaw_discardable");
    assert_eq!(refused[1]["status"], "failed");
    assert!(refused[1]["error"].as_str().unwrap().contains("changed"));
    assert!(applied.is_file());
    assert_eq!(*stale_runner.identity_queries.borrow(), 1);
    assert!(stale_runner.calls.borrow().is_empty());

    let thawed = tick(&runner, emergency, 10_000);
    assert_eq!(thawed[1]["status"], "succeeded");
    assert!(!applied.exists());
    assert_eq!(fs::read(&older_term).unwrap(), br#"{"phase":"termed"}"#);
    assert_eq!(
        *runner.calls.borrow(),
        [["thaw", "ramshared-batch-fixture.scope"]; 2]
    );
}

#[test]
fn runtime_cycle_and_apply_error_paths_preserve_state_and_report_failures() {
    assert_eq!(parse_psi_full_avg10("full avg10=1.5 avg10=2.0"), None);

    let root = fixture();
    let runtime = root.join("runtime");
    let ledger_root = root.join("admission");
    let state_path = root.join("state.json");
    let identity = OwnerIdentity::current().unwrap();
    let runner = FakeUnitRunner {
        calls: RefCell::new(Vec::new()),
        fail: false,
    };
    let mut supervisor = Supervisor::default();

    // Healthy tick publishes state and admission gate cleanly in a temp tree.
    run_cycle_with(
        &runtime,
        &ledger_root,
        &state_path,
        &mut supervisor,
        &identity,
        &runner,
        || {
            Ok((
                PressureSample {
                    memory_available_bytes: 2 * GIB,
                    control_reserve_bytes: 512 * 1024 * 1024,
                    psi_full_avg10: 0.0,
                    sample_delay_ms: 0,
                },
                10_000,
            ))
        },
    )
    .unwrap();
    assert!(state_path.exists());

    // Passing a directory as `state_path` reports an error on both
    // Healthy and Guarded decisions and propagates out of `run_cycle_with`.
    let bad_state_dir = root.join("state-as-dir");
    fs::create_dir_all(&bad_state_dir).unwrap();
    let healthy = SupervisorDecision {
        state: SupervisorState::Healthy,
        actions: Vec::new(),
        healthy_samples: 1,
        cache_recovery_samples: 0,
    };
    let paths = ActionPaths::new(&runtime, None);
    let healthy_pub_err = apply_decision_with(
        &bad_state_dir,
        &ledger_root,
        &healthy,
        &paths,
        &runner,
        &identity,
        11_000,
    )
    .unwrap_err();
    assert!(!healthy_pub_err.to_string().is_empty());

    // Deterministic ledger failure under a Healthy decision aborts the cycle.
    let bad_ledger = root.join("ledger-as-file");
    fs::write(&bad_ledger, "not a directory").unwrap();
    let healthy_ledger_err = apply_decision_with(
        &state_path,
        &bad_ledger,
        &healthy,
        &paths,
        &runner,
        &identity,
        12_000,
    )
    .unwrap_err();
    assert!(!healthy_ledger_err.to_string().is_empty());

    // Guarded decision propagates state publish error through `run_cycle_with`.
    let guarded_err = run_cycle_with(
        &runtime,
        &ledger_root,
        &bad_state_dir,
        &mut supervisor,
        &identity,
        &runner,
        || {
            Ok((
                PressureSample {
                    memory_available_bytes: 256 * 1024 * 1024,
                    control_reserve_bytes: 512 * 1024 * 1024,
                    psi_full_avg10: 0.0,
                    sample_delay_ms: 0,
                },
                13_000,
            ))
        },
    )
    .unwrap_err();
    assert!(
        guarded_err.contains("definitive state publication failed"),
        "{guarded_err}"
    );

    assert!(query_unit_invocation_id(Path::new("systemctl"), "not-a-valid-unit").is_err());

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn worker_recovery_streak_precedes_global_workload_readmission() {
    let fixture = TestDir::new();
    let runtime = fixture.path.join("runtime");
    let ledger_root = fixture.path.join("admission");
    let state_path = fixture.path.join("state.json");
    fs::create_dir_all(&runtime).unwrap();
    fs::create_dir_all(&ledger_root).unwrap();
    let identity = OwnerIdentity::current().unwrap();
    let runner = FakeUnitRunner {
        calls: RefCell::new(Vec::new()),
        fail: false,
    };
    let mut supervisor = Supervisor::default();

    for (index, (witness, streak)) in [
        (sample(6, 4, 0.0, 3_000), 0),
        (sample(6, 4, 0.0, 0), 1),
        (sample(6, 4, 0.0, 0), 2),
        (sample(6, 4, 0.0, 0), 3),
        (sample(3, 4, 0.0, 0), 0),
    ]
    .into_iter()
    .enumerate()
    {
        run_cycle_with(
            &runtime,
            &ledger_root,
            &state_path,
            &mut supervisor,
            &identity,
            &runner,
            || Ok((witness, 1_000 + index as u64 * 1_000)),
        )
        .unwrap();
        let state: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
        assert_eq!(state["control_state"], "GUARDED");
        assert_eq!(state["healthy_samples"], streak);
        assert_eq!(
            state["action_results"],
            serde_json::json!([{"action":"close_admission", "status":"succeeded", "error":null}])
        );
        let admission: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(ledger_root.join("admission-state.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(admission["admission_open"], false);
    }
    assert!(runner.calls.borrow().is_empty());
}

#[test]
fn cache_recovery_observes_headroom_before_workload_reopening() {
    let reserve = 4 * GIB;
    let mut supervisor = Supervisor::default();
    let mut sample = PressureSample {
        memory_available_bytes: reserve - 1,
        control_reserve_bytes: reserve,
        psi_full_avg10: 0.2,
        sample_delay_ms: 0,
    };
    let guarded = supervisor.observe(sample);
    assert_eq!(guarded.state, SupervisorState::Guarded);
    assert_eq!(guarded.cache_recovery_samples, 0);

    sample.memory_available_bytes = reserve + memory_policy::CACHE_RECOVERY_MARGIN_BYTES - 1;
    assert_eq!(supervisor.observe(sample).cache_recovery_samples, 0);
    sample.memory_available_bytes += 1;
    for expected in 1..=3 {
        let decision = supervisor.observe(sample);
        assert_eq!(decision.cache_recovery_samples, expected);
        assert_eq!(decision.state, SupervisorState::Guarded);
        assert_eq!(decision.actions, vec![SupervisorAction::CloseAdmission]);
        assert_eq!(decision.healthy_samples, 0);
    }

    sample.psi_full_avg10 = 1.0;
    assert_eq!(supervisor.observe(sample).cache_recovery_samples, 0);
    sample.psi_full_avg10 = 0.2;
    assert_eq!(supervisor.observe(sample).cache_recovery_samples, 1);
    sample.sample_delay_ms = 3000;
    let delayed = supervisor.observe(sample);
    assert_eq!(delayed.state, SupervisorState::Guarded);
    assert_eq!(delayed.cache_recovery_samples, 0);
}

#[test]
fn supervisor_restart_preserves_admission_closure_and_resets_cache_evidence() {
    let fixture = TestDir::new();
    let runtime = fixture.path.join("runtime");
    fs::create_dir_all(runtime.join("admission")).unwrap();
    let runner = FakeUnitRunner {
        calls: RefCell::new(Vec::new()),
        fail: false,
    };
    let state = || -> serde_json::Value {
        serde_json::from_slice(&fs::read(runtime.join("supervisor-state.json")).unwrap()).unwrap()
    };
    let once = [String::from("--once")];
    let skip_observer = || -> Result<(), String> { panic!("single cycle must not start observer") };
    run_at(
        &once,
        &runtime,
        &runner,
        |_| Ok(sample(3, 4, 0.0, 0)),
        skip_observer,
    )
    .unwrap();
    assert_eq!(state()["control_state"], "GUARDED");
    let mut partial = sample(4, 4, 0.0, 0);
    partial.memory_available_bytes += memory_policy::CACHE_RECOVERY_MARGIN_BYTES;
    let mut cycles = 0;
    let result = run_at(
        &[],
        &runtime,
        &runner,
        |_| {
            cycles += 1;
            if cycles == 1 {
                Ok(partial)
            } else {
                Err("sample source stopped".into())
            }
        },
        || Err::<(), _>("observer unavailable".into()),
    );
    assert_eq!(result.unwrap_err(), "sample source stopped");
    let saved = state();
    assert_eq!(saved["control_state"], "GUARDED");
    assert_eq!(saved["cache_recovery_samples"], 1);
    assert_eq!(saved["healthy_samples"], 0);
    assert_eq!(saved["action_results"][0]["status"], "succeeded");
    run_at(&once, &runtime, &runner, |_| Ok(partial), skip_observer).unwrap();
    assert_eq!(state()["cache_recovery_samples"], 1);
    assert_eq!(state()["control_state"], "GUARDED");
    assert!(runner.calls.borrow().is_empty());
}
