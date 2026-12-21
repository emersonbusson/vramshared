// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/dashboard/tests.rs
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use super::*;
use crate::monitor::model::{
    CgroupMemoryObservation, ControlPlaneObservation, HyperVBalloonObservation, MemoryObservation,
    MemoryScope, ProcessMemoryTotals, TierDeviceNames,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Map, json};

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
///
/// The hit rate divides by the total of the hits and the origin reads. The
/// guard was written as `then_some`, which evaluates its argument
/// eagerly, so the division ran before the guard and the dashboard
/// panicked with "attempt to divide by zero" the moment the cache was
/// empty — which is exactly the state a fresh or drained cache has.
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
///
/// The live post-reboot console showed `Overall: DEGRADED — control
/// reserve` while `MemAvailable` was ~11 GiB against a 4 GiB reserve. The
/// cause fell through to `control reserve` whenever no measured threshold
/// matched, so a fail-closed GUARDED verdict (no daemon, or the
/// supervisor's recovery window) was reported as a shortage it never
/// measured.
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
    })).expect("status fixture");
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

/// The cache capacity lives under the status document's `capacity`
/// object. The dashboard must render those measured figures, not the
/// legacy top-level names the observation does not carry.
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
/// Only an absent key uses the compatibility fallback.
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

fn metadata() -> DashboardMetadata {
    DashboardMetadata {
        version_line: "RamShared test".to_string(),
        running_line: String::new(),
        install_lines: Vec::new(),
        restart_executable: None,
        runtime_notice: None,
        update_notice: None,
        release_installed: true,
        detected_gpu: None,
    }
}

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

    // 1. Live non-zero reading renders both EN and PT-BR with bar + mem%.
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

    // Render full main screen at 120x36 to ensure no clipping or fallback text.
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
        .content()
        .chunks(120)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(frame_text.contains("13% · mem 2%"), "{frame_text}");
    assert!(frame_text.contains("NVML busy kernels"), "{frame_text}");
    assert!(
        !frame_text.contains("GPU busy: not measured"),
        "{frame_text}"
    );

    // 2. Measured 0% renders an explicit 0%, never "not measured".
    observation.status.insert(
        "gpu_utilization".to_string(),
        json!({
            "schema_version": 1,
            "gpu_pct": 0,
            "memory_pct": 0,
            "sampled_at_unix_ms": 49_500
        }),
    );
    let idle = gpu_busy_line(&observation, Language::En, 58);
    assert!(idle.contains("0% · mem 0%"), "{idle}");

    // 3. Aged or refresh-failed reading renders stale without inventing 0%.
    observation.status.insert(
        "gpu_utilization".to_string(),
        json!({
            "schema_version": 1,
            "gpu_pct": 42,
            "memory_pct": 9,
            "sampled_at_unix_ms": 1_000
        }),
    );
    let aged = gpu_busy_line(&observation, Language::En, 58);
    assert_eq!(aged, " GPU busy: stale");
    let aged_pt = gpu_busy_line(&observation, Language::PtBr, 58);
    assert_eq!(
        aged_pt,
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
    assert_eq!(
        gpu_busy_line(&observation, Language::En, 58),
        " GPU busy: stale"
    );
    observation.errors.clear();

    // 4. Absent, null, or malformed samples render "not measured".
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
fn zram_ratio_line_separates_zero_resident_from_unmeasured() {
    let mut observation = active_cache_observation();

    // Legitimate: spilled zero-resident ZRAM (all data written back to origin)
    // renders `zram 0 B` in both locales.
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

    // Legitimate: resident compressed payload computes exact ratio excluding backed bytes.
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

    // Missing or malformed zram_compression keeps the localized fallback.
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
    // = 36.0% of 1 core = 3.0% of a 12-CPU host!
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
    // Refusal: counter reset / non-advancing timestamp never fabricates CPU%.
    assert!(
        crate::monitor::render::compute_zram_cpu_rate(11_000, &sample_t1, 11_000, &sample_t1)
            .is_none()
    );

    let render_for = |lang: Language| {
        let mut terminal = Terminal::new(TestBackend::new(130, 38)).expect("terminal");
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &observation,
                    &history,
                    &metadata(),
                    lang,
                    Screen::Main,
                )
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(130)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };

    // Legitimate (EN & PT-BR): replaces empty `ORIGIN CACHE (VRAM)` `not measured`
    // grid with detailed live ZRAM savings, ZRAM CPU%, anatomy, tiers, and RamShared guards.
    let en = render_for(Language::En);
    assert!(
        en.contains("ZRAM & CASCADE ENGINE (NO GPU VRAM CACHE)"),
        "{en}"
    );
    assert!(en.contains("3.43:1"), "{en}");
    assert!(en.contains("zstd"), "{en}");
    assert!(en.contains("ZRAM CPU"), "{en}");
    assert!(en.contains("3.0%"), "{en}");
    assert!(en.contains("36.0% 1c"), "{en}");
    assert!(en.contains("50911"), "{en}");
    assert!(en.contains("swapoff-first"), "{en}");
    assert!(!en.contains("ORIGIN CACHE (VRAM)"), "{en}");

    let pt = render_for(Language::PtBr);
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
    let mut terminal = Terminal::new(TestBackend::new(130, 38)).expect("terminal");
    terminal
        .draw(|frame| {
            draw(
                frame,
                &active_obs,
                &history,
                &metadata(),
                Language::En,
                Screen::Main,
            )
        })
        .expect("draw");
    let active_rendered = terminal
        .backend()
        .buffer()
        .content()
        .chunks(130)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        active_rendered.contains("ORIGIN CACHE (VRAM)"),
        "{active_rendered}"
    );
    assert!(
        !active_rendered.contains("ZRAM & CASCADE ENGINE"),
        "{active_rendered}"
    );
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
fn dashboard_header_uses_installed_release_version_and_gpu_panel_shows_detected_adapter() {
    use super::super::render::format_dashboard_version_line;
    use super::gpu_status::DetectedGpuSummary;
    use crate::readiness::d3d12_probe::{D3d12Observation, ObservedAdapterKind};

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

    let draw_screen = |o: &Observation, m: &DashboardMetadata, lang: Language| {
        let mut terminal = Terminal::new(TestBackend::new(148, 36)).unwrap();
        terminal
            .draw(|frame| draw(frame, o, &DashHistory::default(), m, lang, Screen::Main))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };

    let rendered_en = draw_screen(&obs, &meta, Language::En);
    assert!(rendered_en.contains("RamShared CLI v1.0.9-rc.3 · 148ddc46 (clean)"));
    assert!(rendered_en.contains("Adapter: AMD Radeon(TM) Graphics"));
    assert!(rendered_en.contains("Mode: integrated-uma · 2.0 GiB carve-out · 0 B admitted"));
    assert!(rendered_en.contains("Worker VRAM budget: not measured"));

    let rendered_pt = draw_screen(&obs, &meta, Language::PtBr);
    assert!(rendered_pt.contains("Adaptador: AMD Radeon(TM) Graphics"));
    assert!(rendered_pt.contains("Modo: UMA integrada · 2,0 GiB carve-out · 0 B admitido"));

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

    // Calm STANDBY panel also surfaces the detected adapter.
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
    let calm_en = draw_screen(&standby, &meta, Language::En);
    assert!(calm_en.contains("Adapter: AMD Radeon(TM) Graphics"));
}
