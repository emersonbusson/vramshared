// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/supervisor/tests/unit_transitions_and_lease.rs
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

#[test]
fn guest_pressure_only_gates_new_work() {
    for (observation, expected) in [
        (sample(5, 4, 0.0, 3_000), SupervisorState::Guarded),
        (sample(2, 4, 5.0, 0), SupervisorState::Critical),
        (sample(1, 4, 10.0, 0), SupervisorState::Emergency),
    ] {
        let mut supervisor = Supervisor::default();
        let decision = supervisor.observe(observation);
        assert_eq!(decision.state, expected);
        assert_eq!(decision.actions, [SupervisorAction::CloseAdmission]);
    }
}

#[test]
fn delayed_observations_start_new_pressure_and_recovery_streaks() {
    let mut supervisor = Supervisor::default();
    for _ in 0..4 {
        supervisor.observe(sample(6, 4, 10.0, 0));
    }
    assert_eq!(
        supervisor.observe(sample(6, 4, 10.0, 3_000)).state,
        SupervisorState::Guarded
    );
    for expected in 1..60 {
        let recovering = supervisor.observe(sample(6, 4, 0.0, 0));
        assert_eq!(recovering.state, SupervisorState::Guarded);
        assert_eq!(recovering.healthy_samples, expected);
    }
    let delayed = supervisor.observe(sample(6, 4, 0.0, 3_000));
    assert_eq!(delayed.state, SupervisorState::Guarded);
    assert_eq!(delayed.healthy_samples, 0);
    assert_eq!(supervisor.observe(sample(6, 4, 0.0, 0)).healthy_samples, 1);
}

#[test]
// TestName: supervisor_fixture_roots_are_unique_and_avoid_shared_disk_sync
fn supervisor_fixture_roots_are_unique_and_avoid_shared_disk_sync() {
    let first = fixture();
    let second = fixture();
    assert_ne!(first, second);
    if std::path::Path::new("/dev/shm").is_dir() {
        assert_eq!(first.parent(), Some(std::path::Path::new("/dev/shm")));
        assert_eq!(second.parent(), Some(std::path::Path::new("/dev/shm")));
    }
    fs::remove_dir_all(first).unwrap();
    fs::remove_dir_all(second).unwrap();
}

#[test]
// TestName: supervisor_parallel_guarded_transitions_stay_durable_and_isolated
fn supervisor_parallel_guarded_transitions_stay_durable_and_isolated() {
    std::thread::scope(|scope| {
        let workers = (0..8)
            .map(|_| scope.spawn(run_isolated_guarded_transition_fixture))
            .collect::<Vec<_>>();
        for worker in workers {
            worker.join().unwrap();
        }
    });
}

#[test]
fn supervisor_transitions_and_hysteresis_are_exact() {
    let mut supervisor = Supervisor::default();
    for _ in 0..2 {
        assert_eq!(
            supervisor.observe(sample(6, 4, 2.0, 0)).state,
            SupervisorState::Healthy
        );
    }
    assert_eq!(
        supervisor.observe(sample(6, 4, 2.0, 0)).state,
        SupervisorState::Guarded
    );
    for _ in 3..7 {
        supervisor.observe(sample(6, 4, 5.0, 0));
    }
    assert_eq!(
        supervisor.observe(sample(6, 4, 5.0, 0)).state,
        SupervisorState::Critical
    );
    for _ in 8..12 {
        supervisor.observe(sample(6, 4, 10.0, 0));
    }
    assert_eq!(
        supervisor.observe(sample(6, 4, 10.0, 0)).state,
        SupervisorState::Emergency
    );
    for _ in 0..59 {
        assert_eq!(
            supervisor.observe(sample(6, 4, 0.0, 0)).state,
            SupervisorState::Guarded
        );
    }
    assert_eq!(
        supervisor.observe(sample(6, 4, 0.0, 0)).state,
        SupervisorState::Healthy
    );
}

#[test]
fn exact_memory_thresholds_take_priority_over_psi_streaks() {
    let mut supervisor = Supervisor::default();
    assert_eq!(
        supervisor.observe(sample(3, 4, 0.0, 0)).state,
        SupervisorState::Guarded
    );
    assert_eq!(
        supervisor.observe(sample(2, 4, 0.0, 0)).state,
        SupervisorState::Critical
    );
    assert_eq!(
        supervisor.observe(sample(1, 4, 0.0, 0)).state,
        SupervisorState::Emergency
    );
}

#[test]
fn unit_invocation_id_parser_and_query_reject_invalid_systemd_responses() {
    use super::super::actions::{parse_unit_invocation_id, query_unit_invocation_id};

    let unit = "ramshared-batch-valid.scope";
    let valid_inv = "0123456789abcdef0123456789abcdef";
    let ok = format!("Id={unit}\nInvocationID={valid_inv}\n");
    assert_eq!(parse_unit_invocation_id(unit, &ok).unwrap(), valid_inv);

    assert!(parse_unit_invocation_id(unit, "malformed-line").is_err());
    assert!(parse_unit_invocation_id(unit, "Other=1\n").is_err());
    assert!(parse_unit_invocation_id(unit, &format!("Id={unit}\nId={unit}\n")).is_err());
    assert!(
        parse_unit_invocation_id(unit, &format!("Id=other.scope\nInvocationID={valid_inv}\n"))
            .is_err()
    );
    assert!(parse_unit_invocation_id(unit, &format!("Id={unit}\nInvocationID=short\n")).is_err());
    let fixture = TestDir::new();
    let program = fixture.program(
        "exact-scope-fixture",
        &format!(
            "#!/bin/sh\n[ \"$1\" = show ] && [ \"$2\" = --property=Id ] && [ \"$3\" = --property=InvocationID ] || exit 2\n[ \"$4\" = {unit} ] || exit 1\nprintf 'Id=%s\\nInvocationID={valid_inv}\\n' \"$4\"\n"
        ),
    );
    assert_eq!(query_unit_invocation_id(&program, unit).unwrap(), valid_inv);
    assert!(query_unit_invocation_id(&program, "not-managed.service").is_err());
    assert!(
        query_unit_invocation_id(&program, "ramshared-batch-missing.scope")
            .unwrap_err()
            .contains("exited with")
    );
    assert!(
        query_unit_invocation_id(&fixture.path.join("unavailable-program"), unit)
            .unwrap_err()
            .contains("bounded systemd identity query failed")
    );
}
