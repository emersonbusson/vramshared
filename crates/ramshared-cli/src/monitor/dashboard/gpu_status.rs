//! Presentation of GPU-only telemetry faults and read-only detected GPU hardware.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use ratatui::text::Line;
use serde_json::Value;

use super::super::i18n::Language;
use super::super::model::Observation;
use super::{fmt_bytes, pick};
use crate::readiness::d3d12_probe::{self, D3d12Observation, ObservedAdapterKind};
use crate::readiness::probes::Observation as ProbeObservation;

const DETECTED_GPU_PROBE_TIMEOUT: Duration = Duration::from_millis(250);

/// Read-only hardware GPU adapter observed when no cache worker publishes a VRAM budget.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::monitor) struct DetectedGpuSummary {
    pub(in crate::monitor) name: String,
    pub(in crate::monitor) kind: ObservedAdapterKind,
    pub(in crate::monitor) dedicated_bytes: u64,
    pub(in crate::monitor) admitted_bytes: u64,
}

impl DetectedGpuSummary {
    pub(in crate::monitor) fn from_d3d12(obs: &D3d12Observation) -> Option<Self> {
        if !matches!(
            obs.adapter_kind,
            ObservedAdapterKind::Discrete
                | ObservedAdapterKind::IntegratedUma
                | ObservedAdapterKind::HardwareRender
        ) {
            return None;
        }
        let name = obs
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("GPU")
            .to_string();
        Some(Self {
            name,
            kind: obs.adapter_kind,
            dedicated_bytes: obs.dedicated_reported_bytes,
            admitted_bytes: obs.admitted_bytes,
        })
    }
}

/// Probes read-only WSL2 `/dev/dxg` hardware topology at most once per process.
pub(in crate::monitor) fn observe_detected_gpu_once() -> Option<DetectedGpuSummary> {
    static DETECTED: OnceLock<Option<DetectedGpuSummary>> = OnceLock::new();
    DETECTED
        .get_or_init(
            || match d3d12_probe::probe(Instant::now() + DETECTED_GPU_PROBE_TIMEOUT) {
                ProbeObservation::Measured(obs) => DetectedGpuSummary::from_d3d12(&obs),
                ProbeObservation::Unknown => None,
            },
        )
        .clone()
}

/// Truthful GPU adapter summary lines rendered when worker telemetry is absent.
pub(super) fn detected_gpu_lines(
    summary: &DetectedGpuSummary,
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
