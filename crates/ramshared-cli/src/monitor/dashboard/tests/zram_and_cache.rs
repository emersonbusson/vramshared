// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/dashboard/tests/zram_and_cache.rs
// Included by `dashboard/tests.rs`: ZRAM compression ratio, ZRAM & Cascade Engine panel, and pooled/active cache tests.

#[test]
fn active_cache_renders_the_effectiveness_panel_without_fake_compression() {
    let observation = active_cache_observation();
    let mut history = DashHistory::default();
    history.push_observation(&observation);
    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal
        .draw(|frame| {
            draw(
                frame,
                &observation,
                &history,
                &metadata(),
                Language::PtBr,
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
    assert!(rendered.contains("CACHE DA ORIGEM"), "{rendered}");
    assert!(rendered.contains("ATIVO"), "{rendered}");
    assert!(rendered.contains("na origem"), "{rendered}");
    assert!(rendered.contains("RawOnly"), "{rendered}");
    assert!(rendered.contains("[l] English"), "{rendered}");
    assert!(
        !rendered.contains("ratio"),
        "RawOnly must not invent a ratio: {rendered}"
    );
}

#[test]
fn zram_ratio_line_separates_zero_resident_from_unmeasured() {
    let mut observation = active_cache_observation();

    observation.status.insert(
        "zram_compression".to_string(),
        json!({
            "orig_data_bytes": 4_096_000u64,
            "backed_data_bytes": 4_096_000u64,
            "compr_data_bytes": 0u64,
            "same_pages": 0u64
        }),
    );
    assert_eq!(zram_ratio_line(&observation, Language::En), "zram 0 B");
    assert_eq!(zram_ratio_line(&observation, Language::PtBr), "zram 0 B");

    observation.status.insert(
        "zram_compression".to_string(),
        json!({
            "orig_data_bytes": 4_000_000u64,
            "backed_data_bytes": 1_000_000u64,
            "compr_data_bytes": 1_000_000u64,
            "same_pages": 0u64
        }),
    );
    assert_eq!(zram_ratio_line(&observation, Language::En), "zram 3.00:1");
    let sample = observation.status.get_mut("zram_compression").unwrap();
    sample["mem_used_bytes"] = json!(1_100_000u64);
    let detail = zram_engine_panel::extract_zram_metrics(&observation).unwrap();
    assert_eq!(detail.orig_bytes, 3_000_000);
    assert_eq!(detail.backed_bytes, 1_000_000);
    let sample = observation.status.get_mut("zram_compression").unwrap();
    sample["backed_data_bytes"] = json!(null);
    assert!(zram_engine_panel::extract_zram_metrics(&observation).is_none());
    assert_eq!(
        zram_ratio_line(&observation, Language::En),
        text(Language::En).not_measured
    );

    observation.status.remove("zram_compression");
    assert_eq!(
        zram_ratio_line(&observation, Language::En),
        text(Language::En).not_measured
    );
    assert_eq!(
        zram_ratio_line(&observation, Language::PtBr),
        text(Language::PtBr).not_measured
    );
}

#[test]
fn cache_hit_label_preserves_a_single_hit_below_one_percent() {
    let mut observation = active_cache_observation();
    observation.status.insert("cache_hits".into(), json!(1));
    for (fallback, label) in [(99, "1%"), (100, "<1%")] {
        observation
            .status
            .insert("cache_fallback_reads".into(), json!(fallback));
        assert_eq!(
            cache_snapshot(&observation).hit_label().as_deref(),
            Some(label)
        );
    }
    observation.status.insert("cache_hits".into(), json!(0));
    assert_eq!(
        cache_snapshot(&observation).hit_label().as_deref(),
        Some("0%")
    );
    observation.status.remove("cache_hits");
    assert_eq!(cache_snapshot(&observation).hit_label(), None);
}

#[test]
fn no_gpu_vram_cache_renders_detailed_zram_engine_panel_bilingually() {
    let mut observation = active_cache_observation();
    observation
        .status
        .insert("cache_state".into(), json!("OFF"));
    observation.status.remove("gpu_cache");
    observation.status.remove("vram_cached_kib");
    observation.status.remove("cache_hits");
    observation.status.remove("cache_fallback_reads");
    observation.status.remove("origin_cache_io");
    observation.status.insert(
        "capacity".into(),
        json!({
            "guaranteed_kib": null,
            "cache_target_kib": null,
            "logical_capacity_kib": null,
            "vram_cached_kib": null,
            "gpu_headroom_kib": null,
            "ssd_origin_written_kib": null,
            "fallback_swap_used_kib": 1_677_721u64
        }),
    );
    observation.status.insert(
        "zram_compression".into(),
        json!({
            "orig_data_bytes": 9_859_207_168u64,
            "backed_data_bytes": 0u64,
            "compr_data_bytes": 2_876_058_604u64,
            "mem_used_bytes": 2_950_598_656u64,
            "huge_pages": 50_911u64,
            "same_pages": 25_835u64,
            "compressor": "zstd"
        }),
    );
    let mut history = DashHistory::default();
    let sample_t0 = crate::monitor::observations::parse_zram_cpu_stat(
        "zram0",
        "10000 0 80000 100 20000 0 160000 200 0 280 300 0 0 0 0 0 0",
        12,
    )
    .expect("valid sysfs stat");
    assert!(crate::monitor::observations::parse_zram_cpu_stat("zram0", "bad line", 12).is_none());
    assert!(
        crate::monitor::observations::parse_zram_cpu_stat("zram0", "1 2 3 4 5 6 7 8 9 10 11", 0)
            .is_none()
    );
    let mut obs_t0 = observation.clone();
    obs_t0.epoch_ms = 10_000;
    obs_t0.zram_cpu = Some(sample_t0);
    history.push_observation(&obs_t0);

    // Second frame +1,000 ms later: +120 ms read CPU + 240 ms write CPU = 360 ms / 1,000 ms
    // = 36.0% of 1 core = 3.0% of a 12-CPU host.
    let sample_t1 = crate::monitor::observations::parse_zram_cpu_stat(
        "zram0",
        "20000 0 160000 220 30000 0 240000 440 0 600 660 0 0 0 0 0 0",
        12,
    )
    .expect("valid sysfs stat t1");
    observation.epoch_ms = 11_000;
    observation.zram_cpu = Some(sample_t1.clone());
    history.push_observation(&observation);
    let rate = history
        .last_zram_cpu_rate
        .expect("computed live ZRAM CPU rate");
    assert!((rate.host_cpu_pct - 3.0).abs() < 0.01, "{rate:?}");
    assert!((rate.core_cpu_pct - 36.0).abs() < 0.01, "{rate:?}");
    assert!(rate.read_avg_us.is_some());
    assert!(rate.write_avg_us.is_some());
    use crate::monitor::render::average_io_us;
    assert_eq!(average_io_us(1, 4), Some(250.0));
    assert_eq!(average_io_us(0, 4), None);
    assert_eq!(average_io_us(1, 0), None);

    // Sub-millisecond tick refusal: I/Os with 0 ms elapsed ticks must NOT fabricate `0.0µs/op`.
    let sub_ms = crate::monitor::observations::parse_zram_cpu_stat(
        "zram0",
        "20003 0 160024 220 30000 0 240000 440 0 600 660 0 0 0 0 0 0",
        12,
    )
    .expect("valid sub-ms stat");
    let sub_ms_rate =
        crate::monitor::render::compute_zram_cpu_rate(11_000, &sample_t1, 12_000, &sub_ms)
            .expect("sub-ms rate");
    assert_eq!(
        sub_ms_rate.read_avg_us, None,
        "0 ms tick delta must never claim 0.0µs/op latency"
    );
    assert_eq!(sub_ms_rate.write_avg_us, None);

    // Refusal: counter reset / non-advancing timestamp never fabricates CPU%.
    assert!(
        crate::monitor::render::compute_zram_cpu_rate(11_000, &sample_t1, 11_000, &sample_t1)
            .is_none()
    );

    let render_for = |obs: &Observation, lang: Language, width: u16, hist: &DashHistory| {
        let mut terminal = Terminal::new(TestBackend::new(width, 38)).expect("terminal");
        terminal
            .draw(|frame| draw(frame, obs, hist, &metadata(), lang, Screen::Main))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };

    let en = render_for(&observation, Language::En, 130, &history);
    assert!(
        en.contains("ZRAM & CASCADE ENGINE (NO GPU VRAM CACHE)"),
        "{en}"
    );
    assert!(en.contains("│ Mode: OFF"), "{en}");
    assert!(en.contains("3.43:1"), "{en}");
    assert!(en.contains("zstd"), "{en}");
    assert!(en.contains("│ ZRAM CPU"), "{en}");
    assert!(en.contains("3.0%"), "{en}");
    assert!(en.contains("36.0% 1c"), "{en}");
    assert!(en.contains("50911"), "{en}");
    assert!(en.contains("swapoff-first"), "{en}");
    assert!(en.contains("standalone ZRAM (VRAM cache off)"), "{en}");
    assert!(!en.contains("ORIGIN CACHE (VRAM)"), "{en}");

    // On a standard 120-column terminal, idle ZRAM CPU renders cleanly without
    // flat `▁▁▁▁▁▁`, without fabricated `0.0µs/op`, and without orphan wraps.
    let mut idle_history = history.clone();
    idle_history.last_zram_cpu_rate = Some(sub_ms_rate);
    let idle_120 = render_for(&observation, Language::En, 120, &idle_history);
    assert!(
        idle_120.contains("│ ZRAM CPU  idle (0.0% host)"),
        "{idle_120}"
    );
    assert!(!idle_120.contains("0.0µs/op"), "{idle_120}");
    assert!(!idle_120.contains("▁▁▁▁▁▁"), "{idle_120}");
    assert!(!idle_120.contains("│saved)"), "{idle_120}");
    assert!(!idle_120.contains("│MiB/s"), "{idle_120}");

    let pt = render_for(&observation, Language::PtBr, 130, &history);
    assert!(
        pt.contains("ZRAM E MOTOR DA CASCATA (SEM CACHE VRAM)"),
        "{pt}"
    );
    assert!(pt.contains("3,43:1"), "{pt}");
    assert!(pt.contains("3,0%"), "{pt}");
    assert!(pt.contains("economizados"), "{pt}");
    assert!(pt.contains("CAMADAS CASCATA"), "{pt}");

    // Refusal: when GPU VRAM cache IS active, ORIGIN CACHE (VRAM) stays intact.
    let active_obs = active_cache_observation();
    let active_rendered = render_for(&active_obs, Language::En, 130, &history);
    assert!(
        active_rendered.contains("ORIGIN CACHE (VRAM)"),
        "{active_rendered}"
    );
    assert!(
        !active_rendered.contains("ZRAM & CASCADE ENGINE"),
        "{active_rendered}"
    );

    // Regression (Screenshot_209): when daemon stops cleanly into standalone ZRAM after
    // prior active cache samples exist in `DashHistory`, return immediately to ZRAM & CASCADE ENGINE
    // instead of keeping a stale `ORIGIN CACHE (VRAM)` panel full of `not measured`.
    let mut prior_active_history = history.clone();
    prior_active_history.cache_hit_rate.push_back(88);
    prior_active_history.cache_origin_reads.push_back(48);
    let mut stopped_zram_obs = observation.clone();
    stopped_zram_obs
        .status
        .insert("daemon".into(), json!({"alive": false, "pid": null}));
    stopped_zram_obs
        .status
        .insert("origin_state".into(), json!("OFF"));
    stopped_zram_obs.status.insert(
        "tiers".into(),
        json!({
            "zram": {"present": true, "prio": 100, "size_kib": 10_485_756u64, "used_kib": 6_400_000u64},
            "vram": {"present": false, "prio": null, "size_kib": null, "used_kib": null},
            "disk": {"present": true, "prio": -2, "size_kib": 8_388_608u64, "used_kib": 270_000u64}
        }),
    );
    stopped_zram_obs
        .status
        .insert("activation".into(), json!({"active": false}));
    let render_stopped =
        |obs: &Observation| render_for(obs, Language::En, 130, &prior_active_history);
    let stopped_rendered = render_stopped(&stopped_zram_obs);
    assert!(
        stopped_rendered.contains("ZRAM & CASCADE ENGINE (NO GPU VRAM CACHE)"),
        "{stopped_rendered}"
    );
    assert!(
        !stopped_rendered.contains("ORIGIN CACHE (VRAM)"),
        "{stopped_rendered}"
    );
    stopped_zram_obs
        .status
        .insert("activation".into(), json!({"active": true}));
    assert!(render_stopped(&stopped_zram_obs).contains("ORIGIN CACHE (VRAM)"));
}

#[test]
fn dashboard_shows_only_measured_pooled_cache_status() {
    let mut observation = active_cache_observation();
    observation
        .status
        .insert("cache_state".into(), json!("UNAVAILABLE"));
    let render = |observation: &Observation, language| {
        let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    observation,
                    &DashHistory::default(),
                    &metadata(),
                    language,
                    Screen::Main,
                )
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(120)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };

    let without_pool = render(&observation, Language::En);
    assert!(!without_pool.contains("VRAM pool:"));
    let mut record = json!({
        "configured_profile": "pooled", "effective_mode": "pooled_active",
        "epoch": 8, "hits": 0
    });
    observation
        .status
        .insert("pooled_cache".into(), record.clone());
    let active = render(&observation, Language::En);
    assert!(
        active.contains("VRAM pool: ACTIVE · epoch 8 · hits 0"),
        "{active}"
    );
    assert!(
        active.contains("Independent GPU cache: UNAVAILABLE"),
        "{active}"
    );

    observation
        .status
        .insert("cache_state".into(), json!("ACTIVE"));
    let both = render(&observation, Language::En);
    assert!(
        both.contains("VRAM pool: ACTIVE · epoch 8 · hits 0"),
        "{both}"
    );
    assert!(both.contains("Independent GPU cache: ACTIVE"), "{both}");

    let mut refresh_failed = observation.clone();
    crate::monitor::mark_observation_refresh_failed(
        &mut refresh_failed,
        std::time::Duration::from_secs(1),
    );
    assert!(!render(&refresh_failed, Language::En).contains("VRAM pool:"));

    observation.sample_age_ms = crate::cascade::CONTROL_STATUS_MAX_AGE_MS + 1;
    assert!(!render(&observation, Language::En).contains("VRAM pool:"));
    observation.sample_age_ms = 0;
    record["epoch"] = json!(0);
    observation
        .status
        .insert("pooled_cache".into(), record.clone());
    assert!(!render(&observation, Language::En).contains("VRAM pool:"));

    record["effective_mode"] = json!("pooled_origin_only");
    record.as_object_mut().unwrap().remove("hits");
    observation.status.insert("pooled_cache".into(), record);
    let origin_only = render(&observation, Language::PtBr);
    let language = Language::PtBr;
    let labels = text(language);
    let expected = format!(
        "{}: {} · {} 0 · {} {}",
        dashboard_phrase(language, DashboardPhrase::PooledCacheLabel),
        dashboard_phrase(language, DashboardPhrase::PooledOriginOnly),
        dashboard_phrase(language, DashboardPhrase::PooledEpoch),
        labels.hits,
        labels.not_measured
    );
    assert!(origin_only.contains(&expected), "{origin_only}");
}

#[test]
fn ready_codec_uses_the_reported_backend_or_stays_generic() {
    let mut obs = wddm_observation();
    obs.status.get_mut("gpu_cache").unwrap()["sampled_at_unix_ms"] = json!(obs.epoch_ms);
    obs.status.insert("cache_state".into(), json!("ACTIVE"));
    obs.status.get_mut("gpu_cache").unwrap()["codec"] = json!({
        "capability": "available", "state": "ready", "refusal_reason": null
    });
    for (backend, expected) in [
        ("d3d12", "GPU D3D12 LZ4"),
        ("cuda", "GPU CUDA/PTX LZ4"),
        ("vulkan", "GPU Vulkan LZ4"),
        ("other", "GPU LZ4"),
    ] {
        obs.gpu.as_mut().unwrap().adapter.backend = backend.into();
        for language in [Language::En, Language::PtBr] {
            let line = codec_line(&cache_snapshot(&obs), language);
            assert!(line.contains(expected), "{line}");
            assert_eq!(line.contains("CUDA"), backend == "cuda");
        }
    }
    obs.gpu = None;
    assert!(codec_line(&cache_snapshot(&obs), Language::En).contains("GPU LZ4"));
    let rows = crate::monitor::gpu_activity::stabilized_process_rows(
        &obs,
        None,
        &DashHistory::default(),
        Language::En,
    );
    assert!(rows.iter().any(|row| row.contains("RamShared GPU worker")));
}
