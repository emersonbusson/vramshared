// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/dashboard/lifecycle/tests.rs
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use serde_json::json;

use super::*;
use crate::monitor::dashboard::{Screen, draw};
use crate::monitor::model::{
    CgroupMemoryObservation, ControlPlaneObservation, HyperVBalloonObservation, MemoryObservation,
    MemoryScope, ProcessMemoryTotals, TierDeviceNames,
};
use crate::monitor::render::DashHistory;
use crate::operation_progress::{OperationKind, OperationProgressV1};

#[test]
fn refused_health_never_recommends_starting_a_stopped_tier() {
    let mut off = clean_off_observation();
    for verdict in ["refused_mce", "refused_sigbus", "refused_unclean"] {
        off.status.insert("hardware_health".into(), json!(verdict));
        for lang in [Language::En, Language::PtBr] {
            let (screen, color) = render_frame(&off, &meta(true), lang);
            assert_eq!(color, Color::Red);
            assert!(screen.contains(verdict), "{screen}");
            assert!(!screen.contains("systemctl start"), "{screen}");
            assert!(!screen.contains("ramshared menu"), "{screen}");
            assert!(!screen.contains("ready to start"), "{screen}");
            assert_eq!(screen.contains("SIGBUS"), verdict != "refused_unclean");
        }
    }
    off.status.insert("hardware_health".into(), json!("clean"));
    for scope in [MemoryScope::Wsl, MemoryScope::Wsl2] {
        off.memory_scope = scope;
        for lang in [Language::En, Language::PtBr] {
            let (screen, color) = render_frame(&off, &meta(true), lang);
            assert_eq!(color, Color::Yellow);
            assert!(screen.contains("WSL") && screen.contains("NBD"), "{screen}");
            assert!(!screen.contains("systemctl start"), "{screen}");
            assert!(!screen.contains("ready to start"), "{screen}");
            assert!(!screen.contains("pronto para iniciar"), "{screen}");
        }
    }
    off.memory_scope = MemoryScope::LinuxHost;
    let (screen, _) = render_frame(&off, &meta(true), Language::En);
    assert!(screen.contains("systemctl start"), "{screen}");
}

fn clean_off_observation() -> Observation {
    let mut status = BTreeMap::new();
    status.insert("overall_state".into(), json!("BLOCKED"));
    status.insert("protection_state".into(), json!("OFF"));
    status.insert("origin_state".into(), json!("OFF"));
    status.insert("cache_state".into(), json!("OFF"));
    status.insert("daemon".into(), json!({ "alive": false }));
    status.insert("ghost".into(), json!(false));
    status.insert("health_errors".into(), json!([]));
    Observation {
        status,
        epoch_ms: 1_700_000_010_000,
        sample_age_ms: 0,
        memory_scope: MemoryScope::Wsl2,
        mem: MemoryObservation {
            total_kib: Some(12 * 1024 * 1024),
            available_kib: Some(4 * 1024 * 1024),
            swap_total_kib: Some(8 * 1024 * 1024),
            swap_free_kib: Some(7_800_000),
            ..MemoryObservation::default()
        },
        cgroup_memory: CgroupMemoryObservation::default(),
        hyperv_balloon: HyperVBalloonObservation::default(),
        process_totals: ProcessMemoryTotals::default(),
        control_plane: ControlPlaneObservation {
            memory_psi_available: true,
            memory_psi_full_avg10: 0.0,
            uptime_seconds: Some(3600),
            ..ControlPlaneObservation::default()
        },
        gpu: None,
        tier_devices: TierDeviceNames::default(),
        zram_cpu: None,
        operation_progress: None,
        top_processes: Vec::new(),
        errors: Vec::new(),
    }
}

fn meta(release_installed: bool) -> DashboardMetadata {
    DashboardMetadata {
        version_line: "RamShared CLI v1.0.8 · test".into(),
        running_line: "test".into(),
        install_lines: Vec::new(),
        restart_executable: None,
        runtime_notice: None,
        update_notice: None,
        release_installed: Some(release_installed),
        detected_gpu: None,
        host_wddm_gpu: None,
    }
}

fn render_frame(
    obs: &Observation,
    metadata: &DashboardMetadata,
    lang: Language,
) -> (String, Color) {
    let mut terminal = Terminal::new(TestBackend::new(132, 36)).expect("terminal");
    let history = DashHistory::default();
    terminal
        .draw(|f| draw(f, obs, &history, metadata, lang, Screen::Main))
        .expect("draw");
    let buf = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            text.push_str(buf[(x, y)].symbol());
        }
        text.push('\n');
    }
    (text, buf[(0, 0)].fg)
}

#[test]
fn pending_identity_never_suggests_installation() {
    let off = clean_off_observation();
    let mut pending = meta(false);
    pending.release_installed = None;
    assert_eq!(
        classify_lifecycle(&off, &pending),
        LifecyclePresentation::Live
    );
    let (text, _) = render_frame(&off, &pending, Language::En);
    assert!(!text.contains("NOT INSTALLED") && !text.contains("install --plan"));
    assert_eq!(
        classify_lifecycle(&off, &meta(false)),
        LifecyclePresentation::NotInstalled
    );
}

#[test]
fn not_installed_standby_and_installing_render_calm_guided_views_en_and_ptbr() {
    let mut off = clean_off_observation();

    // 1. NotInstalled (Screenshot 184 root-cause fix): cyan header, live RAM/swap,
    // zero red BLOCKED, zero "not measured" wall spam, actionable next steps.
    assert_eq!(
        classify_lifecycle(&off, &meta(false)),
        LifecyclePresentation::NotInstalled
    );
    let (en_pre, color_pre) = render_frame(&off, &meta(false), Language::En);
    assert_eq!(color_pre, Color::Cyan);
    assert!(
        en_pre.contains("NOT INSTALLED — setup required"),
        "{en_pre}"
    );
    assert!(!en_pre.contains("BLOCKED"), "{en_pre}");
    assert!(!en_pre.contains("not measured"), "{en_pre}");
    assert!(!en_pre.contains("watch SSD"), "{en_pre}");
    assert!(en_pre.contains("ramshared menu"), "{en_pre}");
    assert!(en_pre.contains("sudo ramshared install --plan"), "{en_pre}");

    let (pt_pre, _) = render_frame(&off, &meta(false), Language::PtBr);
    assert!(
        pt_pre.contains(crate::monitor::pt_br::EXPECTED_PREINSTALL),
        "{pt_pre}"
    );
    assert!(
        !pt_pre.contains(crate::monitor::pt_br::EXPECTED_MISSING),
        "{pt_pre}"
    );

    // 2. Standby (installed, cleanly stopped): yellow header, calm guidance.
    off.memory_scope = MemoryScope::LinuxHost;
    assert_eq!(
        classify_lifecycle(&off, &meta(true)),
        LifecyclePresentation::Standby
    );
    let (en_standby, color_standby) = render_frame(&off, &meta(true), Language::En);
    assert_eq!(color_standby, Color::Yellow);
    assert!(
        en_standby.contains("STANDBY — cascade stopped"),
        "{en_standby}"
    );
    assert!(!en_standby.contains("BLOCKED"), "{en_standby}");
    assert!(!en_standby.contains("not measured"), "{en_standby}");
    assert!(
        en_standby.contains("sudo systemctl start ramshared-cascade"),
        "{en_standby}"
    );

    // 3. Installing from OFF: cyan IN PROGRESS header + live progress banner,
    // zero red BLOCKED, zero "not measured" wall.
    let mut installing = off.clone();
    installing.operation_progress = Some(OperationProgressV1 {
        schema_version: 1,
        operation_id: "inst-1".into(),
        kind: OperationKind::SetupInstall,
        phase: "stage_release".into(),
        step_index: 3,
        total_steps: 4,
        target: Some("v1.0.8".into()),
        completed_bytes: 0,
        total_bytes: 0,
        throughput_mib_per_s: None,
        started_at_unix_ms: 1_700_000_005_000,
        updated_at_unix_ms: 1_700_000_010_000,
        ttl_ms: 15_000,
        owner_pid: 42,
        owner_start_ticks: 10,
        upgrade: None,
        package_files: None,
    });
    assert_eq!(
        classify_lifecycle(&installing, &meta(false)),
        LifecyclePresentation::ActiveOperation {
            cascade_live: false
        }
    );
    let (en_inst, color_inst) = render_frame(&installing, &meta(false), Language::En);
    assert_eq!(color_inst, Color::Cyan);
    assert!(en_inst.contains("IN PROGRESS"), "{en_inst}");
    assert!(en_inst.contains("v1.0.8"), "{en_inst}");
    assert!(en_inst.contains("3/4"), "{en_inst}");
    assert!(!en_inst.contains("BLOCKED"), "{en_inst}");
    assert!(!en_inst.contains("not measured"), "{en_inst}");
}

#[test]
fn faults_ghost_swap_live_daemon_and_stale_samples_refuse_non_live_views() {
    // Refusal 1: ghost swap MUST fail closed to Live red BLOCKED.
    let mut ghost = clean_off_observation();
    ghost.status.insert("ghost".into(), json!(true));
    assert_eq!(
        classify_lifecycle(&ghost, &meta(false)),
        LifecyclePresentation::Live
    );
    let (rendered, color) = render_frame(&ghost, &meta(false), Language::En);
    assert_eq!(color, Color::Red);
    assert!(rendered.contains("BLOCKED"), "{rendered}");

    // Refusal 2: alive daemon with BLOCKED overall MUST stay Live.
    let mut live_daemon = clean_off_observation();
    live_daemon
        .status
        .insert("daemon".into(), json!({ "alive": true }));
    assert_eq!(
        classify_lifecycle(&live_daemon, &meta(true)),
        LifecyclePresentation::Live
    );

    // Refusal 3: active managed swap tier (zram/vram) MUST stay Live.
    let mut managed_swap = clean_off_observation();
    managed_swap.status.insert(
        "tiers".into(),
        json!({ "zram": { "used_kib": 0u64, "size_kib": 4_194_304u64 } }),
    );
    assert_eq!(
        classify_lifecycle(&managed_swap, &meta(false)),
        LifecyclePresentation::Live
    );

    // Refusal 4: unknown/missing tier state fails closed to Live.
    let mut unknown = clean_off_observation();
    unknown.status.remove("origin_state");
    assert_eq!(
        classify_lifecycle(&unknown, &meta(false)),
        LifecyclePresentation::Live
    );

    // Refusal 5: stale refresh marker fails closed to Live.
    let mut stale = clean_off_observation();
    stale.errors.push("sample_refresh_failed".into());
    assert_eq!(
        classify_lifecycle(&stale, &meta(false)),
        LifecyclePresentation::Live
    );

    // Refusal 6: health_errors fails closed to Live.
    let mut health_err = clean_off_observation();
    health_err
        .status
        .insert("health_errors".into(), json!(["origin_io_error"]));
    assert_eq!(
        classify_lifecycle(&health_err, &meta(true)),
        LifecyclePresentation::Live
    );

    // Refusal 7: active operation on a LIVE cascade keeps live panels & fail-closed header.
    let mut live_op = clean_off_observation();
    live_op
        .status
        .insert("protection_state".into(), json!("ACTIVE"));
    live_op.status.insert("origin_state".into(), json!("READY"));
    live_op.status.insert("cache_state".into(), json!("ACTIVE"));
    live_op.operation_progress = Some(OperationProgressV1 {
        schema_version: 1,
        operation_id: "stress-1".into(),
        kind: OperationKind::StressTest,
        phase: "stress_ramp".into(),
        step_index: 1,
        total_steps: 2,
        target: None,
        completed_bytes: 0,
        total_bytes: 0,
        throughput_mib_per_s: None,
        started_at_unix_ms: 1_700_000_005_000,
        updated_at_unix_ms: 1_700_000_010_000,
        ttl_ms: 15_000,
        owner_pid: 42,
        owner_start_ticks: 10,
        upgrade: None,
        package_files: None,
    });
    let pres = classify_lifecycle(&live_op, &meta(true));
    assert_eq!(
        pres,
        LifecyclePresentation::ActiveOperation { cascade_live: true }
    );
    assert!(!pres.calm_panels());
    assert!(header_verdict(&live_op, pres, Language::En).is_none());

    // Intentional teardown on a live cascade shows calm yellow STOPPING (unless ghost).
    live_op.operation_progress.as_mut().unwrap().kind = OperationKind::Teardown;
    assert_eq!(
        header_verdict(&live_op, pres, Language::En).map(|(w, _, c)| (w, c)),
        Some(("STOPPING", Color::Yellow))
    );
    live_op.operation_progress.as_mut().unwrap().kind = OperationKind::ReleaseInstall;
    for (language, expected) in [(Language::En, "UPGRADING"), (Language::PtBr, "ATUALIZANDO")] {
        assert_eq!(
            header_verdict(&live_op, pres, language).map(|(word, _, _)| word),
            Some(expected)
        );
    }
    live_op.status.insert("ghost".into(), json!(true));
    assert!(header_verdict(&live_op, pres, Language::En).is_none());
    live_op.operation_progress.as_mut().unwrap().kind = OperationKind::Teardown;
    assert!(header_verdict(&live_op, pres, Language::En).is_none());
}
