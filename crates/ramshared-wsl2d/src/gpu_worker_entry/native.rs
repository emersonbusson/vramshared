// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-wsl2d/src/gpu_worker_entry/native.rs
//! Native driver handles and codec construction for the isolated worker.

use super::{GpuWorkerHardware, WorkerLaunch, cuda_context_worker_config};
use crate::gpu_worker_runtime::run_gpu_worker_with_selected_wddm_and_host_and_codec;
use ramshared_cuda::{Cuda, Device};
use ramshared_vram::device_codec::GpuDeviceCodec;
use ramshared_vram::{GpuAdapterIdentity, GpuBudgetSnapshot, VramProvider};
use ramshared_vulkan::{VulkanDeviceObservation, VulkanInventory, VulkanProvider};
use std::time::Instant;

#[derive(Default)]
pub(super) struct NativeGpuHardware {
    cuda: Option<Cuda>,
}

impl GpuWorkerHardware for NativeGpuHardware {
    type CudaDevice = Device;

    fn cuda_device_count(&mut self) -> u32 {
        // Keep the CUDA/NVML loader open through launch. Reloading it would
        // repeat driver initialization inside the startup deadline.
        self.cuda = Cuda::load().ok();
        self.cuda
            .as_ref()
            .and_then(|cuda| cuda.device_count().ok())
            .unwrap_or_default()
            .max(0) as u32
    }

    fn cuda_device(&self, ordinal: u32) -> Option<(Device, Option<GpuAdapterIdentity>)> {
        let device = self.cuda.as_ref()?.device(ordinal as i32).ok()?;
        let identity = device.adapter_identity();
        Some((device, identity))
    }

    fn cuda_budget(&self, device: &Device) -> Option<GpuBudgetSnapshot> {
        self.cuda.as_ref()?.device_budget_snapshot(device).ok()
    }

    fn visit_vulkan(&self, mut visit: impl FnMut(VulkanDeviceObservation)) {
        if let Ok(inventory) = VulkanInventory::open() {
            for ordinal in 0..inventory.device_count() {
                if let Ok(observation) = inventory.observe(ordinal) {
                    visit(observation);
                }
            }
        }
    }

    fn run_cuda(&self, worker: WorkerLaunch<'_>) -> Result<(), String> {
        let socket = worker
            .socket
            .try_clone()
            .map_err(|error| error.to_string())?;
        let cuda = self
            .cuda
            .as_ref()
            .ok_or("CUDA unavailable after adapter selection")?;
        let device = cuda
            .device(worker.selected.ordinal as i32)
            .map_err(|error| error.to_string())?;
        let provider = cuda
            .create_context(&device)
            .map_err(|error| error.to_string())?;
        let config = cuda_context_worker_config(
            worker.config,
            provider.budget_snapshot().ok(),
            Instant::now(),
        );
        run_gpu_worker_with_selected_wddm_and_host_and_codec(
            socket,
            provider,
            worker.selected,
            config,
            worker.host_catalog,
            |target| worker.host.open_dxg_target(target),
            |context, available_bytes, frames| {
                ramshared_cuda::CudaPtxLz4Codec::new_context_codec(context, available_bytes, frames)
                    .map(|codec| Box::new(codec) as Box<dyn GpuDeviceCodec + '_>)
                    .map_err(|error| format!("{error:?}"))
            },
        )
    }

    fn run_vulkan(&self, worker: WorkerLaunch<'_>) -> Result<(), String> {
        let provider = VulkanProvider::open_exact_for_adapter(
            worker.selected.ordinal,
            &worker.selected.identity,
        )
        .map_err(|error| error.to_string())?;
        run_gpu_worker_with_selected_wddm_and_host_and_codec(
            worker
                .socket
                .try_clone()
                .map_err(|error| error.to_string())?,
            provider,
            worker.selected,
            worker.config,
            worker.host_catalog,
            |target| worker.host.open_dxg_target(target),
            |provider, available_bytes, frames| {
                ramshared_vulkan::compute_lz4_codec::VulkanComputeLz4Codec::new_provider_codec(
                    provider,
                    available_bytes,
                    frames,
                )
                .map(|codec| Box::new(codec) as Box<dyn GpuDeviceCodec + '_>)
                .map_err(|error| format!("{error:?}"))
            },
        )
    }

    fn run_d3d12(&self, worker: WorkerLaunch<'_>) -> Result<(), String> {
        let luid = worker
            .selected
            .identity
            .luid
            .as_deref()
            .ok_or("D3D12 worker missing canonical LUID")?;
        let adapter_luid =
            ramshared_dxg::AdapterLuid::parse_normalized(luid).map_err(|e| e.to_string())?;
        let physical_adapter_index = worker
            .selected
            .identity
            .wddm_physical_adapter_index()
            .ok_or("D3D12 worker missing physical adapter node")?;
        let node = ramshared_dxg::d3d12::GuestNode {
            adapter_luid,
            physical_adapter_index,
            adapter_interface_id: None,
        };
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        // Fail closed until an approved host placement producer exists.
        ramshared_dxg::d3d12::open(node, deadline)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::gpu_worker_entry::ProductionGpuWorkerEntryHost;
    use ramshared_block::GpuWorkerConfig;
    use ramshared_wsl2d::gpu_budget::{GpuAdapterCandidate, GpuBackendKind};
    use std::os::unix::net::UnixStream;

    #[test]
    fn cuda_without_driver_handle_refuses_device_and_launch() {
        let hardware = NativeGpuHardware::default();
        assert!(hardware.cuda_device(0).is_none());
        let (_peer, socket) = UnixStream::pair().unwrap();
        let selected = candidate(GpuBackendKind::Cuda, "cuda", 0);
        let error = hardware
            .run_cuda(WorkerLaunch {
                socket: &socket,
                selected: &selected,
                config: GpuWorkerConfig::default(),
                host_catalog: None,
                host: &ProductionGpuWorkerEntryHost,
            })
            .unwrap_err();
        assert_eq!(error, "CUDA unavailable after adapter selection");
    }

    #[test]
    fn vulkan_inventory_preserves_native_ordinals_and_refuses_missing_device() {
        let hardware = NativeGpuHardware::default();
        let expected = VulkanInventory::open().ok().map(|inventory| {
            (0..inventory.device_count())
                .filter_map(|ordinal| inventory.observe(ordinal).ok())
                .map(|observation| (observation.ordinal, observation.hardware_gpu))
                .collect::<Vec<_>>()
        });
        let mut emitted = Vec::new();
        hardware.visit_vulkan(|observation| {
            emitted.push((observation.ordinal, observation.hardware_gpu));
        });
        assert_eq!(emitted.as_slice(), expected.as_deref().unwrap_or_default());

        let (_peer, socket) = UnixStream::pair().unwrap();
        let selected = candidate(GpuBackendKind::Vulkan, "vulkan", u32::MAX);
        let error = hardware
            .run_vulkan(WorkerLaunch {
                socket: &socket,
                selected: &selected,
                config: GpuWorkerConfig::default(),
                host_catalog: None,
                host: &ProductionGpuWorkerEntryHost,
            })
            .unwrap_err();
        if expected.is_some() {
            assert!(error.contains("out of range"), "{error}");
        }
    }

    fn candidate(backend: GpuBackendKind, name: &str, ordinal: u32) -> GpuAdapterCandidate {
        GpuAdapterCandidate {
            backend,
            ordinal,
            identity: GpuAdapterIdentity {
                backend: name.into(),
                key: format!("{:032x}", 1),
                luid: None,
                node_mask: None,
            },
            safe_target_bytes: 0,
            wddm_binding: None,
        }
    }
}
