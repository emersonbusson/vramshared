// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/dashboard/tests/gpu_and_wddm.rs
// Included by `dashboard/tests.rs`: GPU panel, NVML, WDDM activity, detected adapter, and host WDDM telemetry tests.

#[test]
fn stabilized_gpu_process_rows_hold_recent_host_pids_and_name_ramshared_worker() {
    use crate::monitor::gpu_activity::{engine_sample, stabilized_process_rows};
    let mut observation = wddm_observation();
    observation
        .status
        .insert("cache_state".into(), json!("ACTIVE"));
    let sample = observation.status.get_mut("host_gpu_activity").unwrap();
    sample["report"]["schema_version"] = json!(2);
    sample["report"]["adapters"][0]["engines"] = json!([
        {"index": 0, "kind": "3D", "busy_pct": 18, "processes": [
            {"pid": 1840, "busy_pct": 12}
        ]}
    ]);
    let mut history = DashHistory::default();
    history.push_observation(&observation);
    let live = stabilized_process_rows(
        &observation,
        engine_sample(&observation).as_ref(),
        &history,
        Language::En,
    );
    assert!(
        live.iter().any(|r| r.contains("RamShared CUDA worker")),
        "active cache must show RamShared CUDA worker: {live:?}"
    );
    assert!(
        live.iter().any(|r| r.contains("Host PID 1840 · 12% (3D)")),
        "live host PID must include host/engine context: {live:?}"
    );

    // Next 1s tick dips to 0% busy with empty process list: PID stays calmly
    // visible for up to 6s instead of flickering off immediately.
    observation.epoch_ms += 1_000;
    let sample = observation.status.get_mut("host_gpu_activity").unwrap();
    sample["report"]["sampled_at_unix_ms"] = json!(observation.epoch_ms - 100);
    sample["valid_before_unix_ms"] = json!(observation.epoch_ms + 3_000);
    sample["report"]["adapters"][0]["engines"] = json!([
        {"index": 0, "kind": "3D", "busy_pct": 0, "processes": []}
    ]);
    history.push_observation(&observation);
    let held = stabilized_process_rows(
        &observation,
        engine_sample(&observation).as_ref(),
        &history,
        Language::En,
    );
    assert!(
        held.iter()
            .any(|r| r.contains("Host PID 1840 · recent (3D)")),
        "recent host PID should remain stabilized across 1s dip: {held:?}"
    );

    // After >6s idle, host PID expires cleanly to "Host GPU apps: idle" while
    // RamShared's own CUDA worker remains visible.
    observation.epoch_ms += 7_000;
    let sample = observation.status.get_mut("host_gpu_activity").unwrap();
    sample["report"]["sampled_at_unix_ms"] = json!(observation.epoch_ms - 100);
    sample["valid_before_unix_ms"] = json!(observation.epoch_ms + 3_000);
    history.push_observation(&observation);
    let idle = stabilized_process_rows(
        &observation,
        engine_sample(&observation).as_ref(),
        &history,
        Language::En,
    );
    assert!(
        idle.iter().any(|r| r.contains("Host GPU apps: idle")),
        "expired host PID should settle cleanly to idle: {idle:?}"
    );
    assert!(idle.iter().any(|r| r.contains("RamShared CUDA worker")));
}

#[test]
fn dashboard_preserves_history_and_reports_gpu_only_delay() {
    let mut observation = active_cache_observation();
    for (key, value) in [
        ("overall_state", json!("BLOCKED")),
        ("protection_state", json!("READY")),
        ("origin_state", json!("READY")),
        ("guardian_state", json!("HEALTHY")),
        ("control_plane_state", json!("vsock_leased")),
        ("order_ok", json!(true)),
        ("ghost", json!(false)),
        ("health_errors", json!([])),
        ("reasons", json!([])),
        (
            "measurement_errors",
            json!(["gpu_cache_telemetry_invalid_or_stale"]),
        ),
    ] {
        observation.status.insert(key.into(), value);
    }
    let mut history = DashHistory::default();
    history.cache_hit_rate.push_back(18);
    history.cache_origin_reads.push_back(79);
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).expect("terminal");
    let render = |terminal: &mut Terminal<TestBackend>, observation: &Observation| {
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    observation,
                    &history,
                    &metadata(),
                    Language::En,
                    Screen::Main,
                )
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let rendered = buffer
            .content()
            .chunks(120)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        (rendered, buffer[(0, 0)].fg)
    };
    let (rendered, color) = render(&mut terminal, &observation);
    assert!(
        rendered.contains("BLOCKED — GPU telemetry delayed"),
        "{rendered}"
    );
    assert_eq!(color, Color::Yellow);
    let cache_column = |rendered: &str| {
        let (left, _) = rendered
            .lines()
            .find_map(|row| row.split_once("NOW"))
            .expect("cache counters remain visible");
        assert!(left.ends_with("  "), "{rendered}");
        left.chars().count()
    };
    let active_column = cache_column(&rendered);

    observation
        .status
        .insert("measurement_errors".into(), json!([]));
    observation
        .status
        .insert("cache_state".into(), json!("UNAVAILABLE"));
    let (rendered, color) = render(&mut terminal, &observation);
    assert!(rendered.contains("GPU cache unavailable"), "{rendered}");
    assert!(rendered.contains("Last recorded samples"), "{rendered}");
    assert!(rendered.contains("[0–100%]"), "{rendered}");
    assert_eq!(cache_column(&rendered), active_column);
    assert_eq!(color, Color::Yellow);

    observation.status.insert("order_ok".into(), json!(false));
    let (rendered, color) = render(&mut terminal, &observation);
    assert!(!rendered.contains("GPU cache unavailable"), "{rendered}");
    assert_eq!(color, Color::Red);
}

#[test]
fn dashboard_identifies_the_busiest_observed_gpu_engine() {
    let mut observation = active_cache_observation();
    observation.epoch_ms = 50_000;
    for (enc, dec, engine, busiest) in [
        (Some(41), Some(20), "enc", 41),
        (Some(5), Some(46), "dec", 46),
        (Some(26), Some(0), "kernels", 26),
        (None, None, "kernels", 26),
    ] {
        observation.status.insert(
            "gpu_utilization".to_string(),
            json!({
                "schema_version": 1,
                "gpu_pct": 26,
                "memory_pct": 21,
                "encoder_pct": enc,
                "decoder_pct": dec,
                "sampled_at_unix_ms": 49_500,
            }),
        );
        let row = gpu_busy_line(&observation, Language::En, 58);
        assert!(row.contains(&format!("NVML busy {engine} ")), "{row}");
        assert!(row.contains(&format!("{busiest}% · mem 21%")), "{row}");
    }
}

#[test]
fn dashboard_shows_processes_and_recent_codec_operations() {
    use crate::monitor::gpu_activity::{codec_activity_line, engine_sample};
    let mut observation = wddm_observation();
    let sample = observation.status.get_mut("host_gpu_activity").unwrap();
    sample["report"]["schema_version"] = json!(2);
    sample["report"]["adapters"][0]["engines"] = json!([
        {"index": 0, "kind": "3D", "busy_pct": 95, "processes": [
            {"pid": 5104, "busy_pct": 90}, {"pid": 2012, "busy_pct": 3},
            {"pid": 3308, "busy_pct": 2}
        ]},
        {"index": 2, "kind": "VideoEncode", "busy_pct": 40, "processes": [
            {"pid": 4112, "busy_pct": 40}
        ]}
    ]);
    let sample = engine_sample(&observation).unwrap();
    assert!(sample.busy_line(Language::En, 66).contains("WDDM 3D "));
    assert_eq!(
        sample.process_lines(Language::En),
        [" PID 5104 · 90%", " PID 2012 · 3%", " PID 3308 · 2%"]
    );

    observation
        .status
        .insert("cache_state".into(), json!("ACTIVE"));
    let cache = observation.status.get_mut("gpu_cache").unwrap();
    cache["sampled_at_unix_ms"] = json!(49_000);
    cache["gpu_codec_activity"] = json!({
        "compression_age_ms": 800, "decompression_age_ms": 4200
    });
    assert_eq!(
        codec_activity_line(&observation, Language::PtBr).as_deref(),
        Some(" GPU LZ4 · compactou · descompactou")
    );

    let mut terminal = Terminal::new(TestBackend::new(136, 42)).unwrap();
    terminal
        .draw(|frame| {
            draw(
                frame,
                &observation,
                &DashHistory::default(),
                &metadata(),
                Language::En,
                Screen::Main,
            );
        })
        .unwrap();
    let output = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect::<String>();
    for expected in [
        "PID 5104 · 90%",
        "PID 3308 · 2%",
        "GPU LZ4 · compressed · decompressed",
    ] {
        assert!(output.contains(expected), "{expected}");
    }
    observation.epoch_ms = 51_000;
    assert!(engine_sample(&observation).is_none());
    assert_eq!(
        codec_activity_line(&observation, Language::En).as_deref(),
        Some(" GPU LZ4 · compressed")
    );
    observation.epoch_ms = 54_100;
    assert_eq!(codec_activity_line(&observation, Language::En), None);
}

#[test]
fn matched_host_activity_survives_cache_off() {
    let mut observation = wddm_observation();
    let row = gpu_busy_line(&observation, Language::En, 58);
    assert!(
        row.contains("WDDM VideoEncode") && row.contains("40% · 1000 ms"),
        "{row}"
    );
    observation.gpu = None;
    let row = gpu_busy_line(&observation, Language::En, 58);
    assert!(row.contains("Host WDDM VideoEncode"), "{row}");
    observation.epoch_ms = 51_000;
    assert!(!gpu_busy_line(&observation, Language::En, 58).contains("WDDM"));
}

#[test]
fn main_gpu_panel_names_the_missing_worker_budget_beside_live_host_activity() {
    let mut observation = wddm_observation();
    observation.gpu = None;
    observation
        .status
        .insert("cache_state".into(), json!("UNAVAILABLE"));
    let missing_budget_pt = format!(
        "Orçamento de VRAM do worker: {}",
        text(Language::PtBr).not_measured
    );
    for (language, budget, activity, ambiguous) in [
        (
            Language::En,
            "Worker VRAM budget: not measured",
            "Host WDDM VideoEncode",
            "GPU: unavailable",
        ),
        (
            Language::PtBr,
            missing_budget_pt.as_str(),
            "WDDM host VideoEncode",
            "GPU: indisponível",
        ),
    ] {
        let mut terminal = Terminal::new(TestBackend::new(148, 42)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &observation,
                    &DashHistory::default(),
                    &metadata(),
                    language,
                    Screen::Main,
                );
            })
            .unwrap();
        let output = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(output.contains(budget), "{budget}");
        assert!(output.contains(activity), "{activity}");
        assert!(!output.contains(ambiguous), "{ambiguous}");
    }
}

#[test]
fn activity_meter_handles_windows_clock_ahead_of_guest() {
    let mut observation = wddm_observation();
    let sample = observation.status.get_mut("host_gpu_activity").unwrap();
    sample["report"]["sampled_at_unix_ms"] = json!(65_000);
    sample["sampled_at_guest_unix_ms"] = json!(49_500);
    let row = gpu_busy_line(&observation, Language::En, 58);
    assert!(
        row.contains("WDDM VideoEncode") && row.contains("40%"),
        "{row}"
    );
    observation.epoch_ms = 51_000;
    assert!(!gpu_busy_line(&observation, Language::En, 58).contains("WDDM"));
}

#[test]
fn unmatched_host_activity_is_not_a_gpu_reading() {
    let mut observation = wddm_observation();
    let gpu = observation.gpu.as_mut().unwrap();
    gpu.adapter.luid = Some("00000000:00000010".into());
    gpu.adapter.node_mask = Some(2);
    assert!(!gpu_busy_line(&observation, Language::En, 58).contains("WDDM"));
    observation.gpu = None;
    let adapters = observation.status.get_mut("host_gpu_activity").unwrap()["report"]["adapters"]
        .as_array_mut()
        .unwrap();
    let mut second = adapters[0].clone();
    second["physical_index"] = json!(1);
    adapters.push(second);
    assert!(!gpu_busy_line(&observation, Language::En, 58).contains("WDDM"));
}

#[test]
fn host_catalog_selects_dashboard_gpu_when_cache_is_off() {
    let mut observation = wddm_observation();
    let sample = observation.status.get_mut("host_gpu_activity").unwrap();
    sample["preferred_host_adapter"] = json!({"luid": "00000000:00000010", "physical_index": 0});
    let adapters = sample["report"]["adapters"].as_array_mut().unwrap();
    adapters.push(json!({
        "luid": "00000000:00000011", "physical_index": 0,
        "engines": [{"index": 0, "kind": "3D", "busy_pct": 99}]
    }));
    observation.gpu = None;
    let row = gpu_busy_line(&observation, Language::En, 58);
    assert!(
        row.contains("Host WDDM VideoEncode") && row.contains("40%"),
        "{row}"
    );

    let sample = observation.status.get_mut("host_gpu_activity").unwrap();
    sample["preferred_host_adapter"]["physical_index"] = json!(9);
    assert!(!gpu_busy_line(&observation, Language::En, 58).contains("WDDM"));
}

#[test]
fn activity_provider_change_replaces_the_meter() {
    let mut observation = wddm_observation();
    observation.status.insert(
        "gpu_utilization".into(),
        json!({
            "schema_version": 1, "gpu_pct": 13, "memory_pct": 2, "sampled_at_unix_ms": 49_500
        }),
    );
    let wddm = gpu_busy_line(&observation, Language::En, 58);
    assert!(wddm.contains("WDDM") && wddm.contains("40%"), "{wddm}");
    observation.status.remove("host_gpu_activity");
    let nvml = gpu_busy_line(&observation, Language::En, 58);
    assert!(nvml.contains("NVML") && nvml.contains("13%"), "{nvml}");
}

#[test]
fn main_dashboard_renders_live_idle_stale_and_unmeasured_gpu_busy() {
    let mut observation = active_cache_observation();
    observation.epoch_ms = 50_000;

    observation.status.insert(
        "gpu_utilization".to_string(),
        json!({
            "schema_version": 1,
            "gpu_pct": 13,
            "memory_pct": 2,
            "sampled_at_unix_ms": 49_500
        }),
    );
    let en = gpu_busy_line(&observation, Language::En, 58);
    assert!(en.contains("NVML busy"), "{en}");
    assert!(en.contains("13%"), "{en}");
    assert!(en.contains("mem 2%"), "{en}");
    assert!(!en.contains("not measured"), "{en}");
    let pt = gpu_busy_line(&observation, Language::PtBr, 38);
    assert!(pt.contains("NVML ocupada"), "{pt}");
    assert!(pt.contains("13%"), "{pt}");
    assert!(pt.contains("mem 2%"), "{pt}");

    let mut terminal = Terminal::new(TestBackend::new(120, 36)).expect("terminal");
    terminal
        .draw(|frame| {
            draw(
                frame,
                &observation,
                &DashHistory::default(),
                &metadata(),
                Language::En,
                Screen::Main,
            )
        })
        .expect("draw");
    let frame_text = terminal
        .backend()
        .buffer()
        .content
        .chunks(120)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(frame_text.contains("13% · mem 2%"), "{frame_text}");
    assert!(frame_text.contains("NVML busy kernels"), "{frame_text}");
    assert!(!frame_text.contains("GPU busy: not measured"), "{frame_text}");

    observation.status.insert(
        "gpu_utilization".to_string(),
        json!({
            "schema_version": 1,
            "gpu_pct": 0,
            "memory_pct": 0,
            "sampled_at_unix_ms": 49_500
        }),
    );
    assert!(gpu_busy_line(&observation, Language::En, 58).contains("0% · mem 0%"));

    observation.status.insert(
        "gpu_utilization".to_string(),
        json!({
            "schema_version": 1,
            "gpu_pct": 42,
            "memory_pct": 9,
            "sampled_at_unix_ms": 1_000
        }),
    );
    assert_eq!(gpu_busy_line(&observation, Language::En, 58), " GPU busy: stale");
    assert_eq!(
        gpu_busy_line(&observation, Language::PtBr, 58),
        format!(" GPU ocupada: {}", text(Language::PtBr).stale)
    );

    observation.status.insert(
        "gpu_utilization".to_string(),
        json!({
            "schema_version": 1,
            "gpu_pct": 42,
            "memory_pct": 9,
            "sampled_at_unix_ms": 49_500
        }),
    );
    observation.errors.push("sample_refresh_failed".to_string());
    assert_eq!(gpu_busy_line(&observation, Language::En, 58), " GPU busy: stale");
    observation.errors.clear();

    observation
        .status
        .insert("gpu_utilization".to_string(), json!(null));
    assert_eq!(
        gpu_busy_line(&observation, Language::En, 58),
        " GPU busy: not measured"
    );
    observation.status.insert(
        "gpu_utilization".to_string(),
        json!({
            "schema_version": 1,
            "gpu_pct": 101,
            "memory_pct": 2,
            "sampled_at_unix_ms": 49_500
        }),
    );
    assert_eq!(
        gpu_busy_line(&observation, Language::En, 58),
        " GPU busy: not measured"
    );
    observation.status.remove("gpu_utilization");
    assert_eq!(
        gpu_busy_line(&observation, Language::PtBr, 58),
        format!(" {}", text(Language::PtBr).gpu_busy)
    );
}

#[test]
fn dashboard_header_uses_installed_release_version_and_gpu_panel_shows_detected_adapter() {
    use super::super::render::format_dashboard_version_line;
    use super::gpu_status::{DetectedGpuSummary, parse_cpu_model_name};
    use super::host_wddm_gpu::{HOST_WDDM_MAX_AGE, HostGpuHardwareIds, HostWddmGpuSample};
    use crate::readiness::d3d12_probe::{D3d12Observation, ObservedAdapterKind};
    use std::time::{Duration, Instant};

    // CPU-informed AMD APU identification: exact Vega model only for documented silicon;
    // unknown APUs preserve raw DXG name + CPU model without guessing a Vega number.
    assert_eq!(
        parse_cpu_model_name("processor\t: 0\nmodel name\t: AMD Ryzen 5 5600G with Radeon Graphics\n"),
        Some("AMD Ryzen 5 5600G with Radeon Graphics".to_string())
    );
    let uma_vega7 = DetectedGpuSummary::from_d3d12_with_cpu(
        &D3d12Observation {
            adapter_kind: ObservedAdapterKind::IntegratedUma,
            description: Some("AMD Radeon(TM) Graphics".into()),
            dedicated_reported_bytes: 2_130_460_672,
            shared_system_bytes: 16 * GIB,
            claims_physical_vram: false,
            admitted_bytes: 0,
            admission_reason: "host-placement-authority-absent",
        },
        Some("AMD Ryzen 5 5600G with Radeon Graphics"),
    )
    .expect("vega 7 summary");
    assert_eq!(uma_vega7.name, "AMD Radeon Vega 7 (Ryzen 5 5600G)");
    assert_eq!(uma_vega7.raw_name, "AMD Radeon(TM) Graphics");
    let unknown_apu = DetectedGpuSummary::from_d3d12_with_cpu(
        &D3d12Observation {
            adapter_kind: ObservedAdapterKind::IntegratedUma,
            description: Some("AMD Radeon(TM) Graphics".into()),
            dedicated_reported_bytes: 2 * GIB,
            shared_system_bytes: 16 * GIB,
            claims_physical_vram: false,
            admitted_bytes: 0,
            admission_reason: "host-placement-authority-absent",
        },
        Some("AMD Ryzen 9 9999X Custom"),
    )
    .expect("unknown apu summary");
    assert_eq!(
        unknown_apu.name,
        "AMD Radeon(TM) Graphics (Ryzen 9 9999X Custom)"
    );

    let sha = "148ddc467680152b9c42f960c86e998cd65136eb";
    assert_eq!(
        format_dashboard_version_line("1.0.8", Some("v1.0.9-rc.3"), sha, "clean"),
        "RamShared CLI v1.0.9-rc.3 · 148ddc46 (clean)"
    );
    assert_eq!(
        format_dashboard_version_line("1.0.8", Some("1.0.9-rc.3"), sha, "clean"),
        "RamShared CLI v1.0.9-rc.3 · 148ddc46 (clean)"
    );
    assert_eq!(
        format_dashboard_version_line("1.0.8", None, sha, "clean"),
        "RamShared CLI v1.0.8 · 148ddc46 (clean)"
    );
    assert_eq!(
        format_dashboard_version_line("1.0.8", Some("   "), sha, "clean"),
        "RamShared CLI v1.0.8 · 148ddc46 (clean)"
    );

    let mk = |kind, desc: Option<&str>, dedicated| D3d12Observation {
        adapter_kind: kind,
        description: desc.map(str::to_string),
        dedicated_reported_bytes: dedicated,
        shared_system_bytes: 16 * GIB,
        claims_physical_vram: false,
        admitted_bytes: 0,
        admission_reason: "host-placement-authority-absent",
    };

    for refused in [
        ObservedAdapterKind::Software,
        ObservedAdapterKind::NonRender,
        ObservedAdapterKind::Ambiguous,
    ] {
        assert!(
            DetectedGpuSummary::from_d3d12(&mk(refused, Some("Basic"), 0)).is_none(),
            "must hide non-hardware adapter {refused:?}"
        );
    }

    let uma = DetectedGpuSummary::from_d3d12(&mk(
        ObservedAdapterKind::IntegratedUma,
        Some(" AMD Radeon(TM) Graphics "),
        2_130_460_672,
    ))
    .expect("integrated UMA summary");
    let discrete = DetectedGpuSummary::from_d3d12(&mk(
        ObservedAdapterKind::Discrete,
        Some("NVIDIA GeForce RTX 2060"),
        6 * GIB,
    ))
    .expect("discrete summary");
    let hw_unnamed = DetectedGpuSummary::from_d3d12(&mk(
        ObservedAdapterKind::HardwareRender,
        Some("   "),
        2 * GIB,
    ))
    .expect("hardware render fallback name");
    assert_eq!(hw_unnamed.name, "GPU");

    let mut obs = active_cache_observation();
    obs.gpu = None;
    obs.status.insert("cache_state".into(), json!("OFF"));
    obs.status.insert("origin_state".into(), json!("OFF"));
    obs.status.insert("overall_state".into(), json!("BLOCKED"));

    let mut meta = metadata();
    meta.version_line = format_dashboard_version_line("1.0.8", Some("v1.0.9-rc.3"), sha, "clean");
    meta.detected_gpu = Some(uma.clone());

    // Uncertain daemon liveness preserves fail-closed "Worker VRAM budget: not measured" + leading padding.
    let rendered_en = draw_screen(&obs, &meta, Language::En);
    assert!(rendered_en.contains("RamShared CLI v1.0.9-rc.3 · 148ddc46 (clean)"));
    assert!(rendered_en.contains("│ Adapter: AMD Radeon(TM) Graphics"));
    assert!(rendered_en.contains("│ Mode: integrated-uma · 2.0 GiB carve-out · 0 B admitted"));
    assert!(rendered_en.contains("│ Worker VRAM budget: not measured"));

    let rendered_pt = draw_screen(&obs, &meta, Language::PtBr);
    assert!(rendered_pt.contains("│ Adaptador: AMD Radeon(TM) Graphics"));
    assert!(rendered_pt.contains("│ Modo: UMA integrada · 2,0 GiB carve-out · 0 B admitido"));

    // Cleanly stopped daemon + live fresh Host WDDM sample shows live VRAM + engine busy bars
    // and honest "inactive (daemon off)" instead of "not measured".
    let mut stopped = obs.clone();
    stopped
        .status
        .insert("daemon".into(), json!({"alive": false, "pid": null}));
    meta.host_wddm_gpu = Some(HostWddmGpuSample {
        luid_token: "luid_0x00000000_0x000110a0_phys_0".into(),
        vmmem_bytes: None,
        dedicated_used_bytes: 758_284_288,
        shared_used_bytes: Some(292_294_656),
        busy_pct: 14,
        engine_kind: "Compute".to_string(),
        hardware_ids: Some(HostGpuHardwareIds {
            vendor_id: 0x1002,
            device_id: 0x1638,
            subsys_id: 0x8809_1043,
            revision: 0xC9,
        }),
        processes: Vec::new(),
        charts: Default::default(),
        observed_at: Instant::now(),
    });
    let live_wddm_en = draw_screen(&stopped, &meta, Language::En);
    assert!(
        live_wddm_en.contains("│ Board: AMD [1002:1638] · ASUS [1043:8809] · rev C9"),
        "{live_wddm_en}"
    );
    assert!(live_wddm_en.contains("│ Host VRAM"), "{live_wddm_en}");
    assert!(live_wddm_en.contains("723.2 MiB / 2.0 GiB"), "{live_wddm_en}");
    assert!(live_wddm_en.contains("│ Host GPU Compute"), "{live_wddm_en}");
    assert!(live_wddm_en.contains("14%"), "{live_wddm_en}");
    assert!(
        live_wddm_en.contains("│ Worker VRAM cache: inactive (daemon off)"),
        "{live_wddm_en}"
    );
    assert!(!live_wddm_en.contains("GPU busy: not measured"), "{live_wddm_en}");

    let live_wddm_pt = draw_screen(&stopped, &meta, Language::PtBr);
    assert!(
        live_wddm_pt.contains("│ Placa: AMD [1002:1638] · ASUS [1043:8809] · rev C9"),
        "{live_wddm_pt}"
    );
    assert!(live_wddm_pt.contains("│ VRAM host"), "{live_wddm_pt}");
    assert!(live_wddm_pt.contains("│ GPU host Compute"), "{live_wddm_pt}");
    assert!(
        live_wddm_pt.contains("│ Cache VRAM do worker: inativo (daemon parado)"),
        "{live_wddm_pt}"
    );

    // Expired host WDDM sample (> 15 s) is NEVER rendered as live; cleanly stopped daemon shows inactive.
    meta.host_wddm_gpu = Some(HostWddmGpuSample {
        luid_token: "luid_0x00000000_0x000110a0_phys_0".into(),
        vmmem_bytes: None,
        dedicated_used_bytes: 758_284_288,
        shared_used_bytes: Some(0),
        busy_pct: 88,
        engine_kind: "3D".to_string(),
        hardware_ids: None,
        processes: Vec::new(),
        charts: Default::default(),
        observed_at: Instant::now() - HOST_WDDM_MAX_AGE - Duration::from_secs(2),
    });
    let expired_en = draw_screen(&stopped, &meta, Language::En);
    assert!(!expired_en.contains("Host VRAM"), "{expired_en}");
    assert!(!expired_en.contains("88%"), "{expired_en}");
    assert!(
        expired_en.contains("│ GPU busy: inactive (daemon off)"),
        "{expired_en}"
    );
    meta.host_wddm_gpu = None;

    // Discrete and generic hardware-render lines render truthfully in both languages.
    meta.detected_gpu = Some(discrete);
    let discrete_en = draw_screen(&obs, &meta, Language::En);
    assert!(discrete_en.contains("Adapter: NVIDIA GeForce RTX 2060"));
    assert!(discrete_en.contains("Mode: discrete · 6.0 GiB reported"));
    let discrete_pt = draw_screen(&obs, &meta, Language::PtBr);
    assert!(discrete_pt.contains("Modo: dedicada · 6,0 GiB reportados"));

    meta.detected_gpu = Some(hw_unnamed);
    let hw_en = draw_screen(&obs, &meta, Language::En);
    assert!(hw_en.contains("Mode: hardware-render · 2.0 GiB reported · 0 B admitted"));
    let hw_pt = draw_screen(&obs, &meta, Language::PtBr);
    assert!(hw_pt.contains("Modo: render de hardware · 2,0 GiB reportados · 0 B admitido"));

    // Calm STANDBY panel also surfaces the detected adapter + fresh Host WDDM bars.
    let mut standby = active_cache_observation();
    standby.gpu = None;
    standby.status.insert("cache_state".into(), json!("OFF"));
    standby.status.insert("origin_state".into(), json!("OFF"));
    standby.status.insert("overall_state".into(), json!("OFF"));
    standby
        .status
        .insert("protection_state".into(), json!("OFF"));
    standby.status.insert("guardian_state".into(), json!("OFF"));
    standby.status.insert("tiers".into(), json!({}));
    meta.detected_gpu = Some(uma);
    meta.host_wddm_gpu = Some(HostWddmGpuSample {
        luid_token: "luid_0x00000000_0x000110a0_phys_0".into(),
        vmmem_bytes: None,
        dedicated_used_bytes: 512 * MIB,
        shared_used_bytes: Some(0),
        busy_pct: 5,
        engine_kind: "3D".to_string(),
        hardware_ids: None,
        processes: Vec::new(),
        charts: Default::default(),
        observed_at: Instant::now(),
    });
    let calm_en = draw_screen(&standby, &meta, Language::En);
    assert!(calm_en.contains("Adapter: AMD Radeon(TM) Graphics"));
    assert!(calm_en.contains("Host VRAM"));
    assert!(calm_en.contains("Host GPU 3D"));
}

#[test]
fn live_d3d12_worker_renders_vega_adapter_board_carveout_floor_and_d3d12_worker_label() {
    use crate::monitor::dashboard::gpu_status::DetectedGpuSummary;
    use crate::readiness::d3d12_probe::ObservedAdapterKind;
    use crate::monitor::dashboard::host_wddm_gpu::{HostGpuHardwareIds, HostWddmGpuSample};
    use crate::monitor::gpu_observation_from_status;
    use std::time::Instant;

    const MIB: u64 = 1024 * 1024;
    let dedicated_total = 2_130_460_672u64; // 2,031.77 MiB AMD Vega 7 carve-out
    let used = 1_180 * MIB;
    let available = dedicated_total - used;
    let now_ms = 1_700_000_000_000u64;
    let mut status = serde_json::Map::new();
    status.insert(
        "gpu_budget".into(),
        json!({
            "schema_version": 1u8,
            "adapter": {
                "backend": "d3d12",
                "key": "luid:00000000:000110a0",
                "luid": "00000000:000110a0",
                "node_mask": 1
            },
            "total_bytes": dedicated_total,
            "budget_bytes": dedicated_total,
            "used_bytes": used,
            "available_bytes": available,
            "source": ramshared_vram::GpuBudgetSource::DriverReported,
            "sampled_at_unix_ms": now_ms
        }),
    );

    let gpu_obs = gpu_observation_from_status(&status).expect("d3d12 gpu observation");
    assert_eq!(gpu_obs.vram_reserve_source, "carveout-igpu");
    assert_eq!(gpu_obs.vram_reserve_enforced_mib, 845);
    assert_eq!(gpu_obs.vram_reserve_sealed_min_mib, 768);
    assert_eq!(gpu_obs.vram_reserve_sealed_percent, 40);
    assert_eq!(gpu_obs.vram_reserve_runtime_buffer_mib, 32);

    // Discrete CUDA backend retains the sealed 2,048 MiB + 256 MiB = 2,304 MiB floor unchanged.
    let mut cuda_status = status.clone();
    cuda_status["gpu_budget"]["adapter"]["backend"] = json!("cuda");
    let cuda_obs = gpu_observation_from_status(&cuda_status).expect("cuda gpu observation");
    assert_eq!(cuda_obs.vram_reserve_source, "sealed-manifest");
    assert_eq!(cuda_obs.vram_reserve_enforced_mib, 2304);

    let mut obs = active_cache_observation();
    obs.epoch_ms = now_ms;
    obs.gpu = Some(gpu_obs);
    obs.status.insert(
        "capacity".into(),
        json!({
            "cache_target_kib": 480u64 * 1024,
            "logical_capacity_kib": 4194304u64,
            "vram_cached_kib": 128u64 * 1024,
            "gpu_headroom_kib": available / 1024
        }),
    );
    obs.status.insert(
        "gpu_cache".into(),
        json!({
            "schema_version": 1u8,
            "sampled_at_unix_ms": now_ms,
            "codec": {"capability": "gpu_lz4", "state": "ready", "refusal_reason": null},
            "logical_cached_bytes": 256u64 * MIB,
            "physical_cache_slab_bytes": 476u64 * MIB,
            "codec_workspace_bytes": 0u64,
            "compressed_payload_bytes": 96u64 * MIB,
            "raw_payload_bytes": 0u64,
            "metadata_bytes": 65536u64,
            "raw_bypass_bytes": 0u64,
            "codec_integrity_errors": 0u64,
            "codec_decode_errors": 0u64,
            "codec_timeouts": 0u64
        }),
    );
    let mut meta = metadata();
    meta.detected_gpu = Some(DetectedGpuSummary {
        name: "AMD Radeon Vega 7 (Ryzen 5 5600G)".into(),
        raw_name: "AMD Radeon(TM) Graphics".into(),
        kind: ObservedAdapterKind::IntegratedUma,
        dedicated_bytes: dedicated_total,
        admitted_bytes: 480 * MIB,
    });
    meta.host_wddm_gpu = Some(HostWddmGpuSample {
        luid_token: "luid_0x00000000_0x000110a0_phys_0".into(),
        vmmem_bytes: None,
        dedicated_used_bytes: used,
        shared_used_bytes: Some(0),
        busy_pct: 12,
        engine_kind: "3D".into(),
        hardware_ids: Some(HostGpuHardwareIds {
            vendor_id: 0x1002,
            device_id: 0x1638,
            subsys_id: 0x8809_1043,
            revision: 0xc9,
        }),
        processes: Vec::new(),
        charts: Default::default(),
        observed_at: Instant::now(),
    });

    let rendered = draw_screen(&obs, &meta, Language::En);

    assert!(
        rendered.contains("Adapter: AMD Radeon Vega 7 (Ryzen 5 5600G)"),
        "{rendered}"
    );
    assert!(
        rendered.contains("Board: AMD [1002:1638] · ASUS [1043:8809] · rev C9"),
        "{rendered}"
    );
    assert!(
        rendered.contains("Safety floor") && rendered.contains("845.0 MiB"),
        "{rendered}"
    );
    assert!(!rendered.contains("2.6 GiB"), "{rendered}");
    assert!(
        rendered.contains("RamShared D3D12 worker"),
        "{rendered}"
    );
}

fn draw_screen(o: &Observation, m: &DashboardMetadata, lang: Language) -> String {
    let mut terminal = Terminal::new(TestBackend::new(148, 36)).unwrap();
    terminal
        .draw(|frame| draw(frame, o, &DashHistory::default(), m, lang, Screen::Main))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .chunks(148)
        .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn gpu_card_shows_standby_verified_failover_and_live_wddm_processes_without_hiding_uncertain_state() {
    use crate::monitor::dashboard::gpu_status::DetectedGpuSummary;
    use crate::monitor::dashboard::host_wddm_gpu::{HostWddmGpuProcess, HostWddmGpuSample};
    use crate::readiness::d3d12_probe::ObservedAdapterKind;
    use std::time::Instant;

    const MIB: u64 = 1024 * 1024;
    let mut meta = metadata();
    meta.detected_gpu = Some(DetectedGpuSummary {
        name: "AMD Radeon Vega 7 (Ryzen 5 5600G)".into(),
        raw_name: "AMD Radeon(TM) Graphics".into(),
        kind: ObservedAdapterKind::IntegratedUma,
        dedicated_bytes: 2_130_460_672,
        admitted_bytes: 0,
    });
    meta.host_wddm_gpu = Some(HostWddmGpuSample {
        luid_token: "luid_0x00000000_0x000110a0_phys_0".into(),
        vmmem_bytes: None,
        dedicated_used_bytes: 720 * MIB,
        shared_used_bytes: Some(220 * MIB),
        busy_pct: 14,
        engine_kind: "3D".into(),
        hardware_ids: None,
        processes: vec![
            HostWddmGpuProcess { pid: 1948, name: Some("dwm".into()), engine_kind: "3D".into(), busy_pct: 11 },
            HostWddmGpuProcess { pid: 4242, name: None, engine_kind: "Compute".into(), busy_pct: 3 },
        ],
        charts: Default::default(),
        observed_at: Instant::now(),
    });
    let mut failover = active_cache_observation();
    failover.gpu = None;
    failover.status.insert("daemon".into(), json!({"alive": true, "pid": 3353635}));
    failover.status.insert("cache_state".into(), json!("UNAVAILABLE"));
    failover.status.insert("origin_state".into(), json!("READY"));
    failover.status.remove("host_gpu_activity");

    let fail_en = draw_screen(&failover, &meta, Language::En);
    assert!(fail_en.contains("Worker VRAM cache: SSD failover (cache unavailable)"), "{fail_en}");
    assert!(!fail_en.contains("Worker VRAM budget: not measured"), "{fail_en}");
    assert!(fail_en.contains("GPU proc: dwm (pid 1948) · 3D 11%"), "{fail_en}");
    assert!(fail_en.contains("GPU proc: pid 4242 · Compute 3%"), "{fail_en}");
    let fail_pt = draw_screen(&failover, &meta, Language::PtBr);
    assert!(fail_pt.contains("Cache VRAM do worker: failover SSD (cache indisponível)"), "{fail_pt}");

    // Adverse control (#13, Audit C6): origin != READY stays fail-closed ("not measured").
    let mut origin_down = failover.clone();
    origin_down.status.insert("origin_state".into(), json!("OFF"));
    let down_en = draw_screen(&origin_down, &meta, Language::En);
    assert!(down_en.contains("Worker VRAM budget: not measured"), "{down_en}");
    assert!(!down_en.contains("SSD failover"), "{down_en}");

    // Cleanly stopped STANDBY view (lifecycle.rs::draw_calm_gpu) renders "standby" + live WDDM processes.
    let mut standby = active_cache_observation();
    standby.gpu = None;
    standby.status.insert("daemon".into(), json!({"alive": false, "pid": null}));
    standby.status.insert("cache_state".into(), json!("OFF"));
    standby.status.insert("origin_state".into(), json!("OFF"));
    standby.status.insert("overall_state".into(), json!("OFF"));
    standby.status.insert("protection_state".into(), json!("OFF"));
    standby.status.insert("guardian_state".into(), json!("OFF"));
    standby.status.insert("tiers".into(), json!({}));
    let calm_en = draw_screen(&standby, &meta, Language::En);
    assert!(calm_en.contains("2.0 GiB carve-out · standby"), "{calm_en}");
    assert!(!calm_en.contains("0 B admitted"), "{calm_en}");
    assert!(calm_en.contains("GPU proc: dwm (pid 1948) · 3D 11%"), "{calm_en}");
    let calm_pt = draw_screen(&standby, &meta, Language::PtBr);
    assert!(calm_pt.contains("2,0 GiB carve-out · em espera"), "{calm_pt}");

    // Fresh WDDM sample with zero active processes shows calm idle line rather than blank space.
    meta.host_wddm_gpu.as_mut().unwrap().processes.clear();
    assert!(!draw_screen(&failover, &meta, Language::En).contains("GPU processes: idle"));
    meta.host_wddm_gpu.as_mut().unwrap().busy_pct = 0;
    let idle_en = draw_screen(&failover, &meta, Language::En);
    assert!(idle_en.contains("GPU processes: idle (0%)"), "{idle_en}");
    let idle_pt = draw_screen(&failover, &meta, Language::PtBr);
    assert!(idle_pt.contains("Processos GPU: ociosos (0%)"), "{idle_pt}");
}
