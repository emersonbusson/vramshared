// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-wsl2d/src/gpu_worker_entry/native.rs
//! Native driver handles and codec construction for the isolated worker.

use super::{GpuWorkerHardware, WorkerLaunch, cuda_context_worker_config};
use crate::gpu_worker_request::WorkerRequest;
use crate::gpu_worker_runtime::run_gpu_worker_with_selected_wddm_and_host_and_codec;
use ramshared_block::{
    CARVEOUT_RUNTIME_BUFFER_MIN_BYTES, run_gpu_worker_loop_with_device_codec_and_runtime_buffer,
};
use ramshared_cuda::{Cuda, Device};
use ramshared_dxg::d3d12::{
    CARVEOUT_CODEC_DEADLINE, D3d12CarveoutVramProvider, D3d12ComputeLz4Codec, Grant, GuestNode,
    LiveD3d12Backend, canonical_d3d12_adapter_identity, run_default_placement_canary,
};
use ramshared_vram::device_codec::GpuDeviceCodec;
use ramshared_vram::{
    FRAME_BYTES, GpuAdapterIdentity, GpuBudgetSnapshot, GpuCacheCodec, GpuUtilizationSnapshot,
    MIN_CARVEOUT_ADMITTED_BYTES, VramError, VramProvider,
};

/// Wraps a live GPU `VramProvider` inside the isolated `__gpu_worker` child to
/// re-apply targeted on-fault VMA locking (`mlock2(MLOCK_ONFAULT)`) on startup,
/// post-codec initialization, and every heartbeat budget probe, preventing
/// `kswapd` from swapping worker index/metadata pages onto `/dev/nbd0` without
/// faulting in hundreds of MiB of untouched GPU driver code.
struct RelockingProvider<P> {
    inner: P,
    last_critical_ok: Cell<Option<bool>>,
}

impl<P> RelockingProvider<P> {
    fn new(inner: P) -> Self {
        Self {
            inner,
            last_critical_ok: Cell::new(None),
        }
    }

    fn inner(&self) -> &P {
        &self.inner
    }

    fn relock_and_log(&self, stage: &str, force_log: bool) {
        let report = crate::memory_lock::relock_worker_targeted_vmas();
        let ok = report.critical_protected();
        let prev = self.last_critical_ok.replace(Some(ok));
        if force_log || prev.is_none() || prev != Some(ok) {
            eprintln!(
                "[ramsharedd] worker_vma_lock stage={stage} critical_ok={ok} onfault={} locked_vmas={} locked_span_kib={} skipped_vmas={} skipped_critical_vmas={} failed_vmas={}",
                report.used_onfault,
                report.locked_vmas,
                report.locked_span_kib(),
                report.skipped_vmas,
                report.skipped_critical_vmas,
                report.failed_vmas,
            );
        }
    }
}

impl<P: VramProvider> VramProvider for RelockingProvider<P> {
    type Mem<'p>
        = P::Mem<'p>
    where
        Self: 'p;

    fn alloc(&self, bytes: usize) -> Result<Self::Mem<'_>, VramError> {
        self.inner.alloc(bytes)
    }

    fn mem_info(&self) -> Result<(u64, u64), VramError> {
        self.inner.mem_info()
    }

    fn cache_codec(&self) -> Option<&dyn GpuCacheCodec<Self::Mem<'_>>> {
        self.inner.cache_codec()
    }

    fn budget_snapshot(&self) -> Result<GpuBudgetSnapshot, VramError> {
        self.relock_and_log("heartbeat", false);
        self.inner.budget_snapshot()
    }

    fn utilization_snapshot(&self) -> Option<GpuUtilizationSnapshot> {
        self.inner.utilization_snapshot()
    }
}
use ramshared_vulkan::{VulkanDeviceObservation, VulkanInventory, VulkanProvider};
use ramshared_wsl2d::gpu_budget::{GpuAdapterCandidate, GpuBackendKind};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct NativeGpuHardware {
    cuda: Option<Cuda>,
    d3d12_verified: RefCell<Option<D3d12CarveoutVramProvider>>,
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

    fn discover_d3d12_carveout(&mut self, request: &WorkerRequest) -> Option<GpuAdapterCandidate> {
        let topos = ramshared_dxg::open_and_enumerate_topologies().ok()?;
        let topo = topos
            .into_iter()
            .filter(|t| {
                matches!(
                    t.kind,
                    ramshared_dxg::AdapterKind::Discrete
                        | ramshared_dxg::AdapterKind::IntegratedUma
                        | ramshared_dxg::AdapterKind::HardwareRender
                ) && t.dedicated_video_memory_bytes >= MIN_CARVEOUT_ADMITTED_BYTES
            })
            .max_by_key(|t| t.dedicated_video_memory_bytes)?;
        let node = GuestNode {
            adapter_luid: topo.adapter_luid,
            physical_adapter_index: 0,
            adapter_interface_id: topo.adapter_interface_id.clone(),
        };
        let mut backend =
            LiveD3d12Backend::open_for_node(node, Instant::now() + Duration::from_secs(5)).ok()?;
        let canary =
            match run_default_placement_canary(&mut backend, topo.dedicated_video_memory_bytes) {
                Ok(outcome) => outcome,
                Err(err) => {
                    eprintln!("[ramsharedd] D3D12 B1 placement canary refused: {err}");
                    return None;
                }
            };
        let identity = canonical_d3d12_adapter_identity(canary.host_luid, 0).ok()?;
        if !request.accepts_adapter(Some(&identity)) {
            return None;
        }
        // Pre-compile both HLSL cs_6_0 DXIL compute PSOs during startup so steady-state
        // cache reads never stall on lazy pipeline compilation.
        if let Err(err) = backend.init_compute_pipelines() {
            eprintln!("[ramsharedd] D3D12 compute LZ4 PSO initialization failed: {err}");
            return None;
        }
        let admitted = canary
            .initial_target(
                backend.query_dxcore_memory_budget(0).ok()?,
                request.config.target_bytes,
                Instant::now(),
            )
            .ok()?;
        let frame_bytes = FRAME_BYTES as u64;
        let safe_target_bytes = (admitted / frame_bytes) * frame_bytes;
        if safe_target_bytes == 0 {
            eprintln!(
                "[ramsharedd] D3D12 carve-out headroom insufficient for 2 MiB slab admission"
            );
            return None;
        }
        let provider = D3d12CarveoutVramProvider::from_verified_canary(
            backend,
            &canary,
            topo.dedicated_video_memory_bytes,
            0,
            safe_target_bytes,
        )
        .ok()?;
        *self.d3d12_verified.borrow_mut() = Some(provider);
        Some(GpuAdapterCandidate {
            backend: GpuBackendKind::D3d12,
            ordinal: 0,
            identity,
            safe_target_bytes,
            wddm_binding: None,
        })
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
            RelockingProvider::new(provider),
            worker.selected,
            config,
            worker.host_catalog,
            |target| worker.host.open_dxg_target(target),
            |context, available_bytes, frames| {
                let codec = ramshared_cuda::CudaPtxLz4Codec::new_context_codec(
                    context.inner(),
                    available_bytes,
                    frames,
                )
                .map(|codec| Box::new(codec) as Box<dyn GpuDeviceCodec + '_>)
                .map_err(|error| format!("{error:?}"))?;
                context.relock_and_log("post_codec", true);
                Ok(codec)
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
            RelockingProvider::new(provider),
            worker.selected,
            worker.config,
            worker.host_catalog,
            |target| worker.host.open_dxg_target(target),
            |provider, available_bytes, frames| {
                let codec =
                    ramshared_vulkan::compute_lz4_codec::VulkanComputeLz4Codec::new_provider_codec(
                        provider.inner(),
                        available_bytes,
                        frames,
                    )
                    .map(|codec| Box::new(codec) as Box<dyn GpuDeviceCodec + '_>)
                    .map_err(|error| format!("{error:?}"))?;
                provider.relock_and_log("post_codec", true);
                Ok(codec)
            },
        )
    }

    fn run_d3d12(&self, worker: WorkerLaunch<'_>) -> Result<(), String> {
        let provider = self
            .d3d12_verified
            .borrow_mut()
            .take()
            .ok_or("d3d12 worker launch refused: no authenticated host placement authority")?;
        if provider.identity() != &worker.selected.identity {
            return Err(
                "d3d12 worker selected adapter differs from verified host placement identity"
                    .into(),
            );
        }
        let socket = worker
            .socket
            .try_clone()
            .map_err(|error| error.to_string())?;
        let mut carveout_config = worker.config;
        carveout_config.target_bytes = worker.config.target_bytes.min(provider.cap_bytes());
        carveout_config.reserve_floor_bytes = provider.display_floor_bytes();
        let cap_bytes = carveout_config.target_bytes;
        eprintln!(
            "[ramsharedd] d3d12_carveout_worker_launch identity={} target_mib={} display_floor_mib={} runtime_buffer_mib={}",
            provider.identity().key,
            cap_bytes / (1024 * 1024),
            carveout_config.reserve_floor_bytes / (1024 * 1024),
            CARVEOUT_RUNTIME_BUFFER_MIN_BYTES / (1024 * 1024),
        );
        run_gpu_worker_loop_with_device_codec_and_runtime_buffer(
            socket,
            RelockingProvider::new(provider),
            carveout_config,
            CARVEOUT_RUNTIME_BUFFER_MIN_BYTES,
            |prov, _available_bytes, frames| {
                let max_slab_bytes = u64::from(frames)
                    .checked_mul(FRAME_BYTES as u64)
                    .ok_or_else(|| "d3d12 compute slab size overflow".to_string())?;
                let grant = Grant {
                    max_slab_bytes,
                    max_frames: frames,
                    generation: 1,
                    policy_digest: [0u8; 32],
                };
                let mut codec = D3d12ComputeLz4Codec::new(prov.inner().shared_ops(), grant)
                    .map_err(|error| format!("{error:?}"))?;
                codec.set_deadline(CARVEOUT_CODEC_DEADLINE);
                prov.relock_and_log("post_codec", true);
                Ok(Box::new(codec) as Box<dyn GpuDeviceCodec + '_>)
            },
        )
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

    struct StubVramMem(Vec<u8>);

    impl ramshared_vram::VramMemory for StubVramMem {
        fn len(&self) -> usize {
            self.0.len()
        }
        fn zero(&mut self) -> Result<(), VramError> {
            self.0.fill(0);
            Ok(())
        }
        fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), VramError> {
            let start = off as usize;
            dst.copy_from_slice(&self.0[start..start + dst.len()]);
            Ok(())
        }
        fn write_at(&mut self, off: u64, src: &[u8]) -> Result<(), VramError> {
            let start = off as usize;
            self.0[start..start + src.len()].copy_from_slice(src);
            Ok(())
        }
    }

    struct StubVramProvider;

    impl VramProvider for StubVramProvider {
        type Mem<'p> = StubVramMem;

        fn alloc(&self, bytes: usize) -> Result<Self::Mem<'_>, VramError> {
            Ok(StubVramMem(vec![0u8; bytes]))
        }
        fn mem_info(&self) -> Result<(u64, u64), VramError> {
            Ok((256 << 20, 512 << 20))
        }
        fn budget_snapshot(&self) -> Result<GpuBudgetSnapshot, VramError> {
            Ok(GpuBudgetSnapshot {
                adapter: None,
                total_bytes: Some(512 << 20),
                budget_bytes: 512 << 20,
                used_bytes: 256 << 20,
                source: ramshared_vram::GpuBudgetSource::DriverReported,
                sampled_at: Instant::now(),
            })
        }
        fn utilization_snapshot(&self) -> Option<GpuUtilizationSnapshot> {
            Some(GpuUtilizationSnapshot {
                gpu_pct: 7,
                memory_pct: 3,
                encoder_pct: None,
                decoder_pct: None,
            })
        }
    }

    #[test]
    fn relocking_provider_forwards_operations_and_d3d12_refuses_unverified_launch() {
        use ramshared_vram::VramMemory as _;
        let wrapped = RelockingProvider::new(StubVramProvider);
        let _ = wrapped.inner();
        wrapped.relock_and_log("startup", true);
        let mut buf = wrapped.alloc(4096).unwrap();
        assert_eq!(buf.len(), 4096);
        buf.write_at(0, &[0xAB; 16]).unwrap();
        let mut readback = [0u8; 16];
        buf.read_at(0, &mut readback).unwrap();
        assert_eq!(readback, [0xAB; 16]);
        buf.zero().unwrap();
        assert_eq!(wrapped.mem_info().unwrap(), (256 << 20, 512 << 20));
        assert!(wrapped.cache_codec().is_none());
        assert_eq!(wrapped.budget_snapshot().unwrap().budget_bytes, 512 << 20);
        assert_eq!(wrapped.utilization_snapshot().unwrap().gpu_pct, 7);

        let hardware = NativeGpuHardware::default();
        let (_peer, socket) = UnixStream::pair().unwrap();
        let selected = candidate(GpuBackendKind::D3d12, "d3d12", 0);
        let err = hardware
            .run_d3d12(WorkerLaunch {
                socket: &socket,
                selected: &selected,
                config: GpuWorkerConfig::default(),
                host_catalog: None,
                host: &ProductionGpuWorkerEntryHost,
            })
            .unwrap_err();
        assert_eq!(
            err,
            "d3d12 worker launch refused: no authenticated host placement authority"
        );
    }
}
