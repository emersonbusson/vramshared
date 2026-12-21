// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-wsl2d/src/gpu_worker_entry/tests.rs
#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;
use ramshared_block::{BestEffortCache, CacheState, IpcCacheClient, RUNTIME_FREE_BUFFER_BYTES};
use ramshared_vram::GpuBudgetSource;
use std::cell::RefCell;
use std::time::Duration;

#[derive(Default)]
struct DefaultMethodHost {
    socket: Option<UnixStream>,
}

impl GpuWorkerEntryHost for DefaultMethodHost {
    fn duplicate_socket(&mut self, _fd: i32) -> std::io::Result<UnixStream> {
        self.socket
            .take()
            .ok_or_else(|| std::io::Error::other("test worker socket is missing"))
    }

    fn bind_parent(&mut self, _socket: &UnixStream) -> std::io::Result<()> {
        Ok(())
    }

    fn admit(&mut self, _request: &WorkerRequest) -> Result<(), String> {
        Ok(())
    }

    fn open_dxg(&self, _request: BudgetRequest) -> Result<DxgBudgetProvider, DxgError> {
        Err(DxgError::Unavailable("fake dxg unavailable".into()))
    }
}

fn sample_candidate(backend: GpuBackendKind, safe_target_bytes: u64) -> GpuAdapterCandidate {
    GpuAdapterCandidate {
        backend,
        ordinal: 0,
        identity: GpuAdapterIdentity {
            backend: match backend {
                GpuBackendKind::Cuda => "cuda".into(),
                GpuBackendKind::Vulkan => "vulkan".into(),
                GpuBackendKind::D3d12 => "d3d12".into(),
            },
            key: "adapter-0".into(),
            luid: Some("1:2".into()),
            node_mask: Some(1),
        },
        safe_target_bytes,
        wddm_binding: None,
    }
}

#[test]
fn default_host_methods_and_candidate_selection_cover_error_and_dispatch_paths() {
    let mut host = DefaultMethodHost::default();
    let (sock_a, _sock_b) = UnixStream::pair().expect("unix socket pair");
    assert!(host.claim_catalog(Some(9), &sock_a).unwrap().is_none());
    assert!(host.probe_hardware());
    assert!(matches!(
        host.open_dxg_target(DxgOpenTarget::Luid(BudgetRequest {
            adapter: Some(ramshared_dxg::AdapterLuid { high: 0, low: 1 }),
            physical_adapter_index: Some(0),
        })),
        Err(DxgError::Unavailable(_))
    ));
    assert!(matches!(
        host.open_dxg_target(DxgOpenTarget::Interface {
            interface_id: "pci-0000:01:00.0",
            physical_adapter_index: 0,
        }),
        Err(DxgError::InterfaceNotFound(id)) if id == "pci-0000:01:00.0"
    ));

    let cuda_candidate = sample_candidate(GpuBackendKind::Cuda, 64 * 1024 * 1024);
    let vulkan_candidate = sample_candidate(GpuBackendKind::Vulkan, 32 * 1024 * 1024);
    let mut candidates = Vec::new();
    record_candidate(&mut candidates, "CUDA", 0, Ok(Some(cuda_candidate.clone())));
    record_candidate(&mut candidates, "CUDA", 1, Ok(None));
    record_candidate(&mut candidates, "Vulkan", 2, Err("stale sample".into()));
    assert_eq!(candidates.len(), 1);

    assert!(
        !run_selected_worker_with(
            &[],
            None,
            GpuWorkerConfig::default(),
            |_, _| panic!("must not launch cuda"),
            |_, _| panic!("must not launch vulkan"),
            |_, _| panic!("must not launch d3d12"),
        )
        .expect("empty candidates fall back")
    );

    let requested_config = GpuWorkerConfig {
        target_bytes: 128 * 1024 * 1024,
        ..GpuWorkerConfig::default()
    };
    assert!(
        run_selected_worker_with(
            &candidates,
            None,
            requested_config,
            |selected, cfg| {
                assert_eq!(selected.backend, GpuBackendKind::Cuda);
                assert_eq!(cfg.target_bytes, 64 * 1024 * 1024);
                Ok(())
            },
            |_, _| panic!("must select cuda"),
            |_, _| panic!("must not launch d3d12"),
        )
        .expect("cuda candidate runs")
    );

    assert!(
        run_selected_worker_with(
            std::slice::from_ref(&vulkan_candidate),
            None,
            requested_config,
            |_, _| panic!("must select vulkan"),
            |selected, cfg| {
                assert_eq!(selected.backend, GpuBackendKind::Vulkan);
                assert_eq!(cfg.target_bytes, 32 * 1024 * 1024);
                Ok(())
            },
            |_, _| panic!("must select vulkan"),
        )
        .expect("vulkan candidate runs")
    );

    let err = run_selected_worker_with(
        &[vulkan_candidate],
        None,
        GpuWorkerConfig::default(),
        |_, _| panic!("must select vulkan"),
        |_, _| Err("revalidation mismatch".into()),
        |_, _| panic!("must select vulkan"),
    )
    .expect_err("revalidation error propagates");
    assert!(err.to_string().contains("revalidation mismatch"));
}

const MIB: u64 = 1 << 20;

struct CudaObservation {
    identity: GpuAdapterIdentity,
    budget: Option<GpuBudgetSnapshot>,
}

#[derive(Default)]
struct TestGpuHardware {
    cuda: Vec<Option<CudaObservation>>,
    vulkan: Vec<(bool, GpuBudgetSnapshot)>,
    d3d12: Option<GpuAdapterCandidate>,
    limit_to_cuda: bool,
    refuse_cuda: bool,
    d3d12_discovered: RefCell<usize>,
    queried_cuda_budgets: RefCell<Vec<u32>>,
    launches: RefCell<Vec<(GpuBackendKind, u32, u64)>>,
}

impl GpuWorkerHardware for TestGpuHardware {
    type CudaDevice = u32;

    fn cuda_device_count(&mut self) -> u32 {
        self.cuda.len() as u32
    }

    fn cuda_device(&self, ordinal: u32) -> Option<(u32, Option<GpuAdapterIdentity>)> {
        let device = self.cuda[ordinal as usize].as_ref()?;
        Some((ordinal, Some(device.identity.clone())))
    }

    fn cuda_budget(&self, ordinal: &u32) -> Option<GpuBudgetSnapshot> {
        self.queried_cuda_budgets.borrow_mut().push(*ordinal);
        self.cuda[*ordinal as usize].as_ref()?.budget.clone()
    }

    fn visit_vulkan(&self, mut visit: impl FnMut(VulkanDeviceObservation)) {
        assert!(
            !self.limit_to_cuda,
            "expected CUDA identity forbids Vulkan probes"
        );
        for (ordinal, (hardware_gpu, budget)) in self.vulkan.iter().enumerate() {
            visit(VulkanDeviceObservation {
                ordinal: ordinal as u32,
                name: "test adapter".into(),
                hardware_gpu: *hardware_gpu,
                budget: budget.clone(),
            });
        }
    }

    fn discover_d3d12_carveout(&mut self, request: &WorkerRequest) -> Option<GpuAdapterCandidate> {
        *self.d3d12_discovered.borrow_mut() += 1;
        let candidate = self.d3d12.clone()?;
        request
            .accepts_adapter(Some(&candidate.identity))
            .then_some(candidate)
    }

    fn run_cuda(&self, worker: WorkerLaunch<'_>) -> Result<(), String> {
        self.launches.borrow_mut().push((
            worker.selected.backend,
            worker.selected.ordinal,
            worker.config.target_bytes,
        ));
        if self.refuse_cuda {
            return Err("selected CUDA adapter disappeared".into());
        }
        Ok(())
    }

    fn run_vulkan(&self, worker: WorkerLaunch<'_>) -> Result<(), String> {
        self.launches.borrow_mut().push((
            worker.selected.backend,
            worker.selected.ordinal,
            worker.config.target_bytes,
        ));
        Ok(())
    }

    fn run_d3d12(&self, worker: WorkerLaunch<'_>) -> Result<(), String> {
        self.launches.borrow_mut().push((
            worker.selected.backend,
            worker.selected.ordinal,
            worker.config.target_bytes,
        ));
        Ok(())
    }
}

fn identity(backend: &str, key: u8) -> GpuAdapterIdentity {
    GpuAdapterIdentity {
        backend: backend.into(),
        key: format!("{key:032x}"),
        luid: None,
        node_mask: None,
    }
}

fn budget(adapter: GpuAdapterIdentity, headroom: u64, now: Instant) -> GpuBudgetSnapshot {
    let total = 6_144 * MIB;
    let mut budget = GpuBudgetSnapshot {
        adapter: Some(adapter),
        total_bytes: Some(total),
        budget_bytes: total,
        used_bytes: 0,
        source: GpuBudgetSource::DriverReported,
        sampled_at: now,
    };
    budget.used_bytes = total - budget.required_free_bytes(0, RUNTIME_FREE_BUFFER_BYTES) - headroom;
    budget
}

fn worker_args() -> Vec<String> {
    vec![
        "--fd".into(),
        "3".into(),
        "--target-bytes".into(),
        (64 * MIB).to_string(),
        "--reserve-floor".into(),
        "0".into(),
    ]
}

#[test]
fn startup_selects_fresh_inventory_after_a_failed_launch() {
    let now = Instant::now();
    let cuda = identity("cuda", 1);
    let vulkan = identity("vulkan", 2);
    let mut hardware = TestGpuHardware {
        cuda: vec![
            None,
            Some(CudaObservation {
                identity: cuda.clone(),
                budget: Some(budget(cuda, 48 * MIB, now)),
            }),
        ],
        vulkan: vec![
            (false, budget(vulkan.clone(), 64 * MIB, now)),
            (true, budget(vulkan, 32 * MIB, now)),
        ],
        refuse_cuda: true,
        ..TestGpuHardware::default()
    };
    let (_peer, socket) = UnixStream::pair().unwrap();
    let mut host = DefaultMethodHost {
        socket: Some(socket),
    };
    let args = worker_args();
    let error = run_worker_with_hardware(&args, &mut host, &mut hardware).unwrap_err();
    assert_eq!(error.to_string(), "selected CUDA adapter disappeared");
    assert_eq!(
        *hardware.launches.borrow(),
        [(GpuBackendKind::Cuda, 1, 48 * MIB)]
    );

    let (_peer, socket) = UnixStream::pair().unwrap();
    host.socket = Some(socket);
    hardware.cuda[1].as_mut().unwrap().budget = None;
    run_worker_with_hardware(&args, &mut host, &mut hardware).unwrap();
    assert_eq!(
        *hardware.launches.borrow(),
        [
            (GpuBackendKind::Cuda, 1, 48 * MIB),
            (GpuBackendKind::Vulkan, 1, 32 * MIB)
        ]
    );
    assert_eq!(*hardware.queried_cuda_budgets.borrow(), [1, 1]);
}

#[test]
fn startup_keeps_exact_backend_and_reports_unavailable() {
    let expected = identity("cuda", 1);
    let other = identity("cuda", 2);
    let mut args = worker_args();
    args.extend([
        "--adapter-identity".into(),
        serde_json::to_string(&expected).unwrap(),
    ]);
    let (peer, socket) = UnixStream::pair().unwrap();
    let worker = std::thread::spawn(move || {
        let mut host = DefaultMethodHost {
            socket: Some(socket),
        };
        let mut hardware = TestGpuHardware {
            cuda: vec![
                Some(CudaObservation {
                    identity: other.clone(),
                    budget: Some(budget(other, 64 * MIB, Instant::now())),
                }),
                Some(CudaObservation {
                    identity: expected,
                    budget: None,
                }),
            ],
            limit_to_cuda: true,
            ..TestGpuHardware::default()
        };
        run_worker_with_hardware(&args, &mut host, &mut hardware).unwrap();
        assert!(hardware.launches.borrow().is_empty());
        assert_eq!(*hardware.queried_cuda_budgets.borrow(), [1]);
    });
    let mut client = IpcCacheClient::new(peer, Duration::from_secs(2), 64 * MIB);
    client.perform_handshake().unwrap();
    assert_eq!(client.state(), CacheState::Unavailable);
    assert_eq!(client.target_bytes(), 0);
    assert!(client.bound_adapter_identity().is_none());
    drop(client);
    worker.join().unwrap();
}

#[test]
fn cuda_context_budget_only_contracts_the_worker_target() {
    let config = GpuWorkerConfig {
        target_bytes: 32 * MIB,
        chunk_bytes: (16 * MIB) as usize,
        reserve_floor_bytes: 0,
        ..GpuWorkerConfig::default()
    };
    let now = Instant::now();
    let adapter = identity("cuda", 1);
    let constrained =
        cuda_context_worker_config(config, Some(budget(adapter.clone(), 8 * MIB, now)), now);
    assert_eq!(
        (constrained.target_bytes, constrained.chunk_bytes),
        (8 * MIB, (8 * MIB) as usize),
    );
    let stale = now - Duration::from_secs(6);
    for unchanged in [
        None,
        Some(budget(adapter.clone(), 64 * MIB, now)),
        Some(budget(adapter.clone(), 8 * MIB, stale)),
        Some(budget(adapter, 0, now)),
    ] {
        let selected = cuda_context_worker_config(config, unchanged, now);
        assert_eq!(selected.target_bytes, config.target_bytes);
        assert_eq!(selected.chunk_bytes, config.chunk_bytes);
    }
}

#[test]
fn d3d12_carveout_fallback_respects_cuda_vulkan_precedence_and_refuses_unverified_launch() {
    let now = Instant::now();
    let vulkan = identity("vulkan", 2);
    let d3d12 = sample_candidate(GpuBackendKind::D3d12, 48 * MIB);

    // 1. When Vulkan passes, D3D12 carve-out discovery is NOT even invoked.
    let (_peer, socket) = UnixStream::pair().unwrap();
    let mut host = DefaultMethodHost {
        socket: Some(socket),
    };
    let mut hardware = TestGpuHardware {
        vulkan: vec![(true, budget(vulkan, 32 * MIB, now))],
        d3d12: Some(d3d12.clone()),
        ..TestGpuHardware::default()
    };
    run_worker_with_hardware(&worker_args(), &mut host, &mut hardware).unwrap();
    assert_eq!(*hardware.d3d12_discovered.borrow(), 0);
    assert_eq!(
        *hardware.launches.borrow(),
        [(GpuBackendKind::Vulkan, 0, 32 * MIB)]
    );

    // 2. When neither CUDA nor Vulkan passes, D3D12 carve-out fallback activates.
    let (_peer, socket) = UnixStream::pair().unwrap();
    let mut host = DefaultMethodHost {
        socket: Some(socket),
    };
    let mut fallback_hw = TestGpuHardware {
        d3d12: Some(d3d12.clone()),
        ..TestGpuHardware::default()
    };
    run_worker_with_hardware(&worker_args(), &mut host, &mut fallback_hw).unwrap();
    assert_eq!(*fallback_hw.d3d12_discovered.borrow(), 1);
    assert_eq!(
        *fallback_hw.launches.borrow(),
        [(GpuBackendKind::D3d12, 0, 48 * MIB)]
    );

    // 3. Expected adapter pinning rejects mismatched D3D12 respawns.
    let mut pinned_args = worker_args();
    let expected_other_d3d12 = GpuAdapterIdentity {
        backend: "d3d12".into(),
        key: "luid:00000000:00000009".into(),
        luid: Some("00000000:00000009".into()),
        node_mask: Some(1),
    };
    pinned_args.extend([
        "--adapter-identity".into(),
        serde_json::to_string(&expected_other_d3d12).unwrap(),
    ]);
    let (peer, socket) = UnixStream::pair().unwrap();
    let worker = std::thread::spawn(move || {
        let mut host = DefaultMethodHost {
            socket: Some(socket),
        };
        let mut pinned_hw = TestGpuHardware {
            d3d12: Some(d3d12),
            ..TestGpuHardware::default()
        };
        run_worker_with_hardware(&pinned_args, &mut host, &mut pinned_hw).unwrap();
        assert!(pinned_hw.launches.borrow().is_empty());
    });
    let mut client = IpcCacheClient::new(peer, Duration::from_secs(2), 64 * MIB);
    client.perform_handshake().unwrap();
    assert_eq!(client.state(), CacheState::Unavailable);
    drop(client);
    worker.join().unwrap();

    // 4. NativeGpuHardware refuses direct run_d3d12 without verified B1 authority.
    let native = NativeGpuHardware::default();
    let (_peer, socket) = UnixStream::pair().unwrap();
    let selected = sample_candidate(GpuBackendKind::D3d12, 48 * MIB);
    let err = native
        .run_d3d12(WorkerLaunch {
            socket: &socket,
            selected: &selected,
            config: GpuWorkerConfig::default(),
            host_catalog: None,
            host: &ProductionGpuWorkerEntryHost,
        })
        .unwrap_err();
    assert!(
        err.contains("no authenticated host placement authority"),
        "expected B1 fail-closed error, got: {err}"
    );
}
