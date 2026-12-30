// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/gpu_activity.rs
//! WDDM utilization from the authenticated daemon publication.
use super::{Language, Observation, make_bar, observation_sample_is_stale};
use ramshared_vram::GpuAdapterIdentity;
use ramshared_vram::host_gpu_activity::{
    HostGpuActivityReport, HostGpuActivityTarget, HostGpuActivityTelemetry, HostGpuAdapterActivity,
    HostGpuEngineActivity,
};

fn select_adapter<'a>(
    report: &'a HostGpuActivityReport,
    adapter: Option<&GpuAdapterIdentity>,
    preferred: Option<&HostGpuActivityTarget>,
) -> Option<(&'a HostGpuAdapterActivity, bool)> {
    if let Some(adapter) = adapter {
        let luid = adapter.luid.as_deref()?;
        let index = adapter.wddm_physical_adapter_index()?;
        return report
            .adapters
            .iter()
            .find(|row| row.luid.eq_ignore_ascii_case(luid) && row.physical_index == index)
            .map(|row| (row, true));
    }
    if let Some(preferred) = preferred {
        return report
            .adapters
            .iter()
            .find(|row| {
                row.luid == preferred.luid && row.physical_index == preferred.physical_index
            })
            .map(|row| (row, false));
    }
    // With no guest budget the panel can label a unique host engine without
    // inferring a guest adapter mapping from an ordinal or a GPU name.
    let [host] = report.adapters.as_slice() else {
        return None;
    };
    Some((host, false))
}

pub(super) struct EngineSample {
    engine: HostGpuEngineActivity,
    interval_ms: u64,
    matched: bool,
}

pub(super) fn engine_sample(observation: &Observation) -> Option<EngineSample> {
    if observation_sample_is_stale(observation) {
        return None;
    }
    let sample: HostGpuActivityTelemetry =
        serde_json::from_value(observation.value("host_gpu_activity")?.clone()).ok()?;
    let report = sample.report_at(observation.epoch_ms)?;
    let adapter = observation.gpu.as_ref().map(|gpu| &gpu.adapter);
    let (row, matched) = select_adapter(report, adapter, sample.preferred_host_adapter.as_ref())?;
    Some(EngineSample {
        engine: row
            .engines
            .iter()
            .max_by_key(|engine| engine.busy_pct)?
            .clone(),
        interval_ms: report.interval_ms,
        matched,
    })
}

pub(super) fn busy_line(
    observation: &Observation,
    language: Language,
    width: usize,
) -> Option<String> {
    engine_sample(observation).map(|sample| sample.busy_line(language, width))
}

impl EngineSample {
    pub(super) fn busy_line(&self, language: Language, width: usize) -> String {
        let busiest = &self.engine;
        let label = match (language, self.matched) {
            (Language::PtBr, false) => "WDDM host",
            (Language::En, false) => "Host WDDM",
            (_, true) => "WDDM",
        };
        let bar = make_bar(
            u64::from(busiest.busy_pct),
            if width >= 49 { 12 } else { 5 },
        );
        format!(
            " {label} {} {bar} {}% · {} ms",
            busiest.kind, busiest.busy_pct, self.interval_ms
        )
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn process_lines(&self, language: Language) -> Vec<String> {
        let Some(processes) = &self.engine.processes else {
            return Vec::new();
        };
        if processes.is_empty() {
            return if self.engine.busy_pct == 0 {
                vec![match language {
                    Language::En => " No active GPU processes".into(),
                    Language::PtBr => " Sem processos ativos na GPU".into(),
                }]
            } else {
                Vec::new()
            };
        }
        processes
            .iter()
            .map(|process| format!(" PID {} · {}%", process.pid, process.busy_pct))
            .collect()
    }

    pub(super) fn active_processes(&self) -> Vec<(u32, u8, String)> {
        let Some(processes) = &self.engine.processes else {
            return Vec::new();
        };
        processes
            .iter()
            .filter(|process| process.busy_pct > 0)
            .map(|process| (process.pid, process.busy_pct, self.engine.kind.clone()))
            .collect()
    }
}

/// Build non-flickering GPU consumer lines combining RamShared's own isolated
/// GPU worker status with a 6-second smoothed view of Windows host WDDM PIDs.
pub(super) fn stabilized_process_rows(
    observation: &Observation,
    sample: Option<&EngineSample>,
    history: &super::render::DashHistory,
    language: Language,
) -> Vec<String> {
    let mut rows = Vec::new();
    if observation.string("cache_state") == "ACTIVE" && !observation_sample_is_stale(observation) {
        let slab = current_worker(observation)
            .filter(|rec| rec.physical_cache_slab_bytes > 0)
            .map(|rec| super::dashboard::fmt_bytes(rec.physical_cache_slab_bytes, language));
        let active_codec = recent_codec_activity(observation)
            .is_some_and(|(compressed, decompressed)| compressed || decompressed);
        let backend = match observation
            .gpu
            .as_ref()
            .map(|gpu| gpu.adapter.backend.as_str())
        {
            Some("d3d12") => "D3D12",
            Some("vulkan") => "Vulkan",
            Some("cuda") => "CUDA",
            _ => "GPU",
        };
        let worker_row = match (language, active_codec, slab) {
            (Language::En, true, Some(slab)) => {
                format!(" RamShared {backend} worker · active ({slab} slab)")
            }
            (Language::En, false, Some(slab)) => {
                format!(" RamShared {backend} worker · ready ({slab} slab)")
            }
            (Language::En, true, None) => format!(" RamShared {backend} worker · active"),
            (Language::En, false, None) => format!(" RamShared {backend} worker · ready"),
            (Language::PtBr, true, Some(slab)) => {
                format!(" Worker {backend} RamShared · ativo (slab {slab})")
            }
            (Language::PtBr, false, Some(slab)) => {
                format!(" Worker {backend} RamShared · pronto (slab {slab})")
            }
            (Language::PtBr, true, None) => format!(" Worker {backend} RamShared · ativo"),
            (Language::PtBr, false, None) => format!(" Worker {backend} RamShared · pronto"),
        };
        rows.push(worker_row);
    }

    let Some(sample) = sample else {
        return rows;
    };
    let Some(processes) = &sample.engine.processes else {
        return rows;
    };
    if !processes.is_empty() {
        for process in processes {
            let prefix = match language {
                Language::En => "Host PID",
                Language::PtBr => "Host Win PID",
            };
            rows.push(format!(
                " {prefix} {} · {}% ({})",
                process.pid, process.busy_pct, sample.engine.kind
            ));
        }
        return rows;
    }

    let now = observation.epoch_ms;
    let recent: Vec<_> = history
        .recent_gpu_processes
        .iter()
        .filter(|entry| {
            now.checked_sub(entry.last_seen_ms)
                .is_some_and(|age| age <= 6_000)
        })
        .collect();
    if !recent.is_empty() {
        for entry in recent {
            rows.push(match language {
                Language::En => format!(" Host PID {} · recent ({})", entry.pid, entry.engine_kind),
                Language::PtBr => format!(
                    " Host Win PID {} · recente ({})",
                    entry.pid, entry.engine_kind
                ),
            });
        }
        return rows;
    }

    if sample.engine.busy_pct == 0 {
        rows.push(match language {
            Language::En => " Host GPU apps: idle".into(),
            Language::PtBr => " Apps GPU do host: ociosos".into(),
        });
    }
    rows
}

pub(super) fn current_worker(
    observation: &Observation,
) -> Option<ramshared_vram::WorkerCacheTelemetry> {
    if observation_sample_is_stale(observation)
        || observation.sample_age_ms > crate::cascade::CONTROL_STATUS_MAX_AGE_MS
        || observation.string("cache_state") != "ACTIVE"
    {
        return None;
    }
    super::observations::cache_telemetry_record(observation.value("gpu_cache"))
        .filter(|s| s.trusted_at(observation.epoch_ms, ramshared_vram::TELEMETRY_MAX_AGE_MS))
}

fn recent_codec_activity(observation: &Observation) -> Option<(bool, bool)> {
    const RECENT_MS: u64 = 6_000;
    let sample = current_worker(observation)?;
    let age_ms = observation
        .epoch_ms
        .checked_sub(sample.sampled_at_unix_ms)?;
    let codec = sample.gpu_codec_activity?;
    let recent = |event_ms: Option<u64>| {
        event_ms
            .and_then(|event_ms| age_ms.checked_add(event_ms))
            .is_some_and(|total| total < RECENT_MS)
    };
    Some((
        recent(codec.compression_age_ms),
        recent(codec.decompression_age_ms),
    ))
}

pub(super) fn codec_activity_line(observation: &Observation, language: Language) -> Option<String> {
    let (compressed, decompressed) = recent_codec_activity(observation)?;
    let status = match (compressed, decompressed, language) {
        (true, true, Language::En) => "compressed · decompressed",
        (true, true, Language::PtBr) => "compactou · descompactou",
        (true, false, Language::En) => "compressed",
        (true, false, Language::PtBr) => "compactou",
        (false, true, Language::En) => "decompressed",
        (false, true, Language::PtBr) => "descompactou",
        (false, false, Language::En) => "idle",
        (false, false, Language::PtBr) => "ociosa",
    };
    Some(format!(" GPU LZ4 · {status}"))
}
