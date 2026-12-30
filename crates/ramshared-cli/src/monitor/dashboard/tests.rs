// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/dashboard/tests.rs
//! Shared fixtures and test-suite composition for `monitor::dashboard`.
//!
//! Focused behavior suites live in `tests/*.rs` so every test module stays
//! well below the 1,000-line review budget while preserving all test paths.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use super::*;
use crate::monitor::model::{
    CgroupMemoryObservation, ControlPlaneObservation, HyperVBalloonObservation, MemoryObservation,
    MemoryScope, ProcessMemoryTotals, TierDeviceNames,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Map, json};

fn active_cache_observation() -> Observation {
    let status: Map<String, serde_json::Value> = serde_json::from_value(json!({
        "cache_state": "ACTIVE",
        "capacity": {
            "cache_target_kib": 33792u64,
            "logical_capacity_kib": 4194304u64,
            "vram_cached_kib": 0u64,
            "gpu_headroom_kib": 2786304u64
        },
        "cache_hits": 0u64,
        "cache_fallback_reads": 48u64,
        "origin_cache_io": {"cache_read_bytes": 0u64},
        "gpu_cache": {
            "schema_version": 1u8,
            "sampled_at_unix_ms": 1u64,
            "codec": {"capability": "raw_only", "state": "raw_only", "refusal_reason": "no-provider-codec"},
            "logical_cached_bytes": 466944u64,
            "physical_cache_slab_bytes": 0u64,
            "codec_workspace_bytes": 0u64,
            "compressed_payload_bytes": 0u64,
            "raw_payload_bytes": 0u64,
            "metadata_bytes": 0u64,
            "raw_bypass_bytes": 466944u64,
            "codec_integrity_errors": 0u64,
            "codec_decode_errors": 0u64,
            "codec_timeouts": 0u64
        },
        "tiers": {
            "zram": {"used_kib": 921600u64, "size_kib": 2097152u64},
            "disk": {"used_kib": 6600000u64, "size_kib": 8388608u64}
        },
        "protection_state": "READY",
        "origin_state": "READY",
        "overall_state": "GUARDED"
    }))
    .expect("status fixture");
    Observation {
        status: status.into_iter().collect(),
        epoch_ms: 1,
        sample_age_ms: 0,
        memory_scope: MemoryScope::Wsl2,
        mem: MemoryObservation {
            total_kib: Some(16 * 1024 * 1024),
            available_kib: Some(5 * 1024 * 1024),
            swap_total_kib: Some(14 * 1024 * 1024),
            swap_free_kib: Some(6 * 1024 * 1024),
            ..MemoryObservation::default()
        },
        cgroup_memory: CgroupMemoryObservation::default(),
        hyperv_balloon: HyperVBalloonObservation::default(),
        process_totals: ProcessMemoryTotals::default(),
        control_plane: ControlPlaneObservation {
            memory_psi_available: true,
            memory_psi_full_avg10: 0.07,
            memory_psi_some_avg10: 0.07,
            memory_psi_full_avg60: 0.04,
            memory_psi_full_avg300: 0.0,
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

fn metadata() -> DashboardMetadata {
    DashboardMetadata {
        version_line: "RamShared test".to_string(),
        running_line: String::new(),
        install_lines: Vec::new(),
        restart_executable: None,
        runtime_notice: None,
        update_notice: None,
        release_installed: Some(true),
        detected_gpu: None,
        host_wddm_gpu: None,
    }
}

fn wddm_observation() -> Observation {
    let mut observation = active_cache_observation();
    observation.epoch_ms = 50_000;
    observation.gpu = Some(crate::monitor::model::GpuObservation {
        adapter: ramshared_vram::GpuAdapterIdentity {
            backend: "cuda".into(),
            key: format!("{:032x}", 10),
            luid: Some("00000000:00000010".into()),
            node_mask: Some(1),
        },
        source: ramshared_vram::GpuBudgetSource::DriverReported,
        sampled_at_unix_ms: 49_500,
        total_bytes: Some(1024),
        budget_bytes: 1024,
        used_bytes: 0,
        free_bytes: 1024,
        vram_reserve_enforced_mib: 0,
        vram_reserve_source: "sealed-manifest".into(),
        vram_reserve_sealed_min_mib: 0,
        vram_reserve_sealed_percent: 0,
        vram_reserve_runtime_buffer_mib: 0,
    });
    observation
        .status
        .insert("cache_state".into(), json!("OFF"));
    observation.status.insert(
        "host_gpu_activity".into(),
        json!({
            "valid_before_unix_ms": 51_000,
            "report": {
                "schema_version": 1, "source": "wddm_pdh", "sampled_at_unix_ms": 49_500,
                "interval_ms": 1_000, "adapters": [ {
                    "luid": "00000000:00000010", "physical_index": 0,
                    "engines": [
                        {"index": 0, "kind": "3D", "busy_pct": 12},
                        {"index": 2, "kind": "VideoEncode", "busy_pct": 40}
                    ]
                } ]
            }
        }),
    );
    observation
}

include!("tests/header_and_memory.rs");
include!("tests/gpu_and_wddm.rs");
include!("tests/zram_and_cache.rs");

#[test]
fn wddm_charts_render_fresh_counters_only_when_space_permits() {
    use host_wddm_gpu::{HOST_WDDM_MAX_AGE, parse_host_wddm_gpu_lines};
    let raw = br"\gpu adapter memory(luid_a_phys_0)\dedicated usage|1
\gpu engine(pid_1_luid_a_phys_0_eng_0_engtype_3d)\utilization percentage|4
\gpu engine(pid_1_luid_a_phys_0_eng_1_engtype_high priority compute)\utilization percentage|0
\gpu engine(pid_1_luid_a_phys_0_eng_2_engtype_compute 0)\utilization percentage|50
\gpu engine(pid_2_luid_a_phys_0_eng_2_engtype_compute 0#1)\utilization percentage|8
\gpu engine(pid_1_luid_b_phys_0_eng_2_engtype_compute 0)\utilization percentage|90
\gpu engine(pid_1_luid_a_phys_0_eng_7_engtype_copy)\utilization percentage|0";
    let now = std::time::Instant::now();
    let mut meta = metadata();
    let render = |meta: &DashboardMetadata, height| {
        let mut terminal = Terminal::new(TestBackend::new(130, height)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &active_cache_observation(),
                    &DashHistory::default(),
                    meta,
                    Language::PtBr,
                    Screen::Main,
                )
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
    };
    meta.host_wddm_gpu = parse_host_wddm_gpu_lines(raw, "luid_a_phys_0", now);
    let screen = render(&meta, 38);
    for line in [
        "3D   4%",
        "Copy   0%",
        "High Priority Compute   0%",
        "Compute 0  58% ▇",
    ] {
        assert!(screen.contains(line), "{screen}");
    }
    assert!(!screen.contains("Compute 1"));
    assert!(!render(&meta, 24).contains("58% ▇"));
    meta.host_wddm_gpu.as_mut().unwrap().observed_at -= HOST_WDDM_MAX_AGE;
    assert!(!render(&meta, 38).contains("58% ▇"));
}

#[test]
fn live_panel_matches_host_identity_and_uses_one_engine_snapshot() {
    use host_wddm_gpu::{HOST_WDDM_MAX_AGE, parse_host_wddm_gpu_lines};
    let mut obs = wddm_observation();
    let mut meta = metadata();
    let token = "luid_0x00000000_0x00000010_phys_0";
    let raw = br"VMMEM|1048576
\gpu adapter memory(luid_0x00000000_0x00000010_phys_0)\dedicated usage|256
\gpu engine(pid_123_luid_0x00000000_0x00000010_phys_0_eng_0_engtype_3d)\utilization percentage|9";
    let now = std::time::Instant::now();
    let sample = host_wddm_gpu::parse_host_wddm_gpu_lines(raw, token, now).unwrap();
    assert_eq!(sample.vmmem_bytes, Some(MIB));
    assert!(!sample.is_fresh_at(now - std::time::Duration::from_secs(1)));
    assert!(parse_host_wddm_gpu_lines(raw, "luid_0x00000000_0x00000010_phys", now).is_none());
    assert!(
        parse_host_wddm_gpu_lines(&[raw.as_slice(), b"\nVMMEM|1"].concat(), token, now).is_none()
    );
    meta.host_wddm_gpu = Some(sample);
    let pressure = |meta: &DashboardMetadata| {
        let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &active_cache_observation(),
                    &DashHistory::default(),
                    meta,
                    Language::En,
                    Screen::Pressure,
                )
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };
    assert!(pressure(&meta).contains("vmmemWSL 1.0 MiB"));
    let screen = draw_screen(&obs, &meta, Language::En);
    for part in ["WDDM Free 768 B", "WDDM 3D", "3D   9% ▃", "pid 123"] {
        assert!(screen.contains(part), "{part}: {screen}");
    }
    assert!(!screen.contains("VideoEncode"));
    obs.gpu.as_mut().unwrap().adapter.node_mask = Some(2);
    let other = draw_screen(&obs, &meta, Language::En);
    assert!(!other.contains("pid 123") && !other.contains("WDDM Free"));
    obs.gpu.as_mut().unwrap().adapter.node_mask = Some(1);
    meta.host_wddm_gpu.as_mut().unwrap().observed_at -= HOST_WDDM_MAX_AGE;
    assert!(!pressure(&meta).contains("vmmemWSL 1.0 MiB"));
    let expired = draw_screen(&obs, &meta, Language::En);
    assert!(!expired.contains("pid 123") && expired.contains("VideoEncode"));
    assert_ne!(gpu_status::engine_glyph(0), gpu_status::engine_glyph(1));
    assert_ne!(gpu_status::engine_glyph(3), gpu_status::engine_glyph(9));
}

#[test]
fn pressure_separates_guest_totals_from_cgroup_limits_and_cumulative_kills() {
    let mut obs = active_cache_observation();
    let render = |obs: &Observation, language| {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    obs,
                    &DashHistory::default(),
                    &metadata(),
                    language,
                    Screen::Pressure,
                )
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };
    assert!(draw_screen(&obs, &metadata(), Language::En).contains("WSL2 guest total"));
    let absent = render(&obs, Language::En);
    assert!(absent.contains("A container can reach its own limit"));
    assert!(absent.contains("RamShared Docker group: not measured"));
    assert!(absent.contains("Anonymous refaults not measured"));
    obs.control_plane.pgmajfault_per_sec = Some(120);
    obs.control_plane.workingset_refault_anon_per_sec = Some(0);
    obs.control_plane.docker_slice_populated = Some(false);
    obs.status.insert("control_state".into(), json!("CRITICAL"));
    obs.status.insert("overall_state".into(), json!("DEGRADED"));
    let empty = render(&obs, Language::En);
    assert!(empty.contains("RamShared Docker group: no tasks"));
    assert!(empty.contains("supervisor: CRITICAL"));
    assert!(empty.contains("Major faults 120/s · Anonymous refaults 0/s"));
    obs.control_plane.docker_slice_populated = Some(true);
    obs.control_plane.docker_memory_current_bytes = Some(1024 * 1024);
    assert!(render(&obs, Language::En).contains("group: has tasks · 1.0 MiB"));
    assert!(render(&obs, Language::PtBr).contains("Docker do RamShared: com tarefas"));
    assert!(absent.contains(&format!(
        "OOM kills (cgroup total): {}",
        text(Language::En).not_measured
    )));
    for count in [None, Some(0), Some(1)] {
        obs.cgroup_memory.events = Some(crate::monitor::model::MemoryEvents {
            oom: Some(5),
            oom_kill: count,
            ..Default::default()
        });
        let pt = render(&obs, Language::PtBr);
        let value = count.map_or_else(
            || text(Language::PtBr).not_measured.to_owned(),
            |n| n.to_string(),
        );
        let labels = text(Language::PtBr);
        assert!(pt.contains(labels.memory_limits));
        assert!(
            pt.contains(&format!("{}: {value}", labels.cgroup_kills)),
            "{pt}"
        );
        assert!(!pt.contains("OOM kills"));
    }
    obs.memory_scope = MemoryScope::LinuxHost;
    let linux = render(&obs, Language::En);
    assert!(linux.contains("OOM kills (cgroup total): 1"));
    assert!(!linux.contains("WSL"));
}

#[test]
fn cache_details_separate_absent_stale_and_measured_zero() {
    let mut obs = active_cache_observation();
    let worker = obs.status.get_mut("gpu_cache").unwrap();
    worker["codec_integrity_errors"] = json!(7);
    worker["codec_timeouts"] = json!(2);
    worker["gpu_codec_activity"] = json!({"compression_age_ms":8900,"decompression_age_ms":null});
    let render = |obs: &Observation, language| {
        let mut terminal = Terminal::new(TestBackend::new(148, 36)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    obs,
                    &DashHistory::default(),
                    &metadata(),
                    language,
                    Screen::Details,
                )
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };
    obs.control_plane.swap_read_mbs = Some(1.25);
    let br = render(&obs, Language::PtBr);
    assert!(
        br.contains("1,25") && br.contains("tamanho da origem: 4,0 GiB"),
        "{br}"
    );
    let render = |obs: &Observation| render(obs, Language::En);
    let live = render(&obs);
    assert!(live.contains("estimated logical cache") && live.contains("origin size: 4.0 GiB"));
    for part in ["7 / 0 / 2", "Swap I/O", "MiB/s", "Drain plan"] {
        assert!(live.contains(part), "{live}");
    }
    let pt = draw_screen(&obs, &metadata(), Language::PtBr);
    assert!(pt.contains("RamShared · pronto"), "{pt}");
    obs.status.insert("vram_cached_kib".into(), json!(999));
    obs.epoch_ms += ramshared_vram::TELEMETRY_MAX_AGE_MS + 1;
    let stale = render(&obs);
    assert!(!stale.contains("7 / 0 / 2") && stale.contains("workspace: not measured"));
    assert_eq!(cache_snapshot(&obs).held_bytes, None);
    obs.epoch_ms = 1;
    obs.status.insert("cache_state".into(), json!("OFF"));
    assert_eq!(cache_snapshot(&obs).held_bytes, None);
    obs.status.insert("cache_state".into(), json!("ACTIVE"));
    obs.status.insert("cache_hits".into(), json!(u64::MAX));
    obs.status
        .insert("cache_fallback_reads".into(), json!(u64::MAX));
    assert_eq!(cache_snapshot(&obs).hit_rate(), Some(50));
}

#[test]
fn hardware_refusal_remains_visible_above_a_calm_dashboard() {
    let mut obs = active_cache_observation();
    obs.status
        .insert("hardware_health".into(), json!("refused_mce"));
    for lang in [Language::En, Language::PtBr] {
        assert!(draw_screen(&obs, &metadata(), lang).contains("refused_mce"));
    }
    assert!(!draw_screen(&obs, &metadata(), Language::En).contains("MCE 0"));
    obs.status
        .insert("live_fault_window_ms".into(), json!(12000));
    obs.status.insert("live_mce_kill_count".into(), json!(2));
    obs.status.insert("live_swap_error_count".into(), json!(1));
    for lang in [Language::En, Language::PtBr] {
        let screen = draw_screen(&obs, &metadata(), lang);
        assert!(screen.contains("refused_mce"));
        assert!(screen.contains("12s · MCE 2 · swap I/O 1"), "{screen}");
    }
    obs.status.insert("hardware_health".into(), json!("clean"));
    assert!(!draw_screen(&obs, &metadata(), Language::En).contains("refused_mce"));
}

#[test]
fn historical_refusal_does_not_color_the_title_or_current_pressure_red() {
    let mut obs = active_cache_observation();
    obs.status
        .insert("hardware_health".into(), json!("refused_mce"));
    obs.control_plane.memory_psi_available = true;
    obs.control_plane.memory_psi_full_avg10 = 0.0;
    let mut terminal = Terminal::new(TestBackend::new(200, 5)).unwrap();
    terminal
        .draw(|frame| {
            super::header::draw_header(frame, frame.area(), &obs, &metadata(), Language::En);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let color = |word: &str, row: u16| {
        let text: String = (0..200).map(|x| buffer[(x, row)].symbol()).collect();
        let offset = text.find(word).expect("missing header text");
        buffer[(text[..offset].chars().count() as u16, row)].fg
    };
    assert_ne!(buffer[(1, 1)].fg, ratatui::style::Color::Red);
    assert_eq!(color("refused_mce", 2), ratatui::style::Color::Red);
    assert_eq!(color("LOW", 3), ratatui::style::Color::Green);
}
