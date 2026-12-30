// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/dashboard/views.rs
//! Secondary dashboard screens: pressure, technical details, and glossary views.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

use super::super::i18n::{
    DashboardPhrase, Language, dashboard_phrase, pressure_class, pressure_label, status_label, text,
};
use super::super::model::{MemoryScope, Observation};
use super::super::render::DashHistory;
use super::{
    cache_snapshot, codec_line, control_plane_line, fmt_bytes, fmt_rate, host_memory_snapshot,
    sparkline,
};

pub(super) fn draw_pressure(
    frame: &mut Frame<'_>,
    observation: &Observation,
    history: &DashHistory,
    metadata: &super::DashboardMetadata,
    language: Language,
) {
    let text = text(language);
    let cp = &observation.control_plane;
    let class = if cp.memory_psi_available {
        pressure_label(language, pressure_class(cp.memory_psi_full_avg10))
    } else {
        text.unavailable
    };
    let psi = |value: f64| {
        if cp.memory_psi_available {
            format!("{}%", language.number(format!("{value:.2}")))
        } else {
            text.unavailable.to_string()
        }
    };
    let scope = match observation.memory_scope {
        MemoryScope::LinuxHost => super::pick(language, "LINUX HOST (PSI)", "HOST LINUX (PSI)"),
        MemoryScope::Wsl => "GUEST WSL (PSI)",
        MemoryScope::Wsl2 => text.guest_psi,
    };
    let rate = |value: Option<u64>| {
        value.map_or_else(|| text.not_measured.to_owned(), |n| format!("{n}/s"))
    };
    let kills = observation
        .cgroup_memory
        .events
        .as_ref()
        .and_then(|events| events.oom_kill)
        .map_or_else(|| text.not_measured.to_owned(), |value| value.to_string());
    let mut lines = vec![
        Line::from(format!("{scope} — {class}")),
        Line::from(format!(
            " full  {}   some  {}",
            psi(cp.memory_psi_full_avg10),
            psi(cp.memory_psi_some_avg10)
        )),
        Line::from(format!(
            " avg10 {} · avg60 {} · avg300 {}",
            psi(cp.memory_psi_full_avg10),
            psi(cp.memory_psi_full_avg60),
            psi(cp.memory_psi_full_avg300)
        )),
        Line::from(text.thresholds),
        Line::from(format!(
            " {} ({})  {}",
            text.pressure,
            dashboard_phrase(language, DashboardPhrase::RecentSamplesPct),
            sparkline(
                &history.pressure_full,
                100,
                usize::from(frame.area().width)
                    .saturating_sub(36)
                    .clamp(1, 48)
            )
        )),
        Line::from(text.memory_limits),
        Line::from(format!(
            "{} {} · {} {}",
            super::pick(language, "Major faults", "Falhas maiores"),
            rate(cp.pgmajfault_per_sec),
            super::pick(
                language,
                "Anonymous refaults",
                "Retornos de páginas anônimas"
            ),
            rate(cp.workingset_refault_anon_per_sec),
        )),
        Line::from(format!("{}: {kills}", text.cgroup_kills)),
        Line::from(""),
    ];
    let live_vm = metadata
        .host_wddm_gpu
        .as_ref()
        .filter(|s| s.is_fresh_at(std::time::Instant::now()))
        .and_then(|s| s.vmmem_bytes);
    let host = host_memory_snapshot(observation);
    let host_lines = if observation.memory_scope == MemoryScope::LinuxHost {
        Vec::new()
    } else if let Some(host) = host
        .as_ref()
        .filter(|sample| sample.age_ms(observation).is_some_and(|age| age <= 15_000))
    {
        vec![
            Line::from(format!(
                " {}: {} / {} · {} {} · vmmemWSL {}",
                text.host_windows,
                fmt_bytes(host.available_bytes, language),
                fmt_bytes(host.total_bytes, language),
                super::pick(language, "commit free", "commit livre"),
                host.commit_headroom_bytes()
                    .map(|bytes| fmt_bytes(bytes, language))
                    .unwrap_or_else(|| text.not_measured.to_string()),
                host.vmmem_wsl_working_set_bytes
                    .or(live_vm)
                    .map(|bytes| fmt_bytes(bytes, language))
                    .unwrap_or_else(|| text.not_measured.to_string()),
            )),
            Line::from(dashboard_phrase(
                language,
                DashboardPhrase::HostMemoryVsPsiNote,
            )),
            Line::from(""),
        ]
    } else {
        let state = if host.is_some() {
            text.stale
        } else {
            text.not_measured
        };
        let vm = live_vm
            .map(|bytes| format!(" · vmmemWSL {}", fmt_bytes(bytes, language)))
            .unwrap_or_default();
        vec![
            Line::from(format!("{} — {state}{vm}", text.host_windows)),
            Line::from(dashboard_phrase(
                language,
                DashboardPhrase::HostTelemetryAbsent,
            )),
            Line::from(""),
        ]
    };
    lines.extend(host_lines);
    let group = super::pick(
        language,
        "RamShared Docker group",
        "Grupo Docker do RamShared",
    );
    let tasks = match cp.docker_slice_populated {
        Some(true) => super::pick(language, "has tasks", "com tarefas"),
        Some(false) => super::pick(language, "no tasks", "sem tarefas"),
        None => text.not_measured,
    };
    let memory = cp
        .docker_memory_current_bytes
        .map(|bytes| format!(" · {}", fmt_bytes(bytes, language)))
        .unwrap_or_default();
    let supervisor = observation
        .value("control_state")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map_or_else(
            || text.not_measured.to_owned(),
            |value| status_label(language, value),
        );
    lines.extend([
        Line::from(format!("{group}: {tasks}{memory}")),
        Line::from(format!("{}: {supervisor}", text.supervisor)),
        Line::from(control_plane_line(observation, language)),
        Line::from(dashboard_phrase(
            language,
            DashboardPhrase::DegradedVerdictNote,
        )),
        Line::from(""),
    ]);
    lines.extend(text.pressure_help.iter().map(|line| Line::from(*line)));
    frame.render_widget(
        Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(text.pressure_page),
            )
            .wrap(Wrap { trim: true }),
        frame.area(),
    );
    frame.render_widget(
        Paragraph::new(format!(
            " [l] {}   [Esc] {}",
            text.switch_language, text.back
        )),
        Rect {
            x: frame.area().x,
            y: frame.area().bottom().saturating_sub(1),
            width: frame.area().width,
            height: 1,
        },
    );
}

pub(super) fn draw_details(
    frame: &mut Frame<'_>,
    observation: &Observation,
    _history: &DashHistory,
    language: Language,
) {
    let text = text(language);
    let cache = cache_snapshot(observation);
    let worker_bytes = |value| {
        cache
            .codec
            .as_ref()
            .map(|_| fmt_bytes(value, language))
            .unwrap_or_else(|| text.not_measured.to_string())
    };
    let counters = cache
        .codec
        .as_ref()
        .map(|s| {
            format!(
                "{} / {} / {}",
                s.codec_integrity_errors, s.codec_decode_errors, s.codec_timeouts
            )
        })
        .unwrap_or_else(|| text.not_measured.to_string());
    let target = cache
        .target_bytes
        .map(|bytes| fmt_bytes(bytes, language))
        .unwrap_or_else(|| text.not_measured.to_string());
    let held = cache
        .held_bytes
        .map(|bytes| fmt_bytes(bytes, language))
        .unwrap_or_else(|| text.not_measured.to_string());
    let fill = cache
        .fill_label()
        .unwrap_or_else(|| text.not_measured.to_string());
    let lines = vec![
        Line::from(text.cache_origin),
        Line::from(format!(
            " {}: {}",
            text.state,
            status_label(language, &cache.state)
        )),
        Line::from(format!(" {}: {target}", text.target)),
        Line::from(format!(" {}: {held} ({fill})", text.occupancy)),
        Line::from(format!(
            " {}: {} · {}: {} · workspace: {}",
            text.physical,
            worker_bytes(cache.physical_used()),
            text.logical,
            held,
            worker_bytes(cache.workspace_bytes)
        )),
        Line::from(format!(
            " {}: {}   {}: {}",
            text.hits,
            cache
                .hits
                .map(|value| value.to_string())
                .unwrap_or_else(|| text.not_measured.to_string()),
            text.origin_reads,
            cache
                .fallback
                .map(|value| value.to_string())
                .unwrap_or_else(|| text.not_measured.to_string())
        )),
        Line::from(codec_line(&cache, language)),
        Line::from(""),
        Line::from(format!("{}:", text.capacity)),
        Line::from(format!(
            " {}: {} · {}: {}",
            text.physical,
            target,
            super::pick(language, "estimated logical cache", "cache lógico estimado"),
            cache
                .logical_target()
                .map(|bytes| fmt_bytes(bytes, language))
                .unwrap_or_else(|| text.not_measured.to_string())
        )),
        Line::from(format!(
            " {}: {} · {}: {} · {}",
            text.logical_capacity,
            cache
                .logical_capacity_bytes
                .map(|bytes| fmt_bytes(bytes, language))
                .unwrap_or_else(|| text.not_measured.to_string()),
            dashboard_phrase(language, DashboardPhrase::CompressedBytesLabel),
            worker_bytes(cache.compressed_payload_bytes),
            text.no_spill,
        )),
        Line::from(format!(
            " {}: {} = {counters}",
            text.counters,
            dashboard_phrase(language, DashboardPhrase::CountersSummary)
        )),
        Line::from(format!(
            " {}: {}",
            text.served,
            cache
                .served_bytes
                .map(|bytes| fmt_bytes(bytes, language))
                .unwrap_or_else(|| text.not_measured.to_string())
        )),
        Line::from(dashboard_phrase(language, DashboardPhrase::RestartPlanHint)),
        Line::from(format!(
            " {}: {}: {} │ {}: {} MiB/s",
            dashboard_phrase(language, DashboardPhrase::RealTimeSpeed),
            dashboard_phrase(language, DashboardPhrase::ReadLabel),
            language.number(fmt_rate(observation.control_plane.swap_read_mbs)),
            dashboard_phrase(language, DashboardPhrase::WriteLabel),
            language.number(fmt_rate(observation.control_plane.swap_write_mbs))
        )),
        Line::from(format!(
            " {}: {}",
            dashboard_phrase(language, DashboardPhrase::PageFaultsRate),
            super::super::render::format_page_fault_rates(
                observation.control_plane.pgfault_per_sec,
                observation.control_plane.pgmajfault_per_sec
            )
        )),
        Line::from(format!(
            " {}: {} ms",
            dashboard_phrase(language, DashboardPhrase::SampleAge),
            observation.sample_age_ms
        )),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL).title(text.details))
            .wrap(Wrap { trim: true }),
        frame.area(),
    );
    frame.render_widget(
        Paragraph::new(format!(
            " [l] {}   [Esc] {}",
            text.switch_language, text.back
        )),
        Rect {
            x: frame.area().x,
            y: frame.area().bottom().saturating_sub(1),
            width: frame.area().width,
            height: 1,
        },
    );
}

pub(super) fn draw_help(frame: &mut Frame<'_>, language: Language) {
    let text = text(language);
    let mut lines = vec![Line::from(text.glossary.to_uppercase()), Line::from("")];
    lines.extend(text.glossary_text.iter().map(|line| Line::from(*line)));
    lines.push(Line::from(""));
    lines.push(Line::from(text.thresholds));
    lines.push(Line::from(""));
    lines.extend(text.pressure_help.iter().map(|line| Line::from(*line)));
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL).title(text.glossary))
            .wrap(Wrap { trim: true }),
        frame.area(),
    );
    frame.render_widget(
        Paragraph::new(format!(
            " [l] {}   [Esc] {}",
            text.switch_language, text.back
        )),
        Rect {
            x: frame.area().x,
            y: frame.area().bottom().saturating_sub(1),
            width: frame.area().width,
            height: 1,
        },
    );
}
