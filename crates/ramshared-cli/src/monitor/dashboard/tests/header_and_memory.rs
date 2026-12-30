// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/dashboard/tests/header_and_memory.rs
// Included by `dashboard/tests.rs`: header verdicts, memory, pressure, and formatting tests.

#[test]
fn dashboard_separates_unobserved_empty_and_fractional_swap_usage() {
    let mut obs = active_cache_observation();
    let en = |obs: &Observation| draw_screen(obs, &metadata(), Language::En);
    assert!(en(&obs).contains("watch SSD at 78%"));
    obs.mem.swap_total_kib = Some(10000);
    obs.mem.swap_free_kib = Some(9999);
    let disk = |obs: &mut Observation, value| {
        obs.status.insert("tiers".into(), json!({"disk": value}));
    };
    disk(&mut obs, json!({"used_kib":1,"size_kib":10000}));
    let frame = en(&obs);
    assert!(frame.contains("watch SSD at <1%"));
    assert!(frame.matches("<1%").count() >= 2);
    disk(&mut obs, json!({"used_kib":0,"size_kib":10000}));
    assert!(en(&obs).contains("watch SSD at 0%"));
    for invalid in [
        json!(null),
        json!({"used_kib": 1, "size_kib": 0}),
        json!({"present": false, "used_kib": 12, "size_kib": 20}),
        json!({"used_kib": 21, "size_kib": 20}),
        json!({"used_kib": 21, "size_kib": u64::MAX}),
    ] {
        disk(&mut obs, invalid);
        let frame = en(&obs);
        assert!(frame.contains("SSD usage unavailable"));
        assert!(!frame.contains("watch SSD at"));
        assert!(draw_screen(&obs, &metadata(), Language::PtBr).contains("uso do SSD indisponível"));
    }
}

/// The pressure panel names the authority's own state and the lease
/// deadline, so the operator can tell "the peer has not arrived" from
/// "the lease is live" without reading the JSON.
#[test]
fn the_pressure_panel_names_the_control_plane_state() {
    let mut observation = active_cache_observation();
    observation
        .status
        .insert("control_plane_state".to_string(), json!("vsock_leased"));
    observation.status.insert(
        "control_plane_lease_deadline_ms".to_string(),
        json!(20_000u64),
    );
    let line = control_plane_line(&observation, Language::PtBr);
    assert!(line.contains("PLANO DE CONTROLE"), "{line}");
    assert!(line.contains("vsock_leased"), "{line}");
    assert!(line.contains("19 s"), "{line}");
    let english = control_plane_line(&observation, Language::En);
    assert!(english.contains("CONTROL PLANE"), "{english}");
}

/// The footer's "now" line reads the origin's state in the console's
/// language. A hardcoded Portuguese adjective inside the English sentence
/// ("Origin PRONTA") was the visible symptom.
#[test]
fn the_footer_names_the_origin_state_in_the_console_language() {
    let mut observation = active_cache_observation();
    observation
        .status
        .insert("origin_state".to_string(), json!("READY"));
    let english = action_now_line(&observation, Language::En);
    assert!(english.contains("Origin READY"), "{english}");
    assert!(!english.contains("PRONTA"), "{english}");
    let portuguese = action_now_line(&observation, Language::PtBr);
    assert!(portuguese.contains("PRONTO"), "{portuguese}");
    assert!(!portuguese.contains("PRONTA"), "{portuguese}");
}

/// An empty cache must render, not panic.
#[test]
fn an_empty_cache_renders_without_panicking() {
    let mut observation = active_cache_observation();
    observation
        .status
        .insert("cache_hits".to_string(), json!(0u64));
    observation
        .status
        .insert("cache_fallback_reads".to_string(), json!(0u64));
    let snapshot = cache_snapshot(&observation);
    assert_eq!(snapshot.hit_rate(), None, "no traffic means no rate");
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).expect("terminal");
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
        .expect("the dashboard must render an empty cache");
}

/// A guarded control plane is not by itself memory pressure.
#[test]
fn a_guarded_console_without_pressure_names_no_reserve_cause() {
    let mut observation = active_cache_observation();
    observation.mem.available_kib = Some(11 * 1024 * 1024);
    assert_eq!(observation.string("overall_state"), "GUARDED");
    assert_eq!(degraded_cause(&observation, Language::En), None);

    let mut terminal = Terminal::new(TestBackend::new(120, 40)).expect("terminal");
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
    let buffer = terminal.backend().buffer();
    let width = buffer.area().width as usize;
    let rendered = buffer
        .content()
        .chunks(width)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    let header = rendered
        .lines()
        .find(|line| line.contains("Overall:"))
        .expect("the header renders the overall verdict");
    assert!(header.contains("DEGRADED"), "{header}");
    assert!(
        !header.contains("control reserve"),
        "a guarded verdict with 11 GiB available must not claim reserve pressure: {header}"
    );
}

#[test]
fn a_guarded_console_below_the_reserve_names_the_reserve() {
    let mut observation = active_cache_observation();
    observation.mem.available_kib = Some(3 * 1024 * 1024);
    let cause = degraded_cause(&observation, Language::En).expect("reserve cause");
    assert!(cause.contains("reserve"), "{cause}");
    assert!(cause.contains("3.00/4.00 GiB"), "{cause}");
}

#[test]
fn a_guarded_console_uses_the_supervisor_byte_precise_reserve() {
    let mut observation = active_cache_observation();
    observation.mem.total_kib = Some(16 * 1024 * 1024 + 1);
    observation.mem.available_kib = Some(4 * 1024 * 1024);
    let cause = degraded_cause(&observation, Language::En).expect("rounded reserve shortage");
    assert!(cause.contains("reserve"), "{cause}");
}

#[test]
fn a_guarded_console_in_the_recovery_band_names_the_recovery() {
    let mut observation = active_cache_observation();
    observation.mem.available_kib = Some(4 * 1024 * 1024 + 512 * 1024);
    let cause = degraded_cause(&observation, Language::En).expect("recovery cause");
    assert!(cause.contains("recovery"), "{cause}");
    assert!(cause.contains("4.50/5.00 GiB"), "{cause}");
}

#[test]
fn a_guarded_console_under_psi_names_the_pressure() {
    let mut observation = active_cache_observation();
    observation.mem.available_kib = Some(11 * 1024 * 1024);
    observation.control_plane.memory_psi_full_avg10 = 3.0;
    assert_eq!(
        degraded_cause(&observation, Language::En).as_deref(),
        Some("PSI full 3.00%")
    );
}

#[test]
fn guarded_cause_uses_psi_only_when_it_is_measured() {
    let mut observation = active_cache_observation();
    observation.mem.available_kib = Some(11 * 1024 * 1024);
    observation.control_plane.memory_psi_full_avg10 = 3.0;
    observation.control_plane.memory_psi_available = false;
    assert_eq!(degraded_cause(&observation, Language::En), None);
    observation.control_plane.memory_psi_available = true;
    observation.mem.total_kib = None;
    assert_eq!(
        degraded_cause(&observation, Language::En).as_deref(),
        Some("PSI full 3.00%")
    );
}

#[test]
fn a_healthy_console_never_names_a_pressure_cause() {
    let mut observation = active_cache_observation();
    observation
        .status
        .insert("overall_state".to_string(), json!("HEALTHY"));
    observation.mem.available_kib = Some(1024 * 1024);
    observation.control_plane.memory_psi_full_avg10 = 8.0;
    assert_eq!(degraded_cause(&observation, Language::En), None);
}

#[test]
fn standalone_zram_with_daemon_off_renders_yellow_standby_and_real_faults_stay_red_blocked() {
    let mut obs = active_cache_observation();
    obs.status.insert("overall_state".into(), json!("BLOCKED"));
    obs.status.insert("protection_state".into(), json!("READY"));
    obs.status.insert("origin_state".into(), json!("OFF"));
    obs.status.insert("cache_state".into(), json!("OFF"));
    obs.status.insert("guardian_state".into(), json!("BLOCKED"));
    obs.status
        .insert("daemon".into(), json!({"alive": false, "pid": null}));
    obs.status
        .insert("activation".into(), json!({"active": false}));
    obs.status.insert("ghost".into(), json!(false));
    obs.status.insert("order_ok".into(), json!(true));
    obs.status.insert("reasons".into(), json!([]));
    obs.status.insert(
        "health_errors".into(),
        json!([
            "pump-health: unreadable: Permission denied (os error 13)",
            "hardware-health: unreadable: Permission denied (os error 13)"
        ]),
    );
    obs.status.remove("gpu_cache");
    obs.status.remove("capacity");
    obs.status.remove("cache_hits");
    obs.status.remove("cache_fallback_reads");
    obs.status.remove("origin_cache_io");

    let render = |o: &Observation, lang: Language| {
        let mut terminal = Terminal::new(TestBackend::new(136, 36)).expect("terminal");
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    o,
                    &DashHistory::default(),
                    &metadata(),
                    lang,
                    Screen::Main,
                )
            })
            .expect("draw");
        let buf = terminal.backend().buffer();
        let text = buf
            .content()
            .chunks(136)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        (text, buf[(0, 0)].fg)
    };

    let (en, color_en) = render(&obs, Language::En);
    assert_eq!(color_en, Color::Yellow);
    assert!(
        en.contains("STANDBY — standalone ZRAM (daemon off)"),
        "{en}"
    );
    assert!(en.contains("Swap: ZRAM (standalone)"), "{en}");
    assert!(en.contains("HOST WINDOWS: no sample (daemon off)"), "{en}");
    assert!(!en.contains("bridge off"), "{en}");
    assert!(
        en.contains("Daemon off — monitoring standalone ZRAM"),
        "{en}"
    );
    assert!(!en.contains("NOW OFF — not measured"), "{en}");

    let (pt, color_pt) = render(&obs, Language::PtBr);
    assert_eq!(color_pt, Color::Yellow);
    assert!(
        pt.contains("EM ESPERA — ZRAM autônomo (daemon parado)"),
        "{pt}"
    );
    assert!(pt.contains("Swap: ZRAM (autônomo)"), "{pt}");
    assert!(
        pt.contains("WINDOWS (host): sem leitura (daemon parado)"),
        "{pt}"
    );

    // Refusal 1: ghost swap MUST fail closed to RED BLOCKED with explicit cause.
    let mut ghost = obs.clone();
    ghost.status.insert("ghost".into(), json!(true));
    let (ghost_en, ghost_color) = render(&ghost, Language::En);
    assert_eq!(ghost_color, Color::Red);
    assert!(
        ghost_en.contains("BLOCKED — ghost swap detected"),
        "{ghost_en}"
    );

    // Refusal 2: non-permission runtime health error MUST fail closed to RED BLOCKED.
    let mut io_err = obs.clone();
    io_err
        .status
        .insert("health_errors".into(), json!(["origin_io_error"]));
    let (io_en, io_color) = render(&io_err, Language::En);
    assert_eq!(io_color, Color::Red);
    assert!(io_en.contains("BLOCKED — daemon off"), "{io_en}");

    // Refusal 3: swap priority order error MUST fail closed to RED BLOCKED with cause.
    let mut bad_order = obs.clone();
    bad_order.status.insert("order_ok".into(), json!(false));
    let (order_en, order_color) = render(&bad_order, Language::En);
    assert_eq!(order_color, Color::Red);
    assert!(
        order_en.contains("BLOCKED — swap priority order"),
        "{order_en}"
    );
}

/// The cache capacity lives under the status document's `capacity` object.
#[test]
fn capacity_panel_reads_the_published_capacity_object() {
    let observation = active_cache_observation();
    let cache = cache_snapshot(&observation);
    assert_eq!(cache.target_bytes, Some(33_792 * KIB));
    assert_eq!(cache.logical_capacity_bytes, Some(4 * GIB));
    assert_eq!(cache.headroom_bytes, Some(2_786_304 * KIB));
    assert_eq!(cache.fill_pct(), Some(1));

    let mut history = DashHistory::default();
    history.push_observation(&observation);
    assert_eq!(history.cache_fill.back(), Some(&1));

    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal
        .draw(|frame| {
            draw(
                frame,
                &observation,
                &history,
                &metadata(),
                Language::En,
                Screen::Main,
            )
        })
        .expect("draw");
    let buffer = terminal.backend().buffer();
    let width = buffer.area().width as usize;
    let rendered = buffer
        .content()
        .chunks(width)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("33.0 MiB"), "{rendered}");
    assert!(rendered.contains("4.0 GiB"), "{rendered}");
    assert!(rendered.contains("2.7 GiB"), "{rendered}");
}

/// A present `null` is an unmeasured capacity member. It must not fall
/// through to a legacy top-level duplicate and resurrect a stale figure.
#[test]
fn a_present_null_capacity_member_does_not_use_the_legacy_duplicate() {
    let mut observation = active_cache_observation();
    observation
        .status
        .get_mut("capacity")
        .and_then(|capacity| capacity.as_object_mut())
        .expect("capacity object")
        .insert("cache_target_kib".to_string(), json!(null));
    observation
        .status
        .insert("cache_target_kib".to_string(), json!(33_792u64));
    assert_eq!(cache_snapshot(&observation).target_bytes, None);

    observation.status.remove("capacity");
    assert_eq!(
        cache_snapshot(&observation).target_bytes,
        Some(33_792 * KIB),
        "an absent capacity object keeps the legacy shape readable"
    );
}

#[test]
fn pressure_shows_published_host_memory_without_inventing_psi() {
    let mut observation = active_cache_observation();
    observation.status.insert(
        "host_memory".to_string(),
        json!({
            "sampled_at_unix_ms": observation.epoch_ms,
            "total_bytes": 16u64 * GIB,
            "available_bytes": 4u64 * GIB,
            "commit_total_bytes": 8u64 * GIB,
            "commit_limit_bytes": 20u64 * GIB,
            "page_size_bytes": 4096u64
        }),
    );
    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal
        .draw(|frame| {
            draw(
                frame,
                &observation,
                &DashHistory::default(),
                &metadata(),
                Language::PtBr,
                Screen::Pressure,
            )
        })
        .expect("draw");
    let buffer = terminal.backend().buffer();
    let width = buffer.area().width as usize;
    let rendered = buffer
        .content()
        .chunks(width)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("WINDOWS (host)"), "{rendered}");
    assert!(rendered.contains("4,0 GiB"), "{rendered}");
    assert!(rendered.contains("12,0 GiB"), "{rendered}");
}

#[test]
fn main_dashboard_distinguishes_guest_and_fresh_host_available_memory() {
    let mut observation = active_cache_observation();
    observation.epoch_ms = 50_000;
    observation.status.insert(
        "host_memory".to_string(),
        json!({
            "sampled_at_unix_ms": 50_000u64,
            "total_bytes": 32u64 * GIB,
            "available_bytes": 768u64 * MIB,
            "commit_total_bytes": 8u64 * GIB,
            "commit_limit_bytes": 40u64 * GIB,
            "page_size_bytes": 4096u64
        }),
    );
    observation.status.insert(
        "zram_compression".to_string(),
        json!({
            "orig_data_bytes": 2u64 * GIB,
            "backed_data_bytes": 0_u64,
            "compr_data_bytes": 1100u64 * MIB,
            "mem_used_bytes": 1120u64 * MIB,
            "huge_pages": 24500u64,
            "compressor": "lzo-rle"
        }),
    );
    for (width, height) in [(120, 36), (80, 24)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &observation,
                    &DashHistory::default(),
                    &metadata(),
                    Language::PtBr,
                    Screen::Main,
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rendered = buffer
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("guest WSL2"), "{rendered}");
        assert!(rendered.contains("WINDOWS (host)"), "{rendered}");
        assert!(rendered.contains("768,0 MiB"), "{rendered}");
        assert!(rendered.contains("Pressão guest"), "{rendered}");
        assert!(rendered.contains("COMPRESSÃO"), "{rendered}");
        assert!(rendered.contains("1,86:1"), "{rendered}");
        if width == 80 {
            assert!(!rendered.contains(text(Language::PtBr).cost), "{rendered}");
        }
    }
}

#[test]
fn main_host_memory_line_refuses_stale_future_and_invalid_samples() {
    let mut observation = active_cache_observation();
    observation.epoch_ms = 50_000;
    let sample = |sampled_at, available| {
        json!({
            "sampled_at_unix_ms": sampled_at,
            "total_bytes": 32u64 * GIB,
            "available_bytes": available,
            "commit_total_bytes": 8u64 * GIB,
            "commit_limit_bytes": 40u64 * GIB,
            "page_size_bytes": 4096u64
        })
    };
    observation
        .status
        .insert("host_memory".into(), sample(35_200u64, 768u64 * MIB));
    observation.sample_age_ms = 200;
    assert!(host_memory_line(&observation, Language::PtBr).contains("768"));
    observation.sample_age_ms += 1;
    assert!(host_memory_line(&observation, Language::PtBr).contains("desatualizado"));
    observation.sample_age_ms = u64::MAX;
    assert!(host_memory_line(&observation, Language::PtBr).contains("desatualizado"));
    observation.sample_age_ms = 0;
    observation
        .status
        .insert("host_memory".into(), sample(34_999u64, 768u64 * MIB));
    let stale = host_memory_line(&observation, Language::PtBr);
    assert!(stale.contains("desatualizado"));
    assert!(!stale.contains("768"));
    observation
        .status
        .insert("host_memory".into(), sample(50_001u64, 768u64 * MIB));
    assert!(host_memory_line(&observation, Language::PtBr).contains("desatualizado"));
    observation
        .status
        .insert("host_memory".into(), sample(50_000u64, 33u64 * GIB));
    assert!(
        host_memory_line(&observation, Language::PtBr).contains(text(Language::PtBr).not_measured)
    );
    observation.status.remove("host_memory");
    assert!(
        host_memory_line(&observation, Language::PtBr).contains(text(Language::PtBr).not_measured)
    );
}

#[test]
fn compression_summary_keeps_only_complete_fields() {
    let mut observation = active_cache_observation();
    assert!(compression_line(&observation, Language::En, 80).is_none());
    observation.status.insert(
        "zram_compression".into(),
        json!({
            "orig_data_bytes": 2u64 * GIB,
            "backed_data_bytes": 0_u64,
            "compr_data_bytes": 1100u64 * MIB,
            "mem_used_bytes": 1120u64 * MIB,
            "huge_pages": 24500u64,
            "compressor": "lzo-rle"
        }),
    );
    let narrow = compression_line(&observation, Language::En, 38).unwrap();
    assert!(narrow.contains("1.86:1"));
    assert!(!narrow.contains("cost"));
    let wide = compression_line(&observation, Language::En, 120).unwrap();
    assert!(wide.contains("cost 1.1 GiB"));
    assert!(wide.contains("lzo-rle"));
    assert!(wide.contains("24500"));
    assert!(
        compression_line(&observation, Language::En, 0)
            .unwrap()
            .is_empty()
    );
    observation.status.insert(
        "zram_compression".into(),
        json!({
            "orig_data_bytes": u64::MAX,
            "backed_data_bytes": 0_u64,
            "compr_data_bytes": 0u64
        }),
    );
    let fallback = compression_line(&observation, Language::En, 20).unwrap();
    assert!(fallback.contains(text(Language::En).not_measured));
    assert!(Line::from(fallback.as_str()).width() <= 20);
    let wide_fallback = compression_line(&observation, Language::En, 120).unwrap();
    assert!(!wide_fallback.contains("saved"), "{wide_fallback}");
    assert!(!wide_fallback.contains('→'), "{wide_fallback}");
}

#[test]
fn compression_summary_distinguishes_zero_resident_and_spilled_from_not_measured() {
    let mut observation = active_cache_observation();
    observation.status.insert(
        "zram_compression".into(),
        json!({
            "orig_data_bytes": 312u64 * MIB,
            "backed_data_bytes": 312u64 * MIB,
            "compr_data_bytes": 0u64,
            "mem_used_bytes": 0u64,
            "huge_pages": 0u64,
            "compressor": "lzo-rle"
        }),
    );
    let spilled_en = compression_line(&observation, Language::En, 120).unwrap();
    assert!(
        spilled_en.contains("0 B in RAM") && spilled_en.contains("on origin"),
        "expected honest spilled resident label, got: {spilled_en}"
    );
    assert!(
        !spilled_en.contains(text(Language::En).not_measured),
        "measured empty/spilled zram must not say not measured: {spilled_en}"
    );
    let spilled_pt = compression_line(&observation, Language::PtBr, 120).unwrap();
    assert!(
        spilled_pt.contains("0 B em RAM") && spilled_pt.contains("na origem"),
        "expected PT-BR spilled label, got: {spilled_pt}"
    );

    observation.status.insert(
        "zram_compression".into(),
        json!({
            "orig_data_bytes": 1_775_386_624u64,
            "backed_data_bytes": 1_765_924_864u64,
            "same_pages": 2_310u64,
            "compr_data_bytes": 0u64,
            "mem_used_bytes": 0u64,
            "huge_pages": 0u64,
            "compressor": "lzo-rle"
        }),
    );
    let spilled_with_same = compression_line(&observation, Language::En, 120).unwrap();
    assert!(
        spilled_with_same.contains("0 B in RAM") && spilled_with_same.contains("on origin"),
        "spilled + same_pages zram must not say not measured: {spilled_with_same}"
    );

    observation.status.insert(
        "zram_compression".into(),
        json!({
            "orig_data_bytes": 0u64,
            "backed_data_bytes": 0u64,
            "compr_data_bytes": 0u64,
            "mem_used_bytes": 0u64,
            "huge_pages": 0u64,
            "compressor": "lzo-rle"
        }),
    );
    let empty_en = compression_line(&observation, Language::En, 120).unwrap();
    assert!(empty_en.contains("0 B resident"), "got: {empty_en}");
    assert!(!empty_en.contains(text(Language::En).not_measured));
}

#[test]
fn restart_hint_is_not_a_fake_live_verdict() {
    let observation = active_cache_observation();
    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal
        .draw(|frame| {
            draw(
                frame,
                &observation,
                &DashHistory::default(),
                &metadata(),
                Language::En,
                Screen::Details,
            )
        })
        .expect("draw");
    let buffer = terminal.backend().buffer();
    let width = buffer.area().width as usize;
    let rendered = buffer
        .content()
        .chunks(width)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("down --plan"), "{rendered}");
    assert!(
        !rendered.contains("SAFE"),
        "no live SAFE verdict: {rendered}"
    );
    assert!(
        !rendered.contains("BLOCKED"),
        "no live BLOCKED verdict: {rendered}"
    );
}

#[test]
fn sparkline_handles_absent_and_flat_series() {
    let empty = std::collections::VecDeque::new();
    assert_eq!(sparkline(&empty, 100, 10), "—");
    let flat = std::collections::VecDeque::from([0, 0, 0]);
    assert_eq!(sparkline(&flat, 100, 10), "▁▁▁");
    let extreme = std::collections::VecDeque::from([0, u64::MAX]);
    assert_eq!(sparkline(&extreme, u64::MAX, 10), "▁█");
    assert_eq!(sparkline(&extreme, u64::MAX, 0), "");
}

#[test]
fn bytes_keep_resolution_and_localize_decimal_separator() {
    assert_eq!(fmt_bytes(456 * KIB, Language::PtBr), "456,0 KiB");
    assert_eq!(fmt_bytes(33 * MIB, Language::En), "33.0 MiB");
}

#[test]
fn dashboard_does_not_invent_adapter_windows_or_cache_mode() {
    let observation = active_cache_observation();
    let mut history = DashHistory::default();
    history.push_observation(&observation);
    for (width, height) in [(80, 24), (120, 36)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &observation,
                    &history,
                    &metadata(),
                    Language::En,
                    Screen::Main,
                )
            })
            .expect("draw");
        let text = terminal
            .backend()
            .buffer()
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("RTX 2060"), "{text}");
        assert!(!text.contains("-5 min"), "{text}");
        assert!(!text.contains("RawOnly 1:1"), "{text}");
        assert!(text.contains("GPU"), "{text}");
        assert!(text.contains("RamShared swap"), "{text}");
    }
}

#[test]
fn unavailable_pressure_never_renders_fabricated_zero_percent() {
    let mut observation = active_cache_observation();
    observation.control_plane.memory_psi_available = false;
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).expect("terminal");
    terminal
        .draw(|frame| {
            draw(
                frame,
                &observation,
                &DashHistory::default(),
                &metadata(),
                Language::En,
                Screen::Pressure,
            )
        })
        .expect("draw");
    let text = terminal
        .backend()
        .buffer()
        .content()
        .chunks(120)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("unavailable"), "{text}");
    assert!(!text.contains("full  0.00%"), "{text}");
}
