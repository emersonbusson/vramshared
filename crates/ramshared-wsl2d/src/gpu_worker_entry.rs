// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-wsl2d/src/gpu_worker_entry.rs
//! Isolated GPU worker child process entrypoint and adapter revalidation loop.

use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Instant;

use ramshared_block::{GpuWorkerConfig, run_gpu_worker_loop};
use ramshared_dxg::{BudgetRequest, DxgBudgetProvider, DxgError};
use ramshared_vram::{GpuAdapterIdentity, GpuBudgetSnapshot};
use ramshared_vulkan::VulkanDeviceObservation;
use ramshared_wsl2d::gpu_budget::{
    DxgOpenTarget, GpuAdapterCandidate, GpuBackendKind, safe_cache_target, select_gpu_candidate,
    worker_config_for_candidate,
};
use ramshared_wsl2d::host_catalog::HostGpuCatalogProvider;

use crate::gpu_worker_request::{
    WorkerRequest, bind_parent_lifetime, claim_inherited_catalog, duplicate_inherited_socket,
    parse_isolated_gpu_worker_args,
};
use crate::gpu_worker_runtime::UnavailableVramProvider;
use crate::gpu_worker_selection::{candidate_from_budget_with_host, vulkan_candidate_with_host};
use crate::native_cache;

mod native;
use native::NativeGpuHardware;

trait GpuWorkerHardware {
    type CudaDevice;

    fn cuda_device_count(&mut self) -> u32;
    fn cuda_device(&self, ordinal: u32) -> Option<(Self::CudaDevice, Option<GpuAdapterIdentity>)>;
    fn cuda_budget(&self, device: &Self::CudaDevice) -> Option<GpuBudgetSnapshot>;
    fn visit_vulkan(&self, visit: impl FnMut(VulkanDeviceObservation));
    fn discover_d3d12_carveout(&mut self, _request: &WorkerRequest) -> Option<GpuAdapterCandidate> {
        None
    }
    fn run_cuda(&self, worker: WorkerLaunch<'_>) -> Result<(), String>;
    fn run_vulkan(&self, worker: WorkerLaunch<'_>) -> Result<(), String>;
    fn run_d3d12(&self, _worker: WorkerLaunch<'_>) -> Result<(), String> {
        Err("d3d12 worker launch refused: no authenticated host placement authority".into())
    }
}

struct WorkerLaunch<'a> {
    socket: &'a UnixStream,
    selected: &'a GpuAdapterCandidate,
    config: GpuWorkerConfig,
    host_catalog: Option<Arc<dyn HostGpuCatalogProvider>>,
    host: &'a dyn GpuWorkerEntryHost,
}

/// Host adapters for [`run_isolated_gpu_worker_entry_with`].
pub(crate) trait GpuWorkerEntryHost {
    fn duplicate_socket(&mut self, fd: i32) -> std::io::Result<UnixStream>;
    fn bind_parent(&mut self, socket: &UnixStream) -> std::io::Result<()>;
    fn admit(&mut self, request: &WorkerRequest) -> Result<(), String>;
    fn claim_catalog(
        &mut self,
        _catalog_fd: Option<i32>,
        _worker_socket: &UnixStream,
    ) -> std::io::Result<Option<Arc<dyn HostGpuCatalogProvider>>> {
        Ok(None)
    }
    fn probe_hardware(&self) -> bool {
        true
    }
    fn open_dxg(&self, request: BudgetRequest) -> Result<DxgBudgetProvider, DxgError>;
    fn open_dxg_target(&self, target: DxgOpenTarget<'_>) -> Result<DxgBudgetProvider, DxgError> {
        match target {
            DxgOpenTarget::Luid(req) => self.open_dxg(req),
            DxgOpenTarget::Interface { interface_id, .. } => {
                Err(DxgError::InterfaceNotFound(interface_id.to_string()))
            }
        }
    }
}

pub(crate) struct ProductionGpuWorkerEntryHost;

impl GpuWorkerEntryHost for ProductionGpuWorkerEntryHost {
    fn duplicate_socket(&mut self, fd: i32) -> std::io::Result<UnixStream> {
        duplicate_inherited_socket(fd)
    }

    fn bind_parent(&mut self, socket: &UnixStream) -> std::io::Result<()> {
        bind_parent_lifetime(socket)
    }

    fn admit(&mut self, request: &WorkerRequest) -> Result<(), String> {
        native_cache::worker::admit(request).map(|_| ())
    }

    fn claim_catalog(
        &mut self,
        catalog_fd: Option<i32>,
        worker_socket: &UnixStream,
    ) -> std::io::Result<Option<Arc<dyn HostGpuCatalogProvider>>> {
        catalog_fd
            .map(|fd| claim_inherited_catalog(fd, worker_socket))
            .transpose()
    }

    fn open_dxg(&self, request: BudgetRequest) -> Result<DxgBudgetProvider, DxgError> {
        DxgBudgetProvider::open_request(request)
    }

    fn open_dxg_target(&self, target: DxgOpenTarget<'_>) -> Result<DxgBudgetProvider, DxgError> {
        match target {
            DxgOpenTarget::Luid(request) => DxgBudgetProvider::open_request(request),
            DxgOpenTarget::Interface {
                interface_id,
                physical_adapter_index,
            } => DxgBudgetProvider::open_interface(interface_id, physical_adapter_index),
        }
    }
}

fn record_candidate(
    candidates: &mut Vec<GpuAdapterCandidate>,
    backend_label: &str,
    ordinal: u32,
    result: Result<Option<GpuAdapterCandidate>, String>,
) {
    match result {
        Ok(Some(candidate)) => candidates.push(candidate),
        Ok(None) => {}
        Err(error) => {
            eprintln!("[ramsharedd] {backend_label} adapter {ordinal} budget rejected: {error}");
        }
    }
}

fn discover_candidates(
    request: &WorkerRequest,
    catalog: Option<&Arc<dyn HostGpuCatalogProvider>>,
    host: &dyn GpuWorkerEntryHost,
    hardware: &mut impl GpuWorkerHardware,
) -> Vec<GpuAdapterCandidate> {
    let mut candidates = Vec::new();
    if request.allows_backend("cuda") {
        for ordinal in 0..hardware.cuda_device_count() {
            let Some((device, identity)) = hardware.cuda_device(ordinal) else {
                continue;
            };
            if !request.accepts_adapter(identity.as_ref()) {
                continue;
            }
            let Some(budget) = hardware.cuda_budget(&device) else {
                continue;
            };
            record_candidate(
                &mut candidates,
                "CUDA",
                ordinal,
                candidate_from_budget_with_host(
                    budget,
                    GpuBackendKind::Cuda,
                    ordinal,
                    request.config,
                    catalog.cloned(),
                    |target| host.open_dxg_target(target),
                ),
            );
        }
    }
    if request.allows_backend("vulkan") {
        hardware.visit_vulkan(|observation| {
            let ordinal = observation.ordinal;
            record_candidate(
                &mut candidates,
                "Vulkan",
                ordinal,
                vulkan_candidate_with_host(
                    observation,
                    request.expected_adapter.as_ref(),
                    request.config,
                    catalog.cloned(),
                    |target| host.open_dxg_target(target),
                ),
            );
        });
    }
    // Fallback-only D3D12 carve-out discovery: CUDA and Vulkan always retain
    // strict priority whenever any hardware discrete/Vulkan adapter passes.
    if candidates.is_empty()
        && request.allows_backend("d3d12")
        && let Some(candidate) = hardware.discover_d3d12_carveout(request)
    {
        candidates.push(candidate);
    }
    candidates
}

fn cuda_context_worker_config(
    config: GpuWorkerConfig,
    budget: Option<GpuBudgetSnapshot>,
    now: Instant,
) -> GpuWorkerConfig {
    match budget.and_then(|budget| {
        safe_cache_target(
            &budget,
            config.target_bytes,
            config.reserve_floor_bytes,
            now,
        )
    }) {
        Some(target) if target < config.target_bytes => worker_config_for_candidate(config, target),
        _ => config,
    }
}

fn run_selected_worker_with(
    candidates: &[GpuAdapterCandidate],
    expected_adapter: Option<&GpuAdapterIdentity>,
    config: GpuWorkerConfig,
    run_cuda: impl FnOnce(&GpuAdapterCandidate, GpuWorkerConfig) -> Result<(), String>,
    run_vulkan: impl FnOnce(&GpuAdapterCandidate, GpuWorkerConfig) -> Result<(), String>,
    run_d3d12: impl FnOnce(&GpuAdapterCandidate, GpuWorkerConfig) -> Result<(), String>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let Some(selected) = select_gpu_candidate(candidates, expected_adapter).cloned() else {
        return Ok(false);
    };
    let worker_config = worker_config_for_candidate(config, selected.safe_target_bytes);
    eprintln!(
        "[ramsharedd] gpu_adapter_selected backend={:?} ordinal={} key={} safe_target_bytes={}",
        selected.backend, selected.ordinal, selected.identity.key, selected.safe_target_bytes
    );
    let result = match selected.backend {
        GpuBackendKind::Cuda => run_cuda(&selected, worker_config),
        GpuBackendKind::Vulkan => run_vulkan(&selected, worker_config),
        GpuBackendKind::D3d12 => run_d3d12(&selected, worker_config),
    };
    if let Err(error) = result {
        eprintln!("[ramsharedd] selected GPU adapter failed revalidation: {error}");
        return Err(error.into());
    }
    Ok(true)
}

pub(crate) fn run_isolated_gpu_worker_entry(
    args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    // Prevent Linux kernel direct reclaim from recursing back into `/dev/nbd0`
    // while `ramsharedd` waits synchronously on a cache read reply.
    let _ = crate::memory_lock::enable_anti_deadlock_io_flusher();
    let _ = std::fs::write("/proc/self/oom_score_adj", "-900");
    let mut host = ProductionGpuWorkerEntryHost;
    run_isolated_gpu_worker_entry_with(args, &mut host)
}

pub(crate) fn run_isolated_gpu_worker_entry_with(
    args: &[String],
    host: &mut dyn GpuWorkerEntryHost,
) -> Result<(), Box<dyn std::error::Error>> {
    run_worker_with_hardware(args, host, &mut NativeGpuHardware::default())
}

fn run_worker_with_hardware(
    args: &[String],
    host: &mut dyn GpuWorkerEntryHost,
    hardware: &mut impl GpuWorkerHardware,
) -> Result<(), Box<dyn std::error::Error>> {
    let request = parse_isolated_gpu_worker_args(args)?;
    let config = request.config;
    let socket = host.duplicate_socket(request.fd)?;
    host.bind_parent(&socket)?;
    host.admit(&request)?;
    let host_catalog = host.claim_catalog(request.catalog_fd, &socket)?;

    let candidates = if host.probe_hardware() {
        discover_candidates(&request, host_catalog.as_ref(), host, hardware)
    } else {
        Vec::new()
    };

    if run_selected_worker_with(
        &candidates,
        request.expected_adapter.as_ref(),
        config,
        |selected, config| {
            hardware.run_cuda(WorkerLaunch {
                socket: &socket,
                selected,
                config,
                host_catalog: host_catalog.clone(),
                host,
            })
        },
        |selected, config| {
            hardware.run_vulkan(WorkerLaunch {
                socket: &socket,
                selected,
                config,
                host_catalog: host_catalog.clone(),
                host,
            })
        },
        |selected, config| {
            hardware.run_d3d12(WorkerLaunch {
                socket: &socket,
                selected,
                config,
                host_catalog: host_catalog.clone(),
                host,
            })
        },
    )? {
        return Ok(());
    }

    eprintln!("[ramsharedd] no GPU adapter passed fresh safe-budget selection; cache unavailable");
    let _ = run_gpu_worker_loop(socket, UnavailableVramProvider, config);
    Ok(())
}

#[cfg(test)]
mod tests;
