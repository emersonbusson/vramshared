// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/supervisor/tests/pressure_and_host_gate.rs
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

#[test]
// TestName: supervisor_action_errors_are_bounded_single_line_and_control_free
fn supervisor_action_errors_are_bounded_single_line_and_control_free() {
    let root = fixture();
    let runtime = root.join("runtime");
    write_legacy_freeze(&runtime, "applied");
    let results = execute_actions_with(
        &SupervisorDecision {
            state: SupervisorState::Critical,
            healthy_samples: 0,
            cache_recovery_samples: 0,
            actions: vec![SupervisorAction::ThawDiscardable],
        },
        &ActionPaths::new(&runtime, None),
        &HugeErrorRunner,
        || Ok(()),
    );
    let error = results[0].error.as_deref().unwrap().to_string();
    fs::remove_dir_all(root).unwrap();

    assert!(
        error.len() <= 1_024,
        "action error exceeded its type ceiling"
    );
    assert!(
        error.contains("[truncated]"),
        "truncated action error omitted its explicit marker"
    );
    assert!(
        !error.chars().any(char::is_control),
        "action error retained a control character"
    );
    assert_eq!(error.lines().count(), 1);
}

#[test]
// TestName: supervisor_publishes_every_action_outcome_in_execution_order
fn supervisor_publishes_every_action_outcome_in_execution_order() {
    let root = fixture();
    let runtime = root.join("runtime");
    write_legacy_freeze(&runtime, "pending");
    let runner = FakeUnitRunner {
        calls: RefCell::new(Vec::new()),
        fail: false,
    };
    let decision = SupervisorDecision {
        state: SupervisorState::Critical,
        healthy_samples: 0,
        cache_recovery_samples: 0,
        actions: vec![
            SupervisorAction::CloseAdmission,
            SupervisorAction::ThawDiscardable,
        ],
    };
    let action_results = execute_actions_with(
        &decision,
        &ActionPaths::new(&runtime, None),
        &runner,
        || Err("admission lock is busy".into()),
    );
    let state = root.join("supervisor-state.json");
    let identity = OwnerIdentity::current().unwrap();
    publish_at(&state, &decision, &action_results, None, &identity, 1_000).unwrap();
    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state).unwrap()).unwrap();

    assert_eq!(value["schema_version"], 3);
    assert!(
        value.get("last_action").is_none(),
        "the lossy compatibility field must be removed"
    );
    let results = value["action_results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["action"], "close_admission");
    assert_eq!(results[0]["status"], "failed");
    assert_eq!(results[0]["error"], "admission lock is busy");
    assert_eq!(results[1]["action"], "thaw_discardable");
    assert_eq!(results[1]["status"], "succeeded");
    assert!(results[1]["error"].is_null());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn supervisor_identity_requires_current_daemon_cache_status() {
    let root = fixture();
    let runtime = root.join("runtime");
    fs::create_dir_all(&runtime).unwrap();
    fs::write(
        runtime.join("cache-status.json"),
        r#"{"schema_version":1,"daemon_instance_id":"daemon-42","written_at_unix_ms":1000}"#,
    )
    .unwrap();
    assert_eq!(
        current_daemon_instance_at(&runtime, 1_001).unwrap(),
        "daemon-42"
    );
    assert!(current_daemon_instance_at(&runtime, 16_001).is_err());
    fs::write(runtime.join("cache-status.json"), "not-json").unwrap();
    assert!(current_daemon_instance_at(&runtime, 1_001).is_err());
    assert!(!valid_daemon_instance_id("foreign/daemon"));
    fs::remove_dir_all(root).unwrap();
}

/// A body a peer can rewrite is not the daemon's body, and neither is one
/// reached through a link a peer can repoint. Both are refused before any
/// `daemon_instance_id` is read out of them — the bare `read_to_string`
/// this replaces accepted both, and the id it found went straight into a
/// supervisor snapshot.
///
/// The modes are set after the write because the create-time mode is
/// filtered through the umask and would silently land back on 0644. These
/// are the two trust halves a single-uid host can stage through the
/// filesystem; the owner-matches-parent half is pinned on the pure decision
/// in [`crate::published_budget`].
#[test]
fn supervisor_snapshot_refuses_an_untrusted_cache_status() {
    use std::os::unix::fs::PermissionsExt;

    let root = fixture();
    let runtime = root.join("runtime");
    fs::create_dir_all(&runtime).unwrap();
    let path = runtime.join("cache-status.json");
    let body = r#"{"schema_version":1,"daemon_instance_id":"daemon-42","written_at_unix_ms":1000}"#;

    fs::write(&path, body).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(
        current_daemon_instance_at(&runtime, 1_001).is_err(),
        "a world-writable cache status must be refused before its id is used"
    );

    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let target = runtime.join("well-formed.json");
    fs::write(&target, body).unwrap();
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(
        current_daemon_instance_at(&runtime, 1_001).is_err(),
        "a cache status reached through a symlink must be refused"
    );

    // And the same directory with an honest document still answers — the
    // refusal above is about trust, not about the path being broken.
    fs::remove_file(&path).unwrap();
    fs::write(&path, body).unwrap();
    assert_eq!(
        current_daemon_instance_at(&runtime, 1_001).unwrap(),
        "daemon-42"
    );

    fs::remove_dir_all(root).unwrap();
}
