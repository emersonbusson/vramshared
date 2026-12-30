//! Presentation of GPU-only telemetry faults and read-only detected GPU hardware.

use std::sync::{Once, OnceLock, mpsc};
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use serde_json::Value;

use super::super::classify::observation_sample_is_stale;
use super::super::i18n::Language;
use super::super::model::Observation;
use super::super::render::{make_bar, make_tier_bar, tier_fill_pct};
use super::host_wddm_gpu::HostWddmGpuSample;
use super::{fmt_bytes, pick};
use crate::readiness::d3d12_probe::{self, D3d12Observation, ObservedAdapterKind};
use crate::readiness::probes::Observation as ProbeObservation;

const DETECTED_GPU_PROBE_TIMEOUT: Duration = Duration::from_millis(250);

/// Read-only hardware GPU adapter observed when no cache worker publishes a VRAM budget.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::monitor) struct DetectedGpuSummary {
    pub(in crate::monitor) name: String,
    pub(in crate::monitor) raw_name: String,
    pub(in crate::monitor) kind: ObservedAdapterKind,
    pub(in crate::monitor) dedicated_bytes: u64,
    pub(in crate::monitor) admitted_bytes: u64,
}

impl DetectedGpuSummary {
    #[cfg(test)]
    pub(in crate::monitor) fn from_d3d12(obs: &D3d12Observation) -> Option<Self> {
        Self::from_d3d12_with_cpu(obs, None)
    }

    pub(in crate::monitor) fn from_d3d12_with_cpu(
        obs: &D3d12Observation,
        cpu_model: Option<&str>,
    ) -> Option<Self> {
        if !matches!(
            obs.adapter_kind,
            ObservedAdapterKind::Discrete
                | ObservedAdapterKind::IntegratedUma
                | ObservedAdapterKind::HardwareRender
        ) {
            return None;
        }
        let raw_name = obs
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("GPU")
            .to_string();
        let name = enrich_amd_igpu_name(&raw_name, obs.adapter_kind, cpu_model);
        Some(Self {
            name,
            raw_name,
            kind: obs.adapter_kind,
            dedicated_bytes: obs.dedicated_reported_bytes,
            admitted_bytes: obs.admitted_bytes,
        })
    }
}

/// Parses the first `model name : ...` value from bounded `/proc/cpuinfo` text.
pub(super) fn parse_cpu_model_name(cpuinfo: &str) -> Option<String> {
    for line in cpuinfo.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("model name") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn read_cpu_model_once() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        use std::io::Read;
        static CPU_MODEL: OnceLock<Option<String>> = OnceLock::new();
        CPU_MODEL
            .get_or_init(|| {
                let file = std::fs::File::open("/proc/cpuinfo").ok()?;
                let mut buf = String::new();
                file.take(64 * 1024).read_to_string(&mut buf).ok()?;
                parse_cpu_model_name(&buf)
            })
            .clone()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Resolves the exact AMD integrated Radeon GPU silicon name from a generic
/// Windows DXGI string (`"AMD Radeon(TM) Graphics"`) plus the measured host
/// `/proc/cpuinfo` APU model. Never guesses a Vega/RDNA tier when the APU is
/// unrecognized: appends only the exact measured CPU model or returns raw text.
pub(super) fn enrich_amd_igpu_name(
    raw_name: &str,
    kind: ObservedAdapterKind,
    cpu_model: Option<&str>,
) -> String {
    if kind != ObservedAdapterKind::IntegratedUma {
        return raw_name.to_string();
    }
    let generic_amd = raw_name.eq_ignore_ascii_case("AMD Radeon(TM) Graphics")
        || raw_name.eq_ignore_ascii_case("AMD Radeon Graphics");
    if !generic_amd {
        return raw_name.to_string();
    }
    let Some(cpu) = cpu_model.map(str::trim).filter(|s| !s.is_empty()) else {
        return raw_name.to_string();
    };
    let short_apu = cpu
        .split(" with ")
        .next()
        .unwrap_or(cpu)
        .split(" w/ ")
        .next()
        .unwrap_or(cpu)
        .trim()
        .strip_prefix("AMD ")
        .unwrap_or(cpu)
        .trim();
    if short_apu.is_empty() {
        return raw_name.to_string();
    }
    let upper = short_apu.to_ascii_uppercase();
    let known_gpu = if [
        "5600G", "5600GE", "5600GT", "5600H", "5600HS", "5600U", "5625U", "5500U", "4600G",
        "4600GE", "4600H", "4600U", "4650G",
    ]
    .iter()
    .any(|tok| upper.contains(tok))
    {
        Some("AMD Radeon Vega 7")
    } else if [
        "5700G", "5700GE", "5800H", "5800HS", "5800U", "5825U", "5700U", "4700G", "4700GE",
        "4750G", "4800H", "4800U", "3200G", "3200GE", "2200G", "2200GE",
    ]
    .iter()
    .any(|tok| upper.contains(tok))
    {
        Some("AMD Radeon Vega 8")
    } else if [
        "5300G", "5300GE", "5300U", "5425U", "4300G", "4300GE", "4300U", "4350G",
    ]
    .iter()
    .any(|tok| upper.contains(tok))
    {
        Some("AMD Radeon Vega 6")
    } else if ["3400G", "3400GE", "2400G", "2400GE"]
        .iter()
        .any(|tok| upper.contains(tok))
    {
        Some("AMD Radeon RX Vega 11")
    } else if ["8700G", "7840U", "7840HS", "8840U", "8845HS"]
        .iter()
        .any(|tok| upper.contains(tok))
    {
        Some("AMD Radeon 780M")
    } else if ["8600G", "7640U", "7640HS", "8640U", "8645HS"]
        .iter()
        .any(|tok| upper.contains(tok))
    {
        Some("AMD Radeon 760M")
    } else if ["8500G", "7540U", "8540U"]
        .iter()
        .any(|tok| upper.contains(tok))
    {
        Some("AMD Radeon 740M")
    } else {
        None
    };
    match known_gpu {
        Some(gpu) => format!("{gpu} ({short_apu})"),
        None => format!("{raw_name} ({short_apu})"),
    }
}

/// Probes read-only WSL2 `/dev/dxg` hardware topology at most once per process.
pub(in crate::monitor) fn observe_detected_gpu_once() -> Option<DetectedGpuSummary> {
    static DETECTED: OnceLock<Option<DetectedGpuSummary>> = OnceLock::new();
    static START: Once = Once::new();
    // Bound the initial paint without losing a slow first topology response.
    START.call_once(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        let _ = std::thread::Builder::new()
            .name("top-gpu-detect".into())
            .spawn(move || {
                let result = match d3d12_probe::probe(Instant::now() + Duration::from_secs(5)) {
                    ProbeObservation::Measured(obs) => DetectedGpuSummary::from_d3d12_with_cpu(
                        &obs,
                        read_cpu_model_once().as_deref(),
                    ),
                    ProbeObservation::Unknown => None,
                };
                let _ = DETECTED.set(result);
                let _ = tx.send(());
            });
        let _ = rx.recv_timeout(DETECTED_GPU_PROBE_TIMEOUT);
    });
    DETECTED.get().cloned().flatten()
}

/// Truthful GPU adapter summary lines rendered when worker telemetry is absent.
/// Softens `0 B admitted` to `standby` for an integrated carve-out ONLY when the
/// daemon is explicitly proven cleanly stopped (preserving fail-closed `0 B admitted`
/// on blocked or uncertain states — Audit C6/H4).
pub(super) fn detected_gpu_lines_for_state(
    summary: &DetectedGpuSummary,
    daemon_cleanly_stopped: bool,
    language: Language,
) -> Vec<Line<'static>> {
    let adapter_line = format!(
        " {}: {}",
        pick(language, "Adapter", "Adaptador"),
        summary.name
    );
    let dedicated = fmt_bytes(summary.dedicated_bytes, language);
    let admitted = fmt_bytes(summary.admitted_bytes, language);
    let mode_detail = match summary.kind {
        ObservedAdapterKind::IntegratedUma
            if daemon_cleanly_stopped && summary.admitted_bytes == 0 =>
        {
            match language {
                Language::En => format!(" Mode: integrated-uma · {dedicated} carve-out · standby"),
                Language::PtBr => {
                    format!(" Modo: UMA integrada · {dedicated} carve-out · em espera")
                }
            }
        }
        ObservedAdapterKind::IntegratedUma => match language {
            Language::En => {
                format!(" Mode: integrated-uma · {dedicated} carve-out · {admitted} admitted")
            }
            Language::PtBr => {
                format!(" Modo: UMA integrada · {dedicated} carve-out · {admitted} admitido")
            }
        },
        ObservedAdapterKind::Discrete => match language {
            Language::En => format!(" Mode: discrete · {dedicated} reported"),
            Language::PtBr => format!(" Modo: dedicada · {dedicated} reportados"),
        },
        _ => match language {
            Language::En => {
                format!(" Mode: hardware-render · {dedicated} reported · {admitted} admitted")
            }
            Language::PtBr => {
                format!(" Modo: render de hardware · {dedicated} reportados · {admitted} admitido")
            }
        },
    };
    vec![Line::from(adapter_line), Line::from(mode_detail)]
}

/// Truthful worker VRAM status line rendered when `observation.gpu` is absent (`design contract`, Audit C6).
///
/// Only claims `"SSD failover"` when the daemon is proven alive, `cache_state == "UNAVAILABLE"`,
/// AND `origin_state == "READY"`; otherwise remains strictly fail-closed `"not measured"`.
pub(super) fn worker_budget_status_line(
    observation: &Observation,
    language: Language,
) -> &'static str {
    let kind = if is_daemon_cleanly_stopped(observation) {
        0
    } else if observation.daemon_alive() == Some(true)
        && observation.string("cache_state") == "UNAVAILABLE"
        && observation.string("origin_state") == "READY"
    {
        1
    } else {
        2
    };
    crate::monitor::i18n::worker_budget_status_text(language, kind)
}

/// Formats live Windows host WDDM GPU process rows (or a calm idle line when
/// the sample is fresh and every engine is at `0%`) so the GPU card never drops
/// into blank space when `host_gpu_activity` is absent (`design contract`, Audit H5).
pub(super) fn host_wddm_process_rows(
    sample: &HostWddmGpuSample,
    language: Language,
    max_rows: usize,
) -> Vec<String> {
    if max_rows == 0 {
        return Vec::new();
    }
    if sample.processes.is_empty() {
        if sample.engine_kind.is_empty() || sample.busy_pct > 0 {
            return Vec::new();
        }
        return vec![
            pick(
                language,
                " GPU processes: idle (0%)",
                " Processos GPU: ociosos (0%)",
            )
            .to_string(),
        ];
    }
    let mut rows = Vec::with_capacity(sample.processes.len().min(max_rows));
    for proc in sample.processes.iter().take(max_rows) {
        let label = match proc.name.as_deref() {
            Some(name) if !name.is_empty() => format!("{name} (pid {})", proc.pid),
            _ => format!("pid {}", proc.pid),
        };
        rows.push(format!(
            " GPU proc: {label} · {} {}%",
            proc.engine_kind, proc.busy_pct
        ));
    }
    rows
}

/// True only when status explicitly proves the daemon is stopped and both
/// Tier 2 origin and GPU cache are `OFF`. Uncertain or missing status returns `false`.
pub(super) fn is_daemon_cleanly_stopped(observation: &Observation) -> bool {
    observation.daemon_alive() == Some(false)
        && observation.string("cache_state") == "OFF"
        && observation.string("origin_state") == "OFF"
}

/// Fail-closed predicate for a host running standalone ZRAM swap while the
/// RamShared cascade daemon is cleanly stopped (`activation.active == false`,
/// `daemon.alive == false`, no ghost/order/runtime fault, no active VRAM tier).
pub(super) fn is_standalone_zram_daemon_off(observation: &Observation) -> bool {
    if !is_daemon_cleanly_stopped(observation) || observation_sample_is_stale(observation) {
        return false;
    }
    let activation_off = observation
        .value("activation")
        .and_then(|v| v.get("active"))
        .and_then(Value::as_bool)
        == Some(false);
    if !activation_off {
        return false;
    }
    if observation.bool_value("ghost") == Some(true)
        || observation.value("order_ok").and_then(Value::as_bool) == Some(false)
    {
        return false;
    }
    if observation
        .value("reasons")
        .and_then(Value::as_array)
        .is_some_and(|reasons| !reasons.is_empty())
    {
        return false;
    }
    if observation
        .value("tiers")
        .and_then(|t| t.get("vram"))
        .and_then(|v| v.get("present"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return false;
    }
    // When running unprivileged with the daemon stopped, root-only `/run/ramshared/*`
    // health tokens report `Permission denied`; any other health error stays fail-closed.
    observation
        .value("health_errors")
        .and_then(Value::as_array)
        .is_none_or(|errors| {
            errors.iter().all(|err| {
                err.as_str().is_some_and(|msg| {
                    msg.contains("Permission denied") || msg.contains("os error 13")
                })
            })
        })
}

/// Renders live read-only Windows host WDDM VRAM and busiest-engine rows.
pub(super) fn host_wddm_gpu_lines(
    sample: &HostWddmGpuSample,
    detected: Option<&DetectedGpuSummary>,
    language: Language,
    inner_width: usize,
) -> Vec<Line<'static>> {
    let bar_len = if inner_width >= 54 { 12 } else { 8 };
    let used = fmt_bytes(sample.dedicated_used_bytes, language);
    let vram_line = match detected.map(|d| d.dedicated_bytes).filter(|&cap| cap > 0) {
        Some(cap) => {
            let total = fmt_bytes(cap, language);
            let bar = make_tier_bar(sample.dedicated_used_bytes, cap, bar_len);
            let pct = tier_fill_pct(sample.dedicated_used_bytes, cap)
                .map_or_else(|| "n/a".to_string(), |p| format!("{p}%"));
            format!(
                " {} {} {pct}  {used} / {total}",
                pick(language, "Host VRAM", "VRAM host"),
                bar,
            )
        }
        None => format!(
            " {} {used} {}",
            pick(language, "Host VRAM", "VRAM host"),
            pick(language, "dedicated", "dedicada"),
        ),
    };
    let busy_bar = make_bar(u64::from(sample.busy_pct), bar_len);
    let busy_line = format!(
        " {} {} {busy_bar} {}% · {} s",
        pick(language, "Host GPU", "GPU host"),
        sample.engine_kind,
        sample.busy_pct,
        sample.observed_at.elapsed().as_secs(),
    );
    let mut lines = Vec::with_capacity(3);
    if let Some(ids) = sample.hardware_ids {
        lines.push(Line::from(format!(
            " {}: {}",
            pick(language, "Board", "Placa"),
            ids.format_board_summary()
        )));
    }
    lines.push(Line::from(vram_line));
    if !sample.engine_kind.is_empty() {
        lines.push(Line::from(busy_line));
    }
    lines
}

pub(super) enum GpuPanelDelay {
    Telemetry,
    CacheWorker,
}

pub(super) fn gpu_panel_delay(observation: &Observation) -> Option<GpuPanelDelay> {
    if observation.string("overall_state") != "BLOCKED"
        || observation.string("protection_state") != "READY"
        || observation.string("origin_state") != "READY"
        || observation.string("guardian_state") != "HEALTHY"
        || observation.string("control_plane_state") != "vsock_leased"
        || observation.value("order_ok").and_then(Value::as_bool) != Some(true)
        || observation.value("ghost").and_then(Value::as_bool) != Some(false)
        || !["health_errors", "reasons"].iter().all(|key| {
            observation
                .value(key)
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
        })
    {
        return None;
    }

    let errors = observation.value("measurement_errors")?.as_array()?;
    if errors.is_empty() {
        return (observation.string("cache_state") == "UNAVAILABLE")
            .then_some(GpuPanelDelay::CacheWorker);
    }
    errors
        .iter()
        .all(|error| {
            matches!(
                error.as_str(),
                Some(
                    "gpu_budget_telemetry_invalid_or_stale"
                        | "gpu_utilization_telemetry_invalid_or_stale"
                        | "gpu_cache_telemetry_invalid_or_stale"
                )
            )
        })
        .then_some(GpuPanelDelay::Telemetry)
}

// Preserve small bursts on a fixed scale. A dot means sampled zero.
pub(super) fn engine_glyph(pct: u64) -> char {
    match pct {
        0 => '·',
        1..=2 => '▁',
        3..=5 => '▂',
        6..=10 => '▃',
        11..=20 => '▄',
        21..=35 => '▅',
        36..=55 => '▆',
        56..=79 => '▇',
        _ => '█',
    }
}

pub(super) fn draw_engine_charts(frame: &mut Frame, area: Rect, sample: &HostWddmGpuSample) {
    let columns = sample.charts.len().div_ceil(2) as u16;
    let Some(width) = area.width.checked_div(columns) else {
        return;
    };
    for (i, (name, values)) in sample.charts.iter().enumerate() {
        let label = if *name == "High Priority Compute" && width < 36 {
            "HP Compute"
        } else {
            name
        };
        let Some(pct) = values.back() else { continue };
        let keep = usize::from(width).saturating_sub(label.len() + 8);
        let plot: String = values
            .iter()
            .skip(values.len().saturating_sub(keep))
            .map(|v| engine_glyph(*v))
            .collect();
        let cell = Rect::new(
            area.x + i as u16 % columns * width,
            area.y + i as u16 / columns,
            width,
            1,
        );
        frame.render_widget(Paragraph::new(format!(" {label} {pct:>3}% {plot}")), cell);
    }
}
