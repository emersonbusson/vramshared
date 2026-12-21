// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/readiness/d3d12_probe.rs
//! Bounded read-only WSL2 `/dev/dxg` D3D12 topology observation (`contract requirement`, `contract requirement`).

use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::probes::{
    GpuProviderKind, GpuProviderProbe, Observation, PROBE_COMMAND_TIMEOUT, Status,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ObservedAdapterKind {
    Discrete,
    IntegratedUma,
    HardwareRender,
    Software,
    NonRender,
    Ambiguous,
}

impl ObservedAdapterKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Discrete => "discrete",
            Self::IntegratedUma => "integrated-uma",
            Self::HardwareRender => "hardware-render",
            Self::Software => "software",
            Self::NonRender => "non-render",
            Self::Ambiguous => "ambiguous",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct D3d12Observation {
    pub(crate) adapter_kind: ObservedAdapterKind,
    pub(crate) description: Option<String>,
    pub(crate) dedicated_reported_bytes: u64,
    pub(crate) shared_system_bytes: u64,
    pub(crate) claims_physical_vram: bool,
    pub(crate) admitted_bytes: u64,
    pub(crate) admission_reason: &'static str,
}

impl D3d12Observation {
    pub(crate) fn is_hardware_d3d12_candidate(&self) -> bool {
        matches!(
            self.adapter_kind,
            ObservedAdapterKind::Discrete
                | ObservedAdapterKind::IntegratedUma
                | ObservedAdapterKind::HardwareRender
        ) && self.dedicated_reported_bytes > 0
    }
}

pub(crate) fn probe(deadline: Instant) -> Observation<D3d12Observation> {
    #[cfg(target_os = "linux")]
    {
        probe_with_timeout(deadline, || {
            ramshared_dxg::open_and_enumerate_topologies()
                .ok()
                .map(|topos| classify_dxg_topologies(&topos))
                .unwrap_or(Observation::Unknown)
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = deadline;
        Observation::Unknown
    }
}

pub(crate) fn probe_with_timeout<F>(deadline: Instant, fetch: F) -> Observation<D3d12Observation>
where
    F: FnOnce() -> Observation<D3d12Observation> + Send + 'static,
{
    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
        return Observation::Unknown;
    };
    if remaining.is_zero() {
        return Observation::Unknown;
    }
    let (tx, rx) = mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("d3d12-probe".into())
        .spawn(move || {
            let _ = tx.send(fetch());
        });
    if spawned.is_err() {
        return Observation::Unknown;
    }
    rx.recv_timeout(remaining).unwrap_or(Observation::Unknown)
}

#[cfg(target_os = "linux")]
pub(crate) fn classify_dxg_topologies(
    topologies: &[ramshared_dxg::AdapterTopology],
) -> Observation<D3d12Observation> {
    let mut best: Option<D3d12Observation> = None;
    for topo in topologies {
        let adapter_kind = match topo.kind {
            ramshared_dxg::AdapterKind::Discrete => ObservedAdapterKind::Discrete,
            ramshared_dxg::AdapterKind::IntegratedUma => ObservedAdapterKind::IntegratedUma,
            ramshared_dxg::AdapterKind::HardwareRender => ObservedAdapterKind::HardwareRender,
            ramshared_dxg::AdapterKind::Software => ObservedAdapterKind::Software,
            ramshared_dxg::AdapterKind::NonRender => ObservedAdapterKind::NonRender,
            ramshared_dxg::AdapterKind::Ambiguous => ObservedAdapterKind::Ambiguous,
        };
        let admission_reason = match adapter_kind {
            ObservedAdapterKind::Software => "software-adapter",
            ObservedAdapterKind::NonRender => "non-render-adapter",
            ObservedAdapterKind::Ambiguous => "ambiguous-topology",
            _ if topo.dedicated_video_memory_bytes == 0 => "zero-dedicated-carveout",
            _ => "host-placement-authority-absent",
        };
        let obs = D3d12Observation {
            adapter_kind,
            description: topo.description.clone(),
            dedicated_reported_bytes: topo.dedicated_video_memory_bytes,
            shared_system_bytes: topo.shared_system_memory_bytes,
            claims_physical_vram: false,
            admitted_bytes: 0,
            admission_reason,
        };
        if best.as_ref().is_none_or(|p| rank(&obs) > rank(p)) {
            best = Some(obs);
        }
    }
    best.map_or(Observation::Unknown, Observation::Measured)
}

fn rank(obs: &D3d12Observation) -> (u8, u64) {
    let tier = match obs.adapter_kind {
        ObservedAdapterKind::Discrete if obs.dedicated_reported_bytes > 0 => 4,
        ObservedAdapterKind::IntegratedUma | ObservedAdapterKind::HardwareRender
            if obs.dedicated_reported_bytes > 0 =>
        {
            3
        }
        ObservedAdapterKind::Discrete
        | ObservedAdapterKind::IntegratedUma
        | ObservedAdapterKind::HardwareRender => 2,
        ObservedAdapterKind::Software => 1,
        ObservedAdapterKind::NonRender | ObservedAdapterKind::Ambiguous => 0,
    };
    (tier, obs.dedicated_reported_bytes)
}

pub(crate) fn classify_with_d3d12(
    cuda: GpuProviderProbe,
    vulkan: Observation<GpuProviderKind>,
    d3d12: Observation<D3d12Observation>,
) -> GpuProviderProbe {
    if cuda.status == Status::Ok {
        return GpuProviderProbe {
            kind: Observation::Measured(GpuProviderKind::Cuda),
            ..cuda
        };
    }
    if vulkan == Observation::Measured(GpuProviderKind::Vulkan) {
        return GpuProviderProbe {
            kind: Observation::Measured(GpuProviderKind::Vulkan),
            status: Status::Ok,
            detail: "ready".to_string(),
            ..cuda
        };
    }
    if let Observation::Measured(obs) = &d3d12
        && obs.is_hardware_d3d12_candidate()
    {
        let label = obs
            .description
            .as_deref()
            .unwrap_or("D3D12 hardware adapter");
        return GpuProviderProbe {
            kind: Observation::Measured(GpuProviderKind::D3d12),
            status: Status::Fail,
            detail: format!(
                "{label} ({}, dedicated={} MiB, admitted=0 B: {})",
                obs.adapter_kind.as_str(),
                obs.dedicated_reported_bytes / (1024 * 1024),
                obs.admission_reason
            ),
            ..cuda
        };
    }
    if vulkan == Observation::Measured(GpuProviderKind::SoftwareAdapter)
        || matches!(
            d3d12,
            Observation::Measured(D3d12Observation {
                adapter_kind: ObservedAdapterKind::Software,
                ..
            })
        )
    {
        return GpuProviderProbe {
            kind: Observation::Measured(GpuProviderKind::SoftwareAdapter),
            detail: "software adapter only; not physical VRAM".to_string(),
            ..cuda
        };
    }
    if let Observation::Measured(obs) = d3d12 {
        return GpuProviderProbe {
            kind: Observation::Unknown,
            detail: format!(
                "d3d12 adapter ineligible ({}, admitted=0 B: {})",
                obs.adapter_kind.as_str(),
                obs.admission_reason
            ),
            ..cuda
        };
    }
    GpuProviderProbe {
        kind: Observation::Unknown,
        ..cuda
    }
}

pub(crate) fn probe_gpu_provider_with_d3d12(
    cuda: GpuProviderProbe,
    vulkan: Observation<GpuProviderKind>,
) -> GpuProviderProbe {
    let d3d12 = if cuda.status == Status::Ok
        || vulkan == Observation::Measured(GpuProviderKind::Vulkan)
        || !cuda.dxg_present
    {
        Observation::Unknown
    } else {
        probe(Instant::now() + PROBE_COMMAND_TIMEOUT.min(Duration::from_secs(2)))
    };
    classify_with_d3d12(cuda, vulkan, d3d12)
}
