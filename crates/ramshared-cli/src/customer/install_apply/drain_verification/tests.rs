// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/customer/install_apply/drain_verification/tests.rs
#![allow(clippy::unwrap_used)]

use std::os::unix::fs::symlink;

use super::*;

struct Fixture(PathBuf);

impl Fixture {
    fn create(scenario: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ramshared-drain-verification-{scenario}-{}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn absent_install() -> PriorInstallState {
    PriorInstallState {
        prior_root: None,
        prior_identity: None,
        action: crate::customer::transition::PackageAction::Install,
        old_release: "absent".into(),
        old_hash: "0".repeat(64),
        prev_evidence_bundle: None,
    }
}

#[test]
fn apply_requires_proved_absence_of_the_managed_lifecycle() {
    let fixture = Fixture::create("lifecycle");
    let selector = fixture.0.join("current");
    let prior = absent_install();

    let error = verify_observed_quiescence(
        &selector,
        &prior,
        || Err(recovery_refusal("units not quiesced")),
        || panic!("lifecycle observer must follow the unit gate"),
    )
    .unwrap_err();
    assert!(error.detail.contains("units not quiesced"));

    for safe_to_drain in [true, false] {
        let error = verify_observed_quiescence(
            &selector,
            &prior,
            || Ok(()),
            || Ok(Some((safe_to_drain, "fixture lifecycle".into()))),
        )
        .unwrap_err();
        assert_eq!(error.reason, CustomerReason::ActiveSession);
        assert_eq!(error.state, CustomerState::Active);
        assert!(error.detail.contains("MANAGED_LIFECYCLE_STILL_PRESENT"));
    }

    let error = verify_observed_quiescence(
        &selector,
        &prior,
        || Ok(()),
        || Err(CascadeError::Io("cannot read lifecycle witness".into())),
    )
    .unwrap_err();
    assert_eq!(error.reason, CustomerReason::ObservationUnavailable);
    assert_eq!(error.state, CustomerState::UnknownBlocked);
    assert!(error.detail.contains("cannot read lifecycle witness"));

    verify_observed_quiescence(&selector, &prior, || Ok(()), || Ok(None)).unwrap();
}

#[test]
fn apply_rechecks_selector_identity_and_seal_before_observing_lifecycle() {
    let fixture = Fixture::create("selector");
    let root = fixture.0.join("release");
    let selector = fixture.0.join("current");
    std::fs::create_dir(&root).unwrap();
    symlink(&root, &selector).unwrap();

    let mut prior = absent_install();
    for expected_identity in [
        None,
        resolve_prior_identity(&selector)
            .unwrap()
            .map(|location| location.identity),
    ] {
        prior.prior_identity = expected_identity;
        let error = verify_observed_quiescence(
            &selector,
            &prior,
            || Ok(()),
            || panic!("the changed selector must be rejected first"),
        )
        .unwrap_err();
        assert_eq!(error.reason, CustomerReason::IdentityChanged);
        assert!(error.detail.contains("PRIOR_SELECTOR_CHANGED_DURING_DRAIN"));
    }

    std::fs::remove_dir(&root).unwrap();
    let error = resolve_prior_identity(&selector).err().unwrap();
    assert!(error.detail.contains("SELECTOR_TARGET_INVALID"));
    std::fs::write(&root, b"not a containing directory").unwrap();
    let error = resolve_prior_identity(&selector).err().unwrap();
    assert!(error.detail.contains("PRIOR_RELEASE_INVALID"));
    let error = resolve_prior_identity(&root.join("current")).err().unwrap();
    assert!(error.detail.contains("SELECTOR_UNAVAILABLE"));
}

#[test]
#[ignore = "requires root and a current lifecycle witness; read-only native observation"]
fn native_quiescence_gate_respects_the_managed_lifecycle() {
    let fixture = Fixture::create("native");
    let mut env = InstallEnvironment::production();
    env.product_root = fixture.0.clone();
    let prior = absent_install();

    let before = crate::cascade::evaluate_live_down_plan();
    let result = verify_quiesced_install(&env, &prior, None, || Ok(()));
    let after = crate::cascade::evaluate_live_down_plan();
    match (before, after) {
        (Ok(None), Ok(None)) => result.unwrap(),
        (Ok(Some(_)), Ok(Some(_))) => {
            assert_eq!(result.unwrap_err().reason, CustomerReason::ActiveSession);
        }
        (Err(_), Err(_)) => {
            assert_eq!(
                result.unwrap_err().reason,
                CustomerReason::ObservationUnavailable
            );
        }
        _ => panic!("managed lifecycle changed during the read-only observation"),
    }
}

use crate::customer::install_units::UnitRuntimeStatus;
use crate::customer::transition::PackageAction;

struct UnitObservation(&'static str);

impl UnitHost for UnitObservation {
    fn query_unit(&self, _: &str) -> Result<UnitRuntimeStatus, CustomerError> {
        Ok(UnitRuntimeStatus {
            active_state: self.0.to_owned(),
            file_state: "disabled".to_owned(),
        })
    }

    fn daemon_reload(&mut self) -> Result<(), CustomerError> {
        panic!("quiescence verification cannot reload systemd")
    }

    fn sync_selected_release(&mut self) -> Result<(), CustomerError> {
        panic!("quiescence verification cannot sync the selected release")
    }
}

#[test]
fn publication_requires_inactive_units_exact_selector_and_absent_managed_lifecycle() {
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let path =
        std::env::temp_dir().join(format!("ramshared-final-quiescence-{}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    let _fixture = Fixture(path.clone());
    let mut env = InstallEnvironment::production();
    env.product_root = path;
    let prior = PriorInstallState {
        prior_root: None,
        prior_identity: None,
        action: PackageAction::Install,
        old_release: "v1.0.2".into(),
        old_hash: "a".repeat(64),
        prev_evidence_bundle: None,
    };
    let inactive = UnitObservation("inactive");
    verify_observed_quiescence(
        &env.selector_path(),
        &prior,
        || crate::customer::install_units::check_units_inactive_and_disabled(&inactive, false),
        || Ok(None),
    )
    .unwrap();
    let residual = verify_observed_quiescence(
        &env.selector_path(),
        &prior,
        || crate::customer::install_units::check_units_inactive_and_disabled(&inactive, false),
        || Ok(Some((true, "headroom does not prove absence".into()))),
    )
    .unwrap_err();
    assert_eq!(residual.reason, CustomerReason::ActiveSession);
    let unavailable = verify_observed_quiescence(
        &env.selector_path(),
        &prior,
        || crate::customer::install_units::check_units_inactive_and_disabled(&inactive, false),
        || Err(CascadeError::Precondition("unknown lifecycle".into())),
    )
    .unwrap_err();
    assert_eq!(unavailable.reason, CustomerReason::ObservationUnavailable);
    let active = UnitObservation("active");
    assert_eq!(
        verify_observed_quiescence(
            &env.selector_path(),
            &prior,
            || crate::customer::install_units::check_units_inactive_and_disabled(&active, false),
            || panic!("units remain active")
        )
        .unwrap_err()
        .reason,
        CustomerReason::ActiveSession,
    );
    std::fs::create_dir(env.selector_path()).unwrap();
    assert_eq!(
        verify_observed_quiescence(
            &env.selector_path(),
            &prior,
            || crate::customer::install_units::check_units_inactive_and_disabled(&inactive, false),
            || panic!("wrong selector")
        )
        .unwrap_err()
        .reason,
        CustomerReason::IdentityChanged,
    );

    // Matching selector inode with mismatched installed bundle digest fails closed (`lines 112-113`).
    let sel_meta = std::fs::symlink_metadata(env.selector_path()).unwrap();
    let matching_inode_prior = PriorInstallState {
        prior_root: Some(env.selector_path()),
        prior_identity: Some((sel_meta.dev(), sel_meta.ino())),
        action: PackageAction::Upgrade,
        old_release: "v1.0.2".into(),
        old_hash: "a".repeat(64),
        prev_evidence_bundle: None,
    };
    assert_eq!(
        verify_observed_quiescence(
            &env.selector_path(),
            &matching_inode_prior,
            || crate::customer::install_units::check_units_inactive_and_disabled(&inactive, false),
            || { panic!("digest mismatch must fail before observe_drain") }
        )
        .unwrap_err()
        .reason,
        CustomerReason::IdentityChanged,
    );

    // Non-directory parent component returns RecoveryRequired (`resolve_prior_identity` ENOTDIR).
    let file_parent = env.product_root.join("not-a-dir");
    std::fs::write(&file_parent, b"x").unwrap();
    let Err(enotdir_err) = resolve_prior_identity(&file_parent.join("current")) else {
        panic!("non-directory parent must fail");
    };
    assert_eq!(enotdir_err.reason, CustomerReason::RecoveryRequired);
}

#[test]
fn install_only_keeps_predecessor_and_rejects_unknown_or_active_drain() {
    use crate::cascade::cascade_io::predecessor_swap::{
        ObservedSwapIdentity, PinnedBaseline, PinnedFallbackSwap, PinnedPredecessorSwap,
    };
    use crate::customer::install_args::parse_install_args;
    use crate::customer::package_source::stream::{MemoryObservation, MemoryRequirement};
    use crate::customer::transition::TransitionPaths;
    use crate::runtime::host_memory::{
        HostObservationError, observe_host_for_platform, parse_windows_host_memory_json,
        run_probe_at, validate_executable_path_against,
    };
    use ramshared_block::platform::PlatformKind;
    use ramshared_tier::memory_headroom::{CgroupIdentity, CgroupSample, HostScope, MemorySample};
    use std::time::{Duration, Instant};

    let sha = "a".repeat(64);
    // 1. Fresh inactive apply with --allow-legacy-zram-predecessor --no-enroll --no-activate parses.
    let valid_args: Vec<String> = [
        "--approve-nbd-product-install",
        "v1.0.10",
        "--approve-manifest-sha256",
        &sha,
        "--lower-sink",
        "/tmp/sink",
        "--posture",
        "writeback",
        "--no-enroll",
        "--no-activate",
        "--allow-legacy-zram-predecessor",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let req = parse_install_args(&valid_args).unwrap();
    assert!(req.allow_legacy_zram_predecessor && req.no_enroll && req.no_activate);
    assert!(super::super::validate_apply_inputs(&req).is_ok());
    let mut ordinary = req.clone();
    ordinary.allow_legacy_zram_predecessor = false;
    assert!(super::super::validate_apply_inputs(&ordinary).is_ok());

    // Missing --no-enroll, missing --no-activate, --enroll-default, or --auto-update are refused!
    for bad_args in [
        vec![
            "--approve-nbd-product-install",
            "v1.0.10",
            "--approve-manifest-sha256",
            &sha,
            "--lower-sink",
            "/tmp/sink",
            "--posture",
            "writeback",
            "--no-activate",
            "--allow-legacy-zram-predecessor",
        ],
        vec![
            "--approve-nbd-product-install",
            "v1.0.10",
            "--approve-manifest-sha256",
            &sha,
            "--lower-sink",
            "/tmp/sink",
            "--posture",
            "writeback",
            "--no-enroll",
            "--allow-legacy-zram-predecessor",
        ],
        vec![
            "--approve-nbd-product-install",
            "v1.0.10",
            "--approve-manifest-sha256",
            &sha,
            "--lower-sink",
            "/tmp/sink",
            "--posture",
            "writeback",
            "--enroll-default",
            "--no-activate",
            "--allow-legacy-zram-predecessor",
        ],
        vec!["--auto-update", "--allow-legacy-zram-predecessor"],
        vec!["--plan", "--allow-legacy-zram-predecessor"],
    ] {
        let owned: Vec<String> = bad_args.into_iter().map(String::from).collect();
        assert!(parse_install_args(&owned).is_err(), "must refuse {owned:?}");
    }

    // 2. Real Windows host memory probe output -> MemoryRequirement::admits_at refuses exhausted
    // host commit despite ample free physical RAM.
    let now_ms = 1_700_000_000_000u64;
    let exhausted_commit_json = br#"{"total_bytes":17179869184,"available_bytes":8589934592,"commit_total_bytes":17179869184,"commit_limit_bytes":17179869184}"#;
    let host = parse_windows_host_memory_json(exhausted_commit_json, now_ms, now_ms).unwrap();
    let obs = MemoryObservation {
        platform: Some(PlatformKind::Wsl2),
        guest: MemorySample {
            total_bytes: 12 * 1024 * 1024 * 1024,
            available_bytes: 4 * 1024 * 1024 * 1024,
            sampled_at_unix_ms: now_ms,
        },
        host: HostScope::Wsl(host),
        cgroups: Some(vec![CgroupSample {
            identity: CgroupIdentity {
                device: 1,
                inode: 1,
            },
            limit_bytes: None,
            current_bytes: Some(0),
            sampled_at_unix_ms: now_ms,
        }]),
    };
    let req_mem = MemoryRequirement {
        work_bytes: 1024 * 1024,
        guest_reserve_bytes: 16 * 1024 * 1024,
        host_reserve_bytes: 16 * 1024 * 1024,
        max_age_ms: 5_000,
    };
    assert!(
        !req_mem.admits_at(&obs, now_ms),
        "exhausted host commit must fail admission"
    );

    // 3. Quiescence verification preserves foreign ZRAM predecessor + fallback and refuses
    // active managed drain (`exit 4`) or observer failure (`exit 6`).
    let tmp = std::env::temp_dir().join(format!("ramshared-t6a-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    // Host memory executable custody & non-WSL2 platform refusal (`host_memory.rs` adverse paths).
    let missing_exe = tmp.join("missing.exe");
    assert_eq!(
        validate_executable_path_against(&missing_exe, &missing_exe),
        Err(HostObservationError::UnverifiableExecutable)
    );
    assert_eq!(
        validate_executable_path_against(&tmp, &tmp),
        Err(HostObservationError::UnverifiableExecutable)
    );
    let real_exe = tmp.join("real.exe");
    let link_exe = tmp.join("link.exe");
    std::fs::write(&real_exe, b"bin").unwrap();
    std::os::unix::fs::symlink(&real_exe, &link_exe).unwrap();
    assert_eq!(
        validate_executable_path_against(&link_exe, &link_exe),
        Err(HostObservationError::UnverifiableExecutable)
    );
    assert_eq!(
        observe_host_for_platform(
            Some(PlatformKind::NativeLinux),
            Instant::now() + Duration::from_secs(1),
            |_| unreachable!(),
        ),
        Err(HostObservationError::UnsupportedPlatform)
    );
    assert_eq!(
        run_probe_at(&real_exe, &real_exe, &[], Duration::from_secs(1)),
        Err(HostObservationError::ProbeFailed)
    );

    let env = InstallEnvironment {
        product_root: tmp.join("opt"),
        systemd_dir: tmp.join("systemd"),
        approval_dir: tmp.join("approvals"),
        default_bundle_root: tmp.join("bundles"),
        default_policy: tmp.join("policy.conf"),
        auto_update_log: tmp.join("auto-update.log"),
        transition: TransitionPaths::under(&tmp),
        owner_uid: 0,
        require_root: false,
        utc_override: None,
    };
    let prior = PriorInstallState {
        prior_root: None,
        prior_identity: None,
        action: PackageAction::Install,
        old_release: String::new(),
        old_hash: String::new(),
        prev_evidence_bundle: None,
    };
    let boot = "11111111-2222-4333-8444-555555555555";
    let baseline = PinnedBaseline {
        boot_id: boot.into(),
        managed: Vec::new(),
        legacy_predecessor_swaps: vec![PinnedPredecessorSwap {
            path: "/dev/zram0".into(),
            dev_t: "252:0".into(),
            sysfs_target: "/sys/devices/virtual/block/zram0".into(),
            sysfs_dev_t: "252:0".into(),
            boot_id: boot.into(),
            disk_generation: 9,
            size_kib: 5_242_880,
            priority: 100,
        }],
        preserved_fallbacks: vec![PinnedFallbackSwap {
            path: "/dev/sdc".into(),
            dev_t: Some("8:32".into()),
            fs_dev: None,
            inode: None,
            mount_id: None,
            size_kib: 12_582_912,
            priority: -2,
        }],
    };
    let live = vec![
        ObservedSwapIdentity {
            path: "/dev/zram0".into(),
            is_zram: true,
            is_deleted: false,
            dev_t: Some("252:0".into()),
            sysfs_target: Some("/sys/devices/virtual/block/zram0".into()),
            sysfs_dev_t: Some("252:0".into()),
            boot_id: boot.into(),
            disk_generation: Some(9),
            backing_dev: None,
            fs_dev: None,
            inode: None,
            mount_id: None,
            size_kib: 5_242_880,
            used_kib: 1_500_000,
            priority: 100,
        },
        ObservedSwapIdentity {
            path: "/dev/sdc".into(),
            is_zram: false,
            is_deleted: false,
            dev_t: Some("8:32".into()),
            sysfs_target: None,
            sysfs_dev_t: None,
            boot_id: boot.into(),
            disk_generation: None,
            backing_dev: None,
            fs_dev: None,
            inode: None,
            mount_id: None,
            size_kib: 12_582_912,
            used_kib: 2_000_000,
            priority: -2,
        },
    ];
    let inactive = UnitObservation("inactive");

    // Predecessor flag disabled -> delegates directly to standard quiescence check.
    assert!(
        verify_quiesced_install_with_predecessor(
            &env,
            &prior,
            &inactive,
            false,
            None,
            None,
            || Ok(None),
        )
        .is_ok()
    );

    // Verified foreign baseline + zero managed lifecycle -> passes!
    assert!(
        verify_quiesced_install_with_predecessor(
            &env,
            &prior,
            &inactive,
            true,
            Some(&live),
            Some(&baseline),
            || Ok(None),
        )
        .is_ok()
    );
    // Active managed session -> refused with ActiveSession (exit 4)!
    let active_err = verify_quiesced_install_with_predecessor(
        &env,
        &prior,
        &inactive,
        true,
        Some(&live),
        Some(&baseline),
        || Ok(Some((true, "active".into()))),
    )
    .unwrap_err();
    assert_eq!(active_err.reason, CustomerReason::ActiveSession);
    assert_eq!(active_err.reason.exit_code(), 4);

    // Drain observer failure -> refused with ObservationUnavailable (exit 6)!
    let unknown_err = verify_quiesced_install_with_predecessor(
        &env,
        &prior,
        &inactive,
        true,
        Some(&live),
        Some(&baseline),
        || Err(CascadeError::Io("unreadable".into())),
    )
    .unwrap_err();
    assert_eq!(unknown_err.reason, CustomerReason::ObservationUnavailable);
    assert_eq!(unknown_err.reason.exit_code(), 6);

    // Missing foreign baseline proof -> ObservationUnavailable (exit 6).
    let unproved_err =
        verify_quiesced_install_with_predecessor(&env, &prior, &inactive, true, None, None, || {
            Ok(None)
        })
        .unwrap_err();
    assert_eq!(unproved_err.reason.exit_code(), 6);

    // Pinned predecessor revalidation passes on a quiescent selector and maps every refusal
    // class to its exact exit code (4 for active/runtime/drift, 6 for unverifiable).
    let expected_roles = crate::cascade::cascade_io::predecessor_swap::Roles {
        managed: Vec::new(),
        legacy_predecessors: vec![live[0].clone()],
        preserved_fallbacks: vec![live[1].clone()],
    };
    let selector = env.selector_path();
    assert!(
        verify_pinned_predecessor_quiescence(
            &selector,
            &prior,
            || Ok(()),
            || Ok(expected_roles.clone()),
        )
        .is_ok()
    );
    use crate::cascade::cascade_io::predecessor_swap::observe::PredecessorObservationError;
    assert_eq!(
        verify_pinned_predecessor_quiescence(
            &selector,
            &prior,
            || Ok(()),
            || Err(PredecessorObservationError::RuntimeEvidencePresent(
                "pid".into()
            )),
        )
        .unwrap_err()
        .reason
        .exit_code(),
        4
    );
    assert_eq!(
        verify_pinned_predecessor_quiescence(
            &selector,
            &prior,
            || Ok(()),
            || Err(PredecessorObservationError::ManagedOrGhostSwapPresent(
                "zram200".into()
            )),
        )
        .unwrap_err()
        .reason
        .exit_code(),
        4
    );
    assert_eq!(
        verify_pinned_predecessor_quiescence(
            &selector,
            &prior,
            || Ok(()),
            || Err(PredecessorObservationError::BaselineDrift("diskseq".into())),
        )
        .unwrap_err()
        .reason
        .exit_code(),
        4
    );
    assert_eq!(
        verify_pinned_predecessor_quiescence(
            &selector,
            &prior,
            || Ok(()),
            || Err(PredecessorObservationError::UnverifiableIdentity(
                "sysfs".into()
            )),
        )
        .unwrap_err()
        .reason
        .exit_code(),
        6
    );
    let mut managed_roles = expected_roles.clone();
    managed_roles.managed.push(live[0].clone());
    assert_eq!(
        verify_pinned_predecessor_quiescence(&selector, &prior, || Ok(()), || Ok(managed_roles),)
            .unwrap_err()
            .reason,
        CustomerReason::ActiveSession
    );
    // Unsealed / drifted prior selector refuses before revalidation with IdentityChanged (exit 4).
    let prior_dir = tmp.join("prior-release");
    std::fs::create_dir_all(&prior_dir).unwrap();
    std::fs::create_dir_all(&env.product_root).unwrap();
    std::os::unix::fs::symlink(&prior_dir, &selector).unwrap();
    let prior_meta = std::fs::symlink_metadata(&prior_dir).unwrap();
    let unsealed_upgrade = PriorInstallState {
        prior_root: Some(prior_dir),
        prior_identity: Some((prior_meta.dev(), prior_meta.ino())),
        action: PackageAction::Upgrade,
        old_release: "v1.0.8".into(),
        old_hash: "b".repeat(64),
        prev_evidence_bundle: None,
    };
    assert_eq!(
        verify_pinned_predecessor_quiescence(
            &selector,
            &unsealed_upgrade,
            || Ok(()),
            || panic!("drifted selector must refuse before revalidation"),
        )
        .unwrap_err()
        .reason,
        CustomerReason::IdentityChanged
    );
    let _ = std::fs::remove_file(&selector);

    // Invalid foreign baseline partition -> refused with IdentityChanged (exit 4).
    let bad_part_err = verify_quiesced_install_with_predecessor(
        &env,
        &prior,
        &inactive,
        true,
        Some(&[]),
        Some(&baseline),
        || Ok(None),
    )
    .unwrap_err();
    assert_eq!(bad_part_err.reason, CustomerReason::IdentityChanged);

    // Managed swap present in live partition -> refused with ActiveSession (exit 4).
    let mut managed_base = baseline.clone();
    managed_base.managed.push(
        crate::cascade::cascade_io::device_identity::BoundDeviceIdentity {
            kind: crate::cascade::cascade_io::device_identity::ManagedDeviceKind::Zram,
            path: "/dev/zram1".into(),
            dev_t: "252:1".into(),
            sysfs_path: "/sys/devices/virtual/block/zram1".into(),
            sysfs_dev_t: "252:1".into(),
            kernel_owner_instance_id: None,
        },
    );
    let mut live_with_managed = live.clone();
    live_with_managed.push(ObservedSwapIdentity {
        path: "/dev/zram1".into(),
        is_zram: true,
        is_deleted: false,
        dev_t: Some("252:1".into()),
        sysfs_target: Some("/sys/devices/virtual/block/zram1".into()),
        sysfs_dev_t: Some("252:1".into()),
        boot_id: boot.into(),
        disk_generation: Some(1),
        backing_dev: Some("/dev/nbd0".into()),
        fs_dev: None,
        inode: None,
        mount_id: None,
        size_kib: 1_048_576,
        used_kib: 0,
        priority: 200,
    });
    let active_managed_err = verify_quiesced_install_with_predecessor(
        &env,
        &prior,
        &inactive,
        true,
        Some(&live_with_managed),
        Some(&managed_base),
        || Ok(None),
    )
    .unwrap_err();
    assert_eq!(active_managed_err.reason, CustomerReason::ActiveSession);

    // Preserve all refusal exit mappings (2, 3, 4, 5, 6).
    assert_eq!(CustomerReason::CapacityRefused.exit_code(), 2);
    assert_eq!(CustomerReason::AuthorizationRequired.exit_code(), 3);
    assert_eq!(CustomerReason::IdentityChanged.exit_code(), 4);
    assert_eq!(CustomerReason::RecoveryRequired.exit_code(), 5);
    assert_eq!(CustomerReason::ObservationUnavailable.exit_code(), 6);

    // Exercise read_prior_sink absent/malformed/missing-field/unavailable-sink branches and
    // verify_quiesced_install dispatch (both Some(pinned) and None short-circuit).
    let sink_root = tmp.join("prior-sink-cases");
    assert!(read_prior_sink(&sink_root).unwrap().is_none());
    std::fs::create_dir_all(&sink_root).unwrap();
    assert!(read_prior_sink(&sink_root).unwrap().is_none());
    std::fs::write(sink_root.join("INSTALL_PROVENANCE.json"), b"not-json").unwrap();
    assert!(read_prior_sink(&sink_root).unwrap().is_none());
    std::fs::write(sink_root.join("INSTALL_PROVENANCE.json"), b"{}").unwrap();
    assert!(read_prior_sink(&sink_root).unwrap().is_none());
    std::fs::write(
        sink_root.join("INSTALL_PROVENANCE.json"),
        b"{\"lower_sink\":{\"canonical_path\":\"/nonexistent/ramshared/sink\"}}",
    )
    .unwrap();
    assert_eq!(
        read_prior_sink(&sink_root).err().unwrap().reason,
        CustomerReason::IdentityChanged
    );
    assert!(verify_quiesced_install(&env, &prior, Some(&baseline), || Ok(())).is_err());
    assert!(
        verify_quiesced_install(&env, &prior, None, || Err(recovery_refusal("unit gate"))).is_err()
    );

    let _ = std::fs::remove_dir_all(&tmp);
}
