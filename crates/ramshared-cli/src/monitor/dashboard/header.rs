//! Main dashboard health, swap, cache and telemetry status.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use super::super::classify::observation_sample_is_stale;
use super::super::i18n::{
    DashboardPhrase, Language, dashboard_phrase, pressure_class, pressure_label, reason_label,
    status_label, text,
};
use super::super::model::{MemoryScope, Observation};
use super::super::render::{DashboardMetadata, format_uptime_seconds};
use super::gpu_status::{GpuPanelDelay, gpu_panel_delay, is_standalone_zram_daemon_off};
use super::lifecycle::{classify_lifecycle, header_verdict};
use super::{GIB, KIB, cache_snapshot, pick};

pub(super) fn draw_header(
    frame: &mut Frame<'_>,
    area: Rect,
    observation: &Observation,
    metadata: &DashboardMetadata,
    language: Language,
) {
    let text = text(language);
    let cache = cache_snapshot(observation);
    let overall_raw = observation.string("overall_state");
    let overall = if overall_raw.is_empty() {
        "UNKNOWN".to_string()
    } else if overall_raw == "GUARDED" {
        "DEGRADED".to_string()
    } else {
        overall_raw.to_string()
    };
    let overall_label = status_label(language, &overall);
    let gpu_delay = gpu_panel_delay(observation);
    let stale_sample = observation_sample_is_stale(observation);
    let standalone_zram =
        gpu_delay.is_none() && !stale_sample && is_standalone_zram_daemon_off(observation);
    let cause = match gpu_delay {
        Some(GpuPanelDelay::Telemetry) => Some(
            pick(
                language,
                "GPU telemetry delayed",
                "telemetria da GPU atrasada",
            )
            .to_string(),
        ),
        Some(GpuPanelDelay::CacheWorker) => Some(
            pick(
                language,
                "GPU cache unavailable",
                "cache da GPU indisponível",
            )
            .to_string(),
        ),
        None if stale_sample => Some(text.stale.to_string()),
        None => {
            degraded_cause(observation, language).or_else(|| blocked_cause(observation, language))
        }
    };
    let lifecycle_verdict = header_verdict(
        observation,
        classify_lifecycle(observation, metadata),
        language,
    );
    let hardware = observation.string("hardware_health");
    let refused = hardware.starts_with("refused_");
    let (overall_label, cause) = match lifecycle_verdict {
        _ if refused => (
            pick(language, "BLOCKED", "BLOQUEADO").into(),
            Some(format!(
                "{} ({hardware})",
                pick(
                    language,
                    "tier activation refused",
                    "ativação do tier recusada"
                )
            )),
        ),
        Some((word, why, _)) => (word.to_string(), Some(why.to_string())),
        None if standalone_zram => (
            pick(language, "STANDBY", "EM ESPERA").to_string(),
            Some(
                pick(
                    language,
                    "standalone ZRAM (daemon off)",
                    "ZRAM autônomo (daemon parado)",
                )
                .to_string(),
            ),
        ),
        None => (overall_label, cause),
    };
    let cause = cause.map(|cause| format!(" — {cause}")).unwrap_or_default();
    let swap = status_label(language, observation.string("protection_state"));
    let swap_segment = if standalone_zram {
        format!(
            "Swap: {}",
            pick(language, "ZRAM (standalone)", "ZRAM (autônomo)")
        )
    } else {
        format!(
            "{}: {swap}",
            pick(language, "RamShared swap", "Swap RamShared")
        )
    };
    let origin = status_label(language, observation.string("origin_state"));
    let cache_label = match cache.state.as_str() {
        "ACTIVE" => {
            let hit = cache
                .hit_label()
                .unwrap_or_else(|| text.not_measured.to_string());
            format!("{} · {} {hit}", text.active, text.hits)
        }
        "OFF" => {
            let reason = cache
                .reason
                .as_deref()
                .map(|reason| reason_label(language, reason))
                .map(|reason| format!(" — {reason}"))
                .unwrap_or_default();
            format!("{}{reason}", text.off)
        }
        state => status_label(language, state),
    };
    let uptime = observation
        .control_plane
        .uptime_seconds
        .map(format_uptime_seconds)
        .unwrap_or_else(|| text.not_measured.to_string());
    let (pressure, pressure_color) = if observation.control_plane.memory_psi_available {
        let class = pressure_class(observation.control_plane.memory_psi_full_avg10);
        let color = match class {
            _ if stale_sample => Color::DarkGray,
            "LOW" => Color::Green,
            "ATTENTION" | "GUARDED" => Color::Yellow,
            "CRITICAL" | "EMERGENCY" => Color::Red,
            _ => Color::DarkGray,
        };
        (pressure_label(language, class), color)
    } else {
        (text.unavailable, Color::DarkGray)
    };
    let title = if metadata.version_line.trim().is_empty() {
        format!("RamShared {}", env!("CARGO_PKG_VERSION"))
    } else {
        metadata.version_line.clone()
    };
    let pressure_name = match observation.memory_scope {
        MemoryScope::LinuxHost => text.pressure,
        MemoryScope::Wsl | MemoryScope::Wsl2 => pick(language, "Guest pressure", "Pressão guest"),
    };
    let right_header = format!("{} {uptime}", text.host_up);
    let counter = |name| observation.value(name).and_then(|value| value.as_u64());
    let (faults, incident) = match (
        counter("live_fault_window_ms"),
        counter("live_mce_kill_count"),
        counter("live_swap_error_count"),
    ) {
        (Some(ms), Some(kills), Some(errors)) => (
            format!(
                "   {} {}s · MCE {kills} · swap I/O {errors}",
                pick(language, "Observed", "Observado"),
                ms / 1000
            ),
            kills > 0 || errors > 0,
        ),
        _ => (String::new(), false),
    };
    let inner_width = usize::from(area.width.saturating_sub(2));
    let header_gap = inner_width
        .saturating_sub(title.chars().count() + right_header.chars().count())
        .max(2);
    let color = match overall.as_str() {
        _ if refused || incident => Color::Red,
        _ if lifecycle_verdict.is_some() => lifecycle_verdict.map_or(Color::Red, |(_, _, c)| c),
        _ if standalone_zram => Color::Yellow,
        "HEALTHY" if !stale_sample => Color::Green,
        "HEALTHY" | "DEGRADED" | "UNKNOWN" => Color::Yellow,
        "BLOCKED" if gpu_delay.is_some() && !stale_sample => Color::Yellow,
        _ => Color::Red,
    };
    let lines = vec![
        Line::from(format!("{title}{}{right_header}", " ".repeat(header_gap))),
        Line::from(format!(
            "{}: {overall_label}{cause}   {swap_segment}   {}: {cache_label}",
            text.overall,
            if cache.pooled.is_some() {
                dashboard_phrase(language, DashboardPhrase::IndependentGpuCacheLabel)
            } else {
                text.cache_gpu
            }
        ))
        .style(Style::default().fg(color)),
        Line::from(vec![
            Span::raw(format!("{}: {origin}   {pressure_name}: ", text.origin)),
            Span::styled(pressure, Style::default().fg(pressure_color)),
            Span::raw(" [p]"),
            Span::styled(
                faults,
                Style::default().fg(if incident { Color::Red } else { Color::Gray }),
            ),
        ]),
    ];
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(color))
                .title("RamShared"),
        ),
        area,
    );
}

pub(super) fn degraded_cause(observation: &Observation, language: Language) -> Option<String> {
    let overall = observation.string("overall_state");
    if !overall.eq_ignore_ascii_case("GUARDED") && !overall.eq_ignore_ascii_case("DEGRADED") {
        return None;
    }
    let text = text(language);
    let full = observation.control_plane.memory_psi_full_avg10;
    let mem = &observation.mem;
    if let (Some(total), Some(available)) = (
        mem.total_kib.and_then(|value| value.checked_mul(KIB)),
        mem.available_kib.and_then(|value| value.checked_mul(KIB)),
    ) {
        let reserve = crate::supervisor::memory_policy::control_reserve_bytes(total);
        let recovery =
            reserve.saturating_add(crate::supervisor::memory_policy::RECOVERY_MARGIN_BYTES);
        if available < reserve {
            return Some(format!(
                "{} ({}/{} GiB)",
                text.reserve,
                language.number(format!("{:.2}", available as f64 / GIB as f64)),
                language.number(format!("{:.2}", reserve as f64 / GIB as f64))
            ));
        }
        if available < recovery {
            return Some(format!(
                "{} ({}/{} GiB)",
                text.recovery,
                language.number(format!("{:.2}", available as f64 / GIB as f64)),
                language.number(format!("{:.2}", recovery as f64 / GIB as f64))
            ));
        }
    }
    if observation.control_plane.memory_psi_available
        && full >= crate::supervisor::memory_policy::GUARDED_PSI_FULL_AVG10_PERCENT
    {
        return Some(format!("PSI full {:.2}%", full));
    }
    // A guarded control plane with no measured pressure is not evidence of a
    // reserve shortage. This used to fall back to "control reserve" for every
    // GUARDED verdict, which turned a fail-closed boot (no daemon, or the
    // supervisor's recovery window) into a false memory-pressure claim.
    None
}

pub(super) fn blocked_cause(observation: &Observation, language: Language) -> Option<String> {
    if !observation
        .string("overall_state")
        .eq_ignore_ascii_case("BLOCKED")
    {
        return None;
    }
    if observation.bool_value("ghost") == Some(true) {
        return Some(pick(language, "ghost swap detected", "swap fantasma detectado").to_string());
    }
    if observation
        .value("order_ok")
        .and_then(serde_json::Value::as_bool)
        == Some(false)
    {
        return Some(
            pick(
                language,
                "swap priority order",
                "ordem de prioridade de swap",
            )
            .to_string(),
        );
    }
    if let Some(first_reason) = observation
        .value("reasons")
        .and_then(serde_json::Value::as_array)
        .and_then(|reasons| {
            reasons
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::trim)
                .find(|reason| !reason.is_empty())
        })
    {
        return Some(reason_label(language, first_reason));
    }
    if observation.daemon_alive() == Some(false) {
        return Some(pick(language, "daemon off", "daemon parado").to_string());
    }
    if observation
        .string("guardian_state")
        .eq_ignore_ascii_case("BLOCKED")
    {
        return Some(pick(language, "guardian blocked", "guardião bloqueado").to_string());
    }
    None
}
