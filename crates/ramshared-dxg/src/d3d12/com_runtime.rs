// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/d3d12/com_runtime.rs
//! Live single-thread WSL2 DXCore + DirectX 12 COM runtime (`!Send + !Sync`).
//!
//! Implements [`D3d12BackendOps`] (copy-queue DMA storage) and delegates HLSL
//! `cs_6_0` DXIL GPU compute LZ4 + IEEE CRC32 dispatch to `compute_dispatch.rs`
//! over pinned `/usr/lib/wsl/lib/{libdxcore.so,libd3d12.so}` with RAII
//! [`ComPtr`] management and strict reverse-dependency `Drop` order before
//! `dlclose`.

mod compute_dispatch;

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr::{NonNull, null, null_mut};
use std::time::{Duration, Instant};

use ramshared_vram::{
    HostPlacementAuthority, MIN_PLACEMENT_PROBE_BYTES, PlacementVerificationEvidence,
};

use self::compute_dispatch::ComputePipelines;
use super::com_abi::*;
use super::ffi::{
    Bindings, D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD,
    D3d12BackendOps, D3d12CommandQueueDesc, D3d12FeatureDataArchitecture1, D3d12HeapProperties,
    D3d12Range, D3d12ResourceDesc, DXCORE_ADAPTER_SLOT_GET_PROPERTY, FENCE_DEVICE_REMOVED_SENTINEL,
    Guid, check_hresult, open_trusted_wsl_lib_dir,
};
use super::host_placement::{
    DEFAULT_WDDM_PROBE_TIMEOUT, WddmSegmentSample, build_verified_authority,
    observe_wddm_segment_windows, resolve_windows_host_luid,
};
use super::provider::{STAGING_READBACK_BYTES, STAGING_UPLOAD_BYTES};
use super::{DeviceError, GuestNode};

const FENCE_POLL_SLEEP: Duration = Duration::from_micros(250);

/// Owned COM interface pointer whose `Drop` unconditionally calls `IUnknown::Release`.
struct ComPtr(NonNull<c_void>);

impl ComPtr {
    unsafe fn from_raw(ptr: *mut c_void, op: &'static str) -> Result<Self, DeviceError> {
        NonNull::new(ptr)
            .map(Self)
            .ok_or(DeviceError::Unavailable(op))
    }

    fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    unsafe fn vtbl_entry(&self, slot: usize) -> *const c_void {
        // SAFETY: valid COM object pointer starts with pointer to vtable array.
        let vtbl = unsafe { *(self.0.as_ptr() as *const *const *const c_void) };
        unsafe { *vtbl.add(slot) }
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an active owned COM interface; slot 2 is `IUnknown::Release`.
        unsafe {
            let release: unsafe extern "C" fn(*mut c_void) -> u32 =
                core::mem::transmute(self.vtbl_entry(IUNKNOWN_SLOT_RELEASE));
            let _ = release(self.0.as_ptr());
        }
    }
}

struct AllocatedBuffer {
    resource: ComPtr,
    len: usize,
}

/// Live result of the `16 MiB` Windows WDDM placement canary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LiveCanaryOutcome {
    pub host_luid: crate::AdapterLuid,
    pub before: WddmSegmentSample,
    pub during: WddmSegmentSample,
    pub after: WddmSegmentSample,
    pub evidence: PlacementVerificationEvidence,
    pub authority: HostPlacementAuthority,
}

/// Thread-local live WSL2 DXCore + D3D12 COM runtime (`!Send + !Sync`).
///
/// Field declaration order enforces strict reverse-dependency `Drop` order:
/// allocated buffers -> staging -> compute pipelines -> command list ->
/// command allocator -> fence -> command queue -> device -> adapter ->
/// factory -> `bindings` (`dlclose` strictly last).
pub struct LiveD3d12Backend {
    buffers: BTreeMap<u64, AllocatedBuffer>,
    next_handle: u64,
    next_fence: u64,
    readback_len: usize,
    readback_staging: ComPtr,
    upload_staging: ComPtr,
    compute: Option<ComputePipelines>,
    cmd_list: ComPtr,
    cmd_alloc: ComPtr,
    fence: ComPtr,
    queue: ComPtr,
    device: ComPtr,
    adapter: ComPtr,
    _factory: ComPtr,
    bindings: Bindings,
    arch: D3d12FeatureDataArchitecture1,
    node: GuestNode,
    _not_send_sync: PhantomData<*mut ()>,
}

impl LiveD3d12Backend {
    /// Opens `/usr/lib/wsl/lib/{libdxcore.so,libd3d12.so}` under pinned custody
    /// and initializes one single-thread `COMPUTE` queue D3D12 device bound to
    /// `node.adapter_luid`.
    pub fn open_for_node(node: GuestNode, deadline: Instant) -> Result<Self, DeviceError> {
        if (node.adapter_luid.high == 0 && node.adapter_luid.low == 0)
            || node.physical_adapter_index >= u32::BITS
        {
            return Err(DeviceError::InvalidRange);
        }
        if Instant::now() >= deadline {
            return Err(DeviceError::DeadlineExceeded);
        }
        let root = open_trusted_wsl_lib_dir()?;
        let bindings = super::ffi::load(&root)?;

        // 1. DXCoreCreateAdapterFactory
        let factory = unsafe {
            let create_factory: unsafe extern "C" fn(*const Guid, *mut *mut c_void) -> i32 =
                core::mem::transmute(bindings.dxcore_create_factory.as_ptr());
            let mut raw = null_mut();
            let hr = create_factory(&IID_IDXCORE_ADAPTER_FACTORY, &mut raw);
            check_hresult("DXCoreCreateAdapterFactory", hr)?;
            ComPtr::from_raw(raw, "dxcore_factory_null")?
        };

        // 2. IDXCoreAdapterFactory::GetAdapterByLuid
        let luid = WinLuid {
            low_part: node.adapter_luid.low,
            high_part: node.adapter_luid.high as i32,
        };
        let adapter = unsafe {
            let get_by_luid: unsafe extern "C" fn(
                *mut c_void,
                *const WinLuid,
                *const Guid,
                *mut *mut c_void,
            ) -> i32 =
                core::mem::transmute(factory.vtbl_entry(DXCORE_FACTORY_SLOT_GET_ADAPTER_BY_LUID));
            let mut raw = null_mut();
            let hr = get_by_luid(factory.as_ptr(), &luid, &IID_IDXCORE_ADAPTER, &mut raw);
            check_hresult("IDXCoreAdapterFactory::GetAdapterByLuid", hr)?;
            ComPtr::from_raw(raw, "dxcore_adapter_null")?
        };

        // 3. D3D12CreateDevice (prefer FL 12_0 for cs_6_0 DXIL; fall back to FL 11_0)
        let device = unsafe {
            let create_device: unsafe extern "C" fn(
                *mut c_void,
                u32,
                *const Guid,
                *mut *mut c_void,
            ) -> i32 = core::mem::transmute(bindings.d3d12_create_device.as_ptr());
            let mut raw = null_mut();
            let mut hr = create_device(
                adapter.as_ptr(),
                D3D_FEATURE_LEVEL_12_0,
                &IID_ID3D12_DEVICE,
                &mut raw,
            );
            if hr < 0 {
                raw = null_mut();
                hr = create_device(
                    adapter.as_ptr(),
                    D3D_FEATURE_LEVEL_11_0,
                    &IID_ID3D12_DEVICE,
                    &mut raw,
                );
            }
            check_hresult("D3D12CreateDevice", hr)?;
            ComPtr::from_raw(raw, "d3d12_device_null")?
        };

        // 4. CheckFeatureSupport(D3D12_FEATURE_ARCHITECTURE1)
        let mut arch = D3d12FeatureDataArchitecture1::default();
        let _ = unsafe {
            let check_feat: unsafe extern "C" fn(*mut c_void, u32, *mut c_void, u32) -> i32 =
                core::mem::transmute(device.vtbl_entry(D3D12_DEVICE_SLOT_CHECK_FEATURE_SUPPORT));
            check_feat(
                device.as_ptr(),
                D3D12_FEATURE_ARCHITECTURE1,
                (&mut arch as *mut D3d12FeatureDataArchitecture1).cast::<c_void>(),
                core::mem::size_of::<D3d12FeatureDataArchitecture1>() as u32,
            )
        };

        // 5. CreateCommandQueue (COMPUTE supports both CopyBufferRegion and Dispatch)
        let queue_desc = D3d12CommandQueueDesc {
            queue_type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
            priority: 0,
            flags: 0,
            node_mask: 0,
        };
        let queue = unsafe {
            let create_q: unsafe extern "C" fn(
                *mut c_void,
                *const D3d12CommandQueueDesc,
                *const Guid,
                *mut *mut c_void,
            ) -> i32 =
                core::mem::transmute(device.vtbl_entry(D3D12_DEVICE_SLOT_CREATE_COMMAND_QUEUE));
            let mut raw = null_mut();
            let hr = create_q(
                device.as_ptr(),
                &queue_desc,
                &IID_ID3D12_COMMAND_QUEUE,
                &mut raw,
            );
            check_hresult("CreateCommandQueue", hr)?;
            ComPtr::from_raw(raw, "d3d12_queue_null")?
        };

        // 6. CreateCommandAllocator + CreateCommandList (closed immediately)
        let cmd_alloc = unsafe {
            let create_a: unsafe extern "C" fn(
                *mut c_void,
                u32,
                *const Guid,
                *mut *mut c_void,
            ) -> i32 =
                core::mem::transmute(device.vtbl_entry(D3D12_DEVICE_SLOT_CREATE_COMMAND_ALLOCATOR));
            let mut raw = null_mut();
            let hr = create_a(
                device.as_ptr(),
                D3D12_COMMAND_LIST_TYPE_COMPUTE,
                &IID_ID3D12_COMMAND_ALLOCATOR,
                &mut raw,
            );
            check_hresult("CreateCommandAllocator", hr)?;
            ComPtr::from_raw(raw, "d3d12_cmd_alloc_null")?
        };
        let cmd_list = unsafe {
            let create_cl: unsafe extern "C" fn(
                *mut c_void,
                u32,
                u32,
                *mut c_void,
                *mut c_void,
                *const Guid,
                *mut *mut c_void,
            ) -> i32 =
                core::mem::transmute(device.vtbl_entry(D3D12_DEVICE_SLOT_CREATE_COMMAND_LIST));
            let mut raw = null_mut();
            let hr = create_cl(
                device.as_ptr(),
                0,
                D3D12_COMMAND_LIST_TYPE_COMPUTE,
                cmd_alloc.as_ptr(),
                null_mut(),
                &IID_ID3D12_GRAPHICS_COMMAND_LIST,
                &mut raw,
            );
            check_hresult("CreateCommandList", hr)?;
            let cl = ComPtr::from_raw(raw, "d3d12_cmd_list_null")?;
            let close: unsafe extern "C" fn(*mut c_void) -> i32 =
                core::mem::transmute(cl.vtbl_entry(D3D12_CMDLIST_SLOT_CLOSE));
            check_hresult("CommandList::Close", close(cl.as_ptr()))?;
            cl
        };

        // 7. CreateFence
        let fence = unsafe {
            let create_f: unsafe extern "C" fn(
                *mut c_void,
                u64,
                u32,
                *const Guid,
                *mut *mut c_void,
            ) -> i32 = core::mem::transmute(device.vtbl_entry(D3D12_DEVICE_SLOT_CREATE_FENCE));
            let mut raw = null_mut();
            let hr = create_f(device.as_ptr(), 0, 0, &IID_ID3D12_FENCE, &mut raw);
            check_hresult("CreateFence", hr)?;
            ComPtr::from_raw(raw, "d3d12_fence_null")?
        };

        // 8. Staging upload (2 MiB) + readback (2 MiB) buffers
        let upload_staging = create_buffer_raw(
            &device,
            D3D12_HEAP_TYPE_UPLOAD,
            STAGING_UPLOAD_BYTES,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        let readback_staging = create_buffer_raw(
            &device,
            D3D12_HEAP_TYPE_READBACK,
            STAGING_READBACK_BYTES,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;

        Ok(Self {
            buffers: BTreeMap::new(),
            next_handle: 1,
            next_fence: 1,
            readback_len: 0,
            readback_staging,
            upload_staging,
            compute: None,
            cmd_list,
            cmd_alloc,
            fence,
            queue,
            device,
            adapter,
            _factory: factory,
            bindings,
            arch,
            node,
            _not_send_sync: PhantomData,
        })
    }

    pub fn architecture(&self) -> D3d12FeatureDataArchitecture1 {
        self.arch
    }

    pub fn node(&self) -> &GuestNode {
        &self.node
    }

    /// Queries `IDXCoreAdapter::QueryState(AdapterMemoryBudget)` for `segment_group` (`0=Local, 1=NonLocal`).
    pub fn query_dxcore_memory_budget(
        &self,
        segment_group: u32,
    ) -> Result<DxcoreMemoryBudgetOutput, DeviceError> {
        let input = DxcoreMemoryBudgetInput {
            node_index: 0,
            segment_group,
        };
        let mut output = DxcoreMemoryBudgetOutput::default();
        // SAFETY: `self.adapter` is an owned `IDXCoreAdapter`; slot 9 is `QueryState`.
        let hr = unsafe {
            let query_state: unsafe extern "C" fn(
                *mut c_void,
                u32,
                usize,
                *const c_void,
                usize,
                *mut c_void,
            ) -> i32 =
                core::mem::transmute(self.adapter.vtbl_entry(DXCORE_ADAPTER_SLOT_QUERY_STATE));
            query_state(
                self.adapter.as_ptr(),
                DXCORE_ADAPTER_STATE_MEMORY_BUDGET,
                core::mem::size_of::<DxcoreMemoryBudgetInput>(),
                (&input as *const DxcoreMemoryBudgetInput).cast::<c_void>(),
                core::mem::size_of::<DxcoreMemoryBudgetOutput>(),
                (&mut output as *mut DxcoreMemoryBudgetOutput).cast::<c_void>(),
            )
        };
        check_hresult("IDXCoreAdapter::QueryState(AdapterMemoryBudget)", hr)?;
        Ok(output)
    }

    /// Queries `IDXCoreAdapter::GetProperty(HardwareID = 3)` for exact 5-tuple
    /// cross-boundary correspondence with Windows host DXGI.
    pub fn query_dxcore_hardware_id(&self) -> Result<DxcoreHardwareId, DeviceError> {
        let mut hw = DxcoreHardwareId::default();
        // SAFETY: `self.adapter` is an owned `IDXCoreAdapter`; slot 6 is `GetProperty`.
        let hr = unsafe {
            let get_prop: unsafe extern "C" fn(*mut c_void, u32, usize, *mut c_void) -> i32 =
                core::mem::transmute(self.adapter.vtbl_entry(DXCORE_ADAPTER_SLOT_GET_PROPERTY));
            get_prop(
                self.adapter.as_ptr(),
                DXCORE_ADAPTER_PROPERTY_HARDWARE_ID,
                core::mem::size_of::<DxcoreHardwareId>(),
                (&mut hw as *mut DxcoreHardwareId).cast::<c_void>(),
            )
        };
        check_hresult("IDXCoreAdapter::GetProperty(HardwareID)", hr)?;
        Ok(hw)
    }

    /// Executes the `16 MiB` placement canary: resolves the exact
    /// Windows host WDDM LUID via 5-tuple `DXCoreHardwareID` + `dedicated_total_bytes`,
    /// allocates + DMA-touches `16 MiB` on `DEFAULT` heap, samples Windows WDDM
    /// `Dedicated Usage` & `Shared Usage` before, while resident, and after drop,
    /// and validates `B1`.
    pub fn run_placement_canary(
        &mut self,
        dedicated_total_bytes: u64,
        wddm_timeout: Duration,
    ) -> Result<LiveCanaryOutcome, DeviceError> {
        let hw_id = self.query_dxcore_hardware_id()?;
        let host_luid = resolve_windows_host_luid(
            hw_id,
            dedicated_total_bytes,
            wddm_timeout.max(Duration::from_secs(10)),
        )?;
        let probe_bytes = MIN_PLACEMENT_PROBE_BYTES;
        let before = observe_wddm_segment_windows(host_luid, wddm_timeout)?;

        let handle = self.create_default_buffer(probe_bytes as usize)?;
        let pattern = vec![0xA5u8; 256 * 1024];
        let mut offset = 0u64;
        let touch_res = (|| -> Result<(), DeviceError> {
            while offset < probe_bytes {
                let fence_val = self.alloc_fence();
                let deadline = Instant::now() + Duration::from_millis(500);
                self.submit_upload_slice(handle, offset, &pattern, fence_val)?;
                self.wait_fence(fence_val, deadline)?;
                self.reset_command_allocator()?;
                offset += pattern.len() as u64;
            }
            Ok(())
        })();
        if let Err(err) = touch_res {
            self.destroy_default_buffer(handle);
            return Err(err);
        }

        let during_res = observe_wddm_segment_windows(host_luid, wddm_timeout);
        self.destroy_default_buffer(handle);
        let during = during_res?;

        // Validate freshness against `before -> during` immediately before post-drop `after` query.
        let (evidence, authority) = build_verified_authority(
            dedicated_total_bytes,
            before,
            during,
            probe_bytes,
            Instant::now(),
        )
        .map_err(|refusal| {
            DeviceError::Unavailable(match refusal {
                ramshared_vram::CarveoutRefusal::PlacementSpilledToSharedRam => {
                    "placement_spilled_to_shared_ram"
                }
                ramshared_vram::CarveoutRefusal::DedicatedBelowMinimum => "dedicated_below_minimum",
                ramshared_vram::CarveoutRefusal::MissingHostAuthority => {
                    "host_placement_authority_absent"
                }
                _ => "carveout_sample_inconsistent",
            })
        })?;
        let after = observe_wddm_segment_windows(host_luid, wddm_timeout)?;

        Ok(LiveCanaryOutcome {
            host_luid,
            before,
            during,
            after,
            evidence,
            authority,
        })
    }

    fn alloc_fence(&mut self) -> u64 {
        let completed = self.get_completed_fence();
        if completed != FENCE_DEVICE_REMOVED_SENTINEL {
            self.next_fence = self.next_fence.max(completed.saturating_add(1));
        }
        let val = self.next_fence;
        self.next_fence = self.next_fence.saturating_add(1);
        val
    }

    fn wait_fence(&self, target: u64, deadline: Instant) -> Result<(), DeviceError> {
        loop {
            let done = self.get_completed_fence();
            if done == FENCE_DEVICE_REMOVED_SENTINEL {
                return Err(DeviceError::DeviceRemoved);
            }
            if done >= target {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(DeviceError::DeadlineExceeded);
            }
            std::thread::sleep(FENCE_POLL_SLEEP);
        }
    }

    fn execute_and_signal(&self, fence_value: u64) -> Result<(), DeviceError> {
        unsafe {
            let close: unsafe extern "C" fn(*mut c_void) -> i32 =
                core::mem::transmute(self.cmd_list.vtbl_entry(D3D12_CMDLIST_SLOT_CLOSE));
            check_hresult("CommandList::Close", close(self.cmd_list.as_ptr()))?;

            let exec: unsafe extern "C" fn(*mut c_void, u32, *const *mut c_void) =
                core::mem::transmute(
                    self.queue
                        .vtbl_entry(D3D12_QUEUE_SLOT_EXECUTE_COMMAND_LISTS),
                );
            let lists = [self.cmd_list.as_ptr()];
            exec(self.queue.as_ptr(), 1, lists.as_ptr());

            let signal: unsafe extern "C" fn(*mut c_void, *mut c_void, u64) -> i32 =
                core::mem::transmute(self.queue.vtbl_entry(D3D12_QUEUE_SLOT_SIGNAL));
            check_hresult(
                "CommandQueue::Signal",
                signal(self.queue.as_ptr(), self.fence.as_ptr(), fence_value),
            )?;
        }
        Ok(())
    }
}

impl D3d12BackendOps for LiveD3d12Backend {
    fn create_default_buffer(&mut self, bytes: usize) -> Result<u64, DeviceError> {
        if bytes == 0 {
            return Err(DeviceError::InvalidRange);
        }
        let resource = create_buffer_raw(
            &self.device,
            D3D12_HEAP_TYPE_DEFAULT,
            bytes,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COMMON,
        )?;
        let handle = self.next_handle;
        self.next_handle = self.next_handle.saturating_add(1);
        self.buffers.insert(
            handle,
            AllocatedBuffer {
                resource,
                len: bytes,
            },
        );
        Ok(handle)
    }

    fn destroy_default_buffer(&mut self, handle: u64) {
        let _ = self.buffers.remove(&handle);
    }

    fn submit_upload_slice(
        &mut self,
        handle: u64,
        offset: u64,
        src: &[u8],
        fence_value: u64,
    ) -> Result<(), DeviceError> {
        if src.len() > STAGING_UPLOAD_BYTES {
            return Err(DeviceError::InvalidRange);
        }
        let target = self.buffers.get(&handle).ok_or(DeviceError::InvalidRange)?;
        if offset.saturating_add(src.len() as u64) > target.len as u64 {
            return Err(DeviceError::InvalidRange);
        }
        map_write(&self.upload_staging, src)?;

        unsafe {
            let reset_cl: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32 =
                core::mem::transmute(self.cmd_list.vtbl_entry(D3D12_CMDLIST_SLOT_RESET));
            check_hresult(
                "CommandList::Reset",
                reset_cl(self.cmd_list.as_ptr(), self.cmd_alloc.as_ptr(), null_mut()),
            )?;

            let copy_buf: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                u64,
                *mut c_void,
                u64,
                u64,
            ) = core::mem::transmute(
                self.cmd_list
                    .vtbl_entry(D3D12_CMDLIST_SLOT_COPY_BUFFER_REGION),
            );
            copy_buf(
                self.cmd_list.as_ptr(),
                target.resource.as_ptr(),
                offset,
                self.upload_staging.as_ptr(),
                0,
                src.len() as u64,
            );
        }
        self.execute_and_signal(fence_value)
    }

    fn submit_readback_slice(
        &mut self,
        handle: u64,
        offset: u64,
        len: usize,
        fence_value: u64,
    ) -> Result<(), DeviceError> {
        if len > STAGING_READBACK_BYTES {
            return Err(DeviceError::InvalidRange);
        }
        let target = self.buffers.get(&handle).ok_or(DeviceError::InvalidRange)?;
        if offset.saturating_add(len as u64) > target.len as u64 {
            return Err(DeviceError::InvalidRange);
        }
        self.readback_len = len;
        unsafe {
            let reset_cl: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32 =
                core::mem::transmute(self.cmd_list.vtbl_entry(D3D12_CMDLIST_SLOT_RESET));
            check_hresult(
                "CommandList::Reset",
                reset_cl(self.cmd_list.as_ptr(), self.cmd_alloc.as_ptr(), null_mut()),
            )?;
            let copy_buf: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                u64,
                *mut c_void,
                u64,
                u64,
            ) = core::mem::transmute(
                self.cmd_list
                    .vtbl_entry(D3D12_CMDLIST_SLOT_COPY_BUFFER_REGION),
            );
            copy_buf(
                self.cmd_list.as_ptr(),
                self.readback_staging.as_ptr(),
                0,
                target.resource.as_ptr(),
                offset,
                len as u64,
            );
        }
        self.execute_and_signal(fence_value)
    }

    fn copy_readback_bytes(&mut self, dst: &mut [u8]) -> Result<(), DeviceError> {
        if dst.len() != self.readback_len || dst.len() > STAGING_READBACK_BYTES {
            return Err(DeviceError::InvalidRange);
        }
        map_read(&self.readback_staging, dst)
    }

    fn get_completed_fence(&self) -> u64 {
        // SAFETY: `self.fence` is an owned `ID3D12Fence`; slot 8 is `GetCompletedValue`.
        unsafe {
            let get_val: unsafe extern "C" fn(*mut c_void) -> u64 =
                core::mem::transmute(self.fence.vtbl_entry(D3D12_FENCE_SLOT_GET_COMPLETED_VALUE));
            get_val(self.fence.as_ptr())
        }
    }

    fn reset_command_allocator(&mut self) -> Result<(), DeviceError> {
        // SAFETY: caller verified fence completion before resetting command allocator.
        unsafe {
            let reset: unsafe extern "C" fn(*mut c_void) -> i32 =
                core::mem::transmute(self.cmd_alloc.vtbl_entry(D3D12_ALLOCATOR_SLOT_RESET));
            check_hresult("CommandAllocator::Reset", reset(self.cmd_alloc.as_ptr()))
        }
    }

    fn mem_info(&self) -> Result<(u64, u64), DeviceError> {
        let local = self.query_dxcore_memory_budget(DXCORE_SEGMENT_GROUP_LOCAL)?;
        Ok((local.budget, local.current_usage))
    }
}

fn create_buffer_raw(
    device: &ComPtr,
    heap_type: u32,
    bytes: usize,
    flags: u32,
    initial_state: u32,
) -> Result<ComPtr, DeviceError> {
    let heap = D3d12HeapProperties {
        heap_type,
        cpu_page_property: 0,
        memory_pool_preference: 0,
        creation_node_mask: 0,
        visible_node_mask: 0,
    };
    let desc = D3d12ResourceDesc {
        dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        _pad0: 0,
        alignment: 0,
        width: bytes as u64,
        height: 1,
        depth_or_array_size: 1,
        mip_levels: 1,
        format: 0,
        sample_count: 1,
        sample_quality: 0,
        layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        flags,
        _pad1: 0,
    };
    // SAFETY: `device` is an owned `ID3D12Device`; slot 27 is `CreateCommittedResource`.
    unsafe {
        let create_res: unsafe extern "C" fn(
            *mut c_void,
            *const D3d12HeapProperties,
            u32,
            *const D3d12ResourceDesc,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> i32 =
            core::mem::transmute(device.vtbl_entry(D3D12_DEVICE_SLOT_CREATE_COMMITTED_RESOURCE));
        let mut raw = null_mut();
        let hr = create_res(
            device.as_ptr(),
            &heap,
            0,
            &desc,
            initial_state,
            null(),
            &IID_ID3D12_RESOURCE,
            &mut raw,
        );
        check_hresult("CreateCommittedResource", hr)?;
        ComPtr::from_raw(raw, "d3d12_resource_null")
    }
}

fn map_write(resource: &ComPtr, src: &[u8]) -> Result<(), DeviceError> {
    let read_none = D3d12Range { begin: 0, end: 0 };
    let written = D3d12Range {
        begin: 0,
        end: src.len(),
    };
    // SAFETY: upload staging resource is uniquely borrowed through `&mut self` before GPU submit.
    unsafe {
        let map: unsafe extern "C" fn(
            *mut c_void,
            u32,
            *const D3d12Range,
            *mut *mut c_void,
        ) -> i32 = core::mem::transmute(resource.vtbl_entry(D3D12_RESOURCE_SLOT_MAP));
        let unmap: unsafe extern "C" fn(*mut c_void, u32, *const D3d12Range) =
            core::mem::transmute(resource.vtbl_entry(D3D12_RESOURCE_SLOT_UNMAP));
        let mut mapped = null_mut();
        check_hresult(
            "Resource::Map(upload)",
            map(resource.as_ptr(), 0, &read_none, &mut mapped),
        )?;
        if mapped.is_null() {
            return Err(DeviceError::Unavailable("map_upload_null"));
        }
        core::ptr::copy_nonoverlapping(src.as_ptr(), mapped.cast::<u8>(), src.len());
        unmap(resource.as_ptr(), 0, &written);
    }
    Ok(())
}

fn map_read(resource: &ComPtr, dst: &mut [u8]) -> Result<(), DeviceError> {
    let read_range = D3d12Range {
        begin: 0,
        end: dst.len(),
    };
    let written_none = D3d12Range { begin: 0, end: 0 };
    // SAFETY: readback staging resource is uniquely borrowed after fence completion.
    unsafe {
        let map: unsafe extern "C" fn(
            *mut c_void,
            u32,
            *const D3d12Range,
            *mut *mut c_void,
        ) -> i32 = core::mem::transmute(resource.vtbl_entry(D3D12_RESOURCE_SLOT_MAP));
        let unmap: unsafe extern "C" fn(*mut c_void, u32, *const D3d12Range) =
            core::mem::transmute(resource.vtbl_entry(D3D12_RESOURCE_SLOT_UNMAP));
        let mut mapped = null_mut();
        check_hresult(
            "Resource::Map(readback)",
            map(resource.as_ptr(), 0, &read_range, &mut mapped),
        )?;
        if mapped.is_null() {
            return Err(DeviceError::Unavailable("map_readback_null"));
        }
        core::ptr::copy_nonoverlapping(mapped.cast::<u8>(), dst.as_mut_ptr(), dst.len());
        unmap(resource.as_ptr(), 0, &written_none);
    }
    Ok(())
}

/// Default canary helper convenience wrapper using `DEFAULT_WDDM_PROBE_TIMEOUT`.
pub fn run_default_placement_canary(
    backend: &mut LiveD3d12Backend,
    dedicated_total_bytes: u64,
) -> Result<LiveCanaryOutcome, DeviceError> {
    backend.run_placement_canary(dedicated_total_bytes, DEFAULT_WDDM_PROBE_TIMEOUT)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use crate::AdapterLuid;

    #[test]
    fn refuses_invalid_luid_and_expired_deadline() {
        let bad_node = GuestNode {
            adapter_luid: AdapterLuid { low: 0, high: 0 },
            physical_adapter_index: 0,
            adapter_interface_id: None,
        };
        assert_eq!(
            LiveD3d12Backend::open_for_node(bad_node, Instant::now() + Duration::from_secs(1))
                .err(),
            Some(DeviceError::InvalidRange)
        );
        let expired_node = GuestNode {
            adapter_luid: AdapterLuid { low: 1, high: 0 },
            physical_adapter_index: 0,
            adapter_interface_id: None,
        };
        assert_eq!(
            LiveD3d12Backend::open_for_node(
                expired_node,
                Instant::now() - Duration::from_millis(1)
            )
            .err(),
            Some(DeviceError::DeadlineExceeded)
        );
    }
}
