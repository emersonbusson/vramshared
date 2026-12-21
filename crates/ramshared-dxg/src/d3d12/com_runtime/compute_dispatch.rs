// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/d3d12/com_runtime/compute_dispatch.rs
//! DirectX 12 HLSL `cs_6_0` DXIL compute pipeline initialization and batch
//! LZ4/CRC32 dispatch for [`LiveD3d12Backend`].

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::time::Instant;

use ramshared_vram::PAGE_BYTES;

use super::{ComPtr, LiveD3d12Backend, create_buffer_raw, map_read, map_write};
use crate::d3d12::DeviceError;
use crate::d3d12::com_abi::*;
use crate::d3d12::compute_lz4::{
    ComputeDispatchOps, ComputePageMeta, EMBEDDED_LZ4_COMPRESS_DXBC, EMBEDDED_LZ4_DECOMPRESS_DXBC,
    validate_embedded_dxbc_image,
};
use crate::d3d12::ffi::{
    D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD, D3d12BackendOps,
    Guid, check_hresult,
};

/// Dedicated compute batch buffer size (`64` pages * `4096 B` = `256 KiB`).
const COMPUTE_DATA_BYTES: usize = (MAX_COMPUTE_BATCH_PAGES as usize) * PAGE_BYTES;
/// Dedicated compute metadata buffer size (`64` pages * `16 B` = `1024 B`, aligned up to `64 KiB`).
const COMPUTE_META_ALLOC_BYTES: usize = 64 * 1024;

pub(super) struct ComputePipelines {
    // Field drop order (FIFO): buffers -> PSOs -> root signature.
    meta_readback: ComPtr,
    meta_upload: ComPtr,
    meta_gpu: ComPtr,
    dst_gpu: ComPtr,
    src_gpu: ComPtr,
    decompress_pso: ComPtr,
    compress_pso: ComPtr,
    root_signature: ComPtr,
}

impl LiveD3d12Backend {
    /// Lazily initializes the HLSL `cs_6_0` DXIL root signature, PSOs, and compute scratch buffers.
    pub fn init_compute_pipelines(&mut self) -> Result<(), DeviceError> {
        if self.compute.is_some() {
            return Ok(());
        }
        if !validate_embedded_dxbc_image(EMBEDDED_LZ4_COMPRESS_DXBC)
            || !validate_embedded_dxbc_image(EMBEDDED_LZ4_DECOMPRESS_DXBC)
        {
            return Err(DeviceError::AbiMismatch("invalid_embedded_dxil"));
        }

        let params = [
            D3d12RootParameter::constants(0, 0, 1),
            D3d12RootParameter::srv(0, 0),
            D3d12RootParameter::uav(0, 0),
            D3d12RootParameter::uav(1, 0),
        ];
        let rs_desc = D3d12RootSignatureDesc {
            num_parameters: params.len() as u32,
            _pad0: 0,
            p_parameters: params.as_ptr(),
            num_static_samplers: 0,
            _pad1: 0,
            p_static_samplers: null(),
            flags: 0,
            _pad2: 0,
        };

        let rs_blob = unsafe {
            let serialize: unsafe extern "C" fn(
                *const D3d12RootSignatureDesc,
                u32,
                *mut *mut c_void,
                *mut *mut c_void,
            ) -> i32 = core::mem::transmute(self.bindings.d3d12_serialize_root_signature.as_ptr());
            let mut blob_raw = null_mut();
            let mut err_raw = null_mut();
            let hr = serialize(
                &rs_desc,
                D3D_ROOT_SIGNATURE_VERSION_1_0,
                &mut blob_raw,
                &mut err_raw,
            );
            let _err_guard = if err_raw.is_null() {
                None
            } else {
                Some(ComPtr::from_raw(err_raw, "rs_err_blob")?)
            };
            check_hresult("D3D12SerializeRootSignature", hr)?;
            ComPtr::from_raw(blob_raw, "rs_blob_null")?
        };

        let (blob_ptr, blob_len) = unsafe {
            let get_ptr: unsafe extern "C" fn(*mut c_void) -> *const c_void =
                core::mem::transmute(rs_blob.vtbl_entry(D3D_BLOB_SLOT_GET_BUFFER_POINTER));
            let get_sz: unsafe extern "C" fn(*mut c_void) -> usize =
                core::mem::transmute(rs_blob.vtbl_entry(D3D_BLOB_SLOT_GET_BUFFER_SIZE));
            (get_ptr(rs_blob.as_ptr()), get_sz(rs_blob.as_ptr()))
        };

        let root_signature = unsafe {
            let create_rs: unsafe extern "C" fn(
                *mut c_void,
                u32,
                *const c_void,
                usize,
                *const Guid,
                *mut *mut c_void,
            ) -> i32 = core::mem::transmute(
                self.device
                    .vtbl_entry(D3D12_DEVICE_SLOT_CREATE_ROOT_SIGNATURE),
            );
            let mut raw = null_mut();
            let hr = create_rs(
                self.device.as_ptr(),
                0,
                blob_ptr,
                blob_len,
                &IID_ID3D12_ROOT_SIGNATURE,
                &mut raw,
            );
            check_hresult("CreateRootSignature", hr)?;
            ComPtr::from_raw(raw, "d3d12_root_sig_null")?
        };

        let compress_pso =
            create_compute_pso(&self.device, &root_signature, EMBEDDED_LZ4_COMPRESS_DXBC)?;
        let decompress_pso =
            create_compute_pso(&self.device, &root_signature, EMBEDDED_LZ4_DECOMPRESS_DXBC)?;

        let src_gpu = create_buffer_raw(
            &self.device,
            D3D12_HEAP_TYPE_DEFAULT,
            COMPUTE_DATA_BYTES,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COMMON,
        )?;
        let dst_gpu = create_buffer_raw(
            &self.device,
            D3D12_HEAP_TYPE_DEFAULT,
            COMPUTE_DATA_BYTES,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        )?;
        let meta_gpu = create_buffer_raw(
            &self.device,
            D3D12_HEAP_TYPE_DEFAULT,
            COMPUTE_META_ALLOC_BYTES,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        )?;
        let meta_upload = create_buffer_raw(
            &self.device,
            D3D12_HEAP_TYPE_UPLOAD,
            COMPUTE_META_ALLOC_BYTES,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        let meta_readback = create_buffer_raw(
            &self.device,
            D3D12_HEAP_TYPE_READBACK,
            COMPUTE_META_ALLOC_BYTES,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;

        self.compute = Some(ComputePipelines {
            meta_readback,
            meta_upload,
            meta_gpu,
            dst_gpu,
            src_gpu,
            decompress_pso,
            compress_pso,
            root_signature,
        });
        Ok(())
    }
}

impl ComputeDispatchOps for LiveD3d12Backend {
    fn alloc_slab(&mut self, bytes: usize) -> Result<u64, DeviceError> {
        self.create_default_buffer(bytes)
    }

    fn free_slab(&mut self, handle: u64) {
        self.destroy_default_buffer(handle);
    }

    fn dispatch_compress_batch(
        &mut self,
        pages: &[[u8; PAGE_BYTES]],
        out_payloads: &mut [[u8; PAGE_BYTES]],
        out_meta: &mut [ComputePageMeta],
        deadline: Instant,
    ) -> Result<(), DeviceError> {
        let (pages_u32, data_bytes, meta_bytes) =
            validate_compute_dispatch_bounds(pages.len(), PAGE_BYTES)?;
        if out_payloads.len() < pages.len() || out_meta.len() < pages.len() {
            return Err(DeviceError::InvalidRange);
        }
        self.init_compute_pipelines()?;

        let mut flat_in = Vec::with_capacity(data_bytes);
        for page in pages {
            flat_in.extend_from_slice(page);
        }
        map_write(&self.upload_staging, &flat_in)?;

        let fence_val = self.alloc_fence();
        let cp = self
            .compute
            .as_ref()
            .ok_or(DeviceError::Unavailable("compute_pipelines_missing"))?;
        record_and_dispatch_compute(
            &self.cmd_alloc,
            &self.cmd_list,
            &cp.root_signature,
            &cp.compress_pso,
            &self.upload_staging,
            &self.readback_staging,
            &cp.src_gpu,
            &cp.dst_gpu,
            &cp.meta_gpu,
            None,
            &cp.meta_readback,
            pages_u32,
            data_bytes,
            meta_bytes,
        )?;
        self.execute_and_signal(fence_val)?;
        self.wait_fence(fence_val, deadline)?;
        self.reset_command_allocator()?;

        let mut flat_out = vec![0u8; data_bytes];
        map_read(&self.readback_staging, &mut flat_out)?;
        let cp = self
            .compute
            .as_ref()
            .ok_or(DeviceError::Unavailable("compute_pipelines_missing"))?;
        let mut raw_meta = vec![0u8; meta_bytes];
        map_read(&cp.meta_readback, &mut raw_meta)?;

        for i in 0..pages.len() {
            let p_off = i * PAGE_BYTES;
            out_payloads[i].copy_from_slice(&flat_out[p_off..p_off + PAGE_BYTES]);
            let m_off = i * COMPUTE_PAGE_META_BYTES;
            out_meta[i] = ComputePageMeta::from_le_bytes(&raw_meta[m_off..m_off + 16])
                .ok_or(DeviceError::AbiMismatch("meta_readback_truncated"))?;
        }
        Ok(())
    }

    fn dispatch_decompress_batch(
        &mut self,
        payloads: &[[u8; PAGE_BYTES]],
        meta_in_out: &mut [ComputePageMeta],
        out_pages: &mut [[u8; PAGE_BYTES]],
        deadline: Instant,
    ) -> Result<(), DeviceError> {
        let (pages_u32, data_bytes, meta_bytes) =
            validate_compute_dispatch_bounds(payloads.len(), PAGE_BYTES)?;
        if meta_in_out.len() < payloads.len() || out_pages.len() < payloads.len() {
            return Err(DeviceError::InvalidRange);
        }
        self.init_compute_pipelines()?;

        let mut flat_in = Vec::with_capacity(data_bytes);
        for p in payloads {
            flat_in.extend_from_slice(p);
        }
        let mut flat_meta = Vec::with_capacity(meta_bytes);
        for m in meta_in_out.iter().take(payloads.len()) {
            flat_meta.extend_from_slice(&m.to_le_bytes());
        }
        map_write(&self.upload_staging, &flat_in)?;
        let fence_val = self.alloc_fence();
        let cp = self
            .compute
            .as_ref()
            .ok_or(DeviceError::Unavailable("compute_pipelines_missing"))?;
        map_write(&cp.meta_upload, &flat_meta)?;
        record_and_dispatch_compute(
            &self.cmd_alloc,
            &self.cmd_list,
            &cp.root_signature,
            &cp.decompress_pso,
            &self.upload_staging,
            &self.readback_staging,
            &cp.src_gpu,
            &cp.dst_gpu,
            &cp.meta_gpu,
            Some(&cp.meta_upload),
            &cp.meta_readback,
            pages_u32,
            data_bytes,
            meta_bytes,
        )?;
        self.execute_and_signal(fence_val)?;
        self.wait_fence(fence_val, deadline)?;
        self.reset_command_allocator()?;

        let mut flat_out = vec![0u8; data_bytes];
        map_read(&self.readback_staging, &mut flat_out)?;
        let cp = self
            .compute
            .as_ref()
            .ok_or(DeviceError::Unavailable("compute_pipelines_missing"))?;
        let mut raw_meta = vec![0u8; meta_bytes];
        map_read(&cp.meta_readback, &mut raw_meta)?;

        for i in 0..payloads.len() {
            let p_off = i * PAGE_BYTES;
            out_pages[i].copy_from_slice(&flat_out[p_off..p_off + PAGE_BYTES]);
            let m_off = i * COMPUTE_PAGE_META_BYTES;
            meta_in_out[i] = ComputePageMeta::from_le_bytes(&raw_meta[m_off..m_off + 16])
                .ok_or(DeviceError::AbiMismatch("meta_readback_truncated"))?;
        }
        Ok(())
    }

    fn store_slab_bytes(
        &mut self,
        slab_handle: u64,
        offset: u64,
        bytes: &[u8],
        deadline: Instant,
    ) -> Result<(), DeviceError> {
        let fence_val = self.alloc_fence();
        self.submit_upload_slice(slab_handle, offset, bytes, fence_val)?;
        self.wait_fence(fence_val, deadline)?;
        self.reset_command_allocator()
    }

    fn load_slab_bytes(
        &mut self,
        slab_handle: u64,
        offset: u64,
        dst: &mut [u8],
        deadline: Instant,
    ) -> Result<(), DeviceError> {
        let fence_val = self.alloc_fence();
        self.submit_readback_slice(slab_handle, offset, dst.len(), fence_val)?;
        self.wait_fence(fence_val, deadline)?;
        self.reset_command_allocator()?;
        self.copy_readback_bytes(dst)
    }
}

fn create_compute_pso(
    device: &ComPtr,
    root_signature: &ComPtr,
    dxil: &[u8],
) -> Result<ComPtr, DeviceError> {
    let desc = D3d12ComputePipelineStateDesc {
        p_root_signature: root_signature.as_ptr(),
        cs: D3d12ShaderBytecode {
            p_shader_bytecode: dxil.as_ptr().cast::<c_void>(),
            bytecode_length: dxil.len(),
        },
        node_mask: 0,
        _pad0: 0,
        cached_pso: D3d12CachedPipelineState {
            p_cached_blob: null(),
            cached_blob_size_in_bytes: 0,
        },
        flags: 0,
        _pad1: 0,
    };
    // SAFETY: `device` is an owned `ID3D12Device`; slot 11 is `CreateComputePipelineState`.
    unsafe {
        let create_pso: unsafe extern "C" fn(
            *mut c_void,
            *const D3d12ComputePipelineStateDesc,
            *const Guid,
            *mut *mut c_void,
        ) -> i32 = core::mem::transmute(
            device.vtbl_entry(D3D12_DEVICE_SLOT_CREATE_COMPUTE_PIPELINE_STATE),
        );
        let mut raw = null_mut();
        let hr = create_pso(device.as_ptr(), &desc, &IID_ID3D12_PIPELINE_STATE, &mut raw);
        check_hresult("CreateComputePipelineState", hr)?;
        ComPtr::from_raw(raw, "d3d12_pso_null")
    }
}

fn gpu_va(resource: &ComPtr) -> u64 {
    // SAFETY: `resource` is an owned `ID3D12Resource`; slot 11 is `GetGPUVirtualAddress`.
    unsafe {
        let get_va: unsafe extern "C" fn(*mut c_void) -> u64 =
            core::mem::transmute(resource.vtbl_entry(D3D12_RESOURCE_SLOT_GET_GPU_VIRTUAL_ADDRESS));
        get_va(resource.as_ptr())
    }
}

#[allow(clippy::too_many_arguments)]
fn record_and_dispatch_compute(
    cmd_alloc: &ComPtr,
    cmd_list: &ComPtr,
    root_sig: &ComPtr,
    pso: &ComPtr,
    upload_staging: &ComPtr,
    readback_staging: &ComPtr,
    src_gpu: &ComPtr,
    dst_gpu: &ComPtr,
    meta_gpu: &ComPtr,
    meta_upload: Option<&ComPtr>,
    meta_readback: &ComPtr,
    pages_u32: u32,
    data_bytes: usize,
    meta_bytes: usize,
) -> Result<(), DeviceError> {
    // SAFETY: single-thread command list recording against uniquely owned compute resources.
    unsafe {
        let reset_cl: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32 =
            core::mem::transmute(cmd_list.vtbl_entry(D3D12_CMDLIST_SLOT_RESET));
        check_hresult(
            "CommandList::Reset(compute)",
            reset_cl(cmd_list.as_ptr(), cmd_alloc.as_ptr(), pso.as_ptr()),
        )?;

        let copy_buf: unsafe extern "C" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) =
            core::mem::transmute(cmd_list.vtbl_entry(D3D12_CMDLIST_SLOT_COPY_BUFFER_REGION));
        let barrier: unsafe extern "C" fn(*mut c_void, u32, *const D3d12ResourceBarrier) =
            core::mem::transmute(cmd_list.vtbl_entry(D3D12_CMDLIST_SLOT_RESOURCE_BARRIER));
        let set_rs: unsafe extern "C" fn(*mut c_void, *mut c_void) = core::mem::transmute(
            cmd_list.vtbl_entry(D3D12_CMDLIST_SLOT_SET_COMPUTE_ROOT_SIGNATURE),
        );
        let set_pso: unsafe extern "C" fn(*mut c_void, *mut c_void) =
            core::mem::transmute(cmd_list.vtbl_entry(D3D12_CMDLIST_SLOT_SET_PIPELINE_STATE));
        let set_const: unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void, u32) =
            core::mem::transmute(
                cmd_list.vtbl_entry(D3D12_CMDLIST_SLOT_SET_COMPUTE_ROOT_32BIT_CONSTANTS),
            );
        let set_srv: unsafe extern "C" fn(*mut c_void, u32, u64) =
            core::mem::transmute(cmd_list.vtbl_entry(D3D12_CMDLIST_SLOT_SET_COMPUTE_ROOT_SRV));
        let set_uav: unsafe extern "C" fn(*mut c_void, u32, u64) =
            core::mem::transmute(cmd_list.vtbl_entry(D3D12_CMDLIST_SLOT_SET_COMPUTE_ROOT_UAV));
        let dispatch: unsafe extern "C" fn(*mut c_void, u32, u32, u32) =
            core::mem::transmute(cmd_list.vtbl_entry(D3D12_CMDLIST_SLOT_DISPATCH));

        copy_buf(
            cmd_list.as_ptr(),
            src_gpu.as_ptr(),
            0,
            upload_staging.as_ptr(),
            0,
            data_bytes as u64,
        );
        if let Some(m_up) = meta_upload {
            copy_buf(
                cmd_list.as_ptr(),
                meta_gpu.as_ptr(),
                0,
                m_up.as_ptr(),
                0,
                meta_bytes as u64,
            );
        }

        let mut pre = Vec::with_capacity(2);
        pre.push(D3d12ResourceBarrier::transition(
            src_gpu.as_ptr(),
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        ));
        if meta_upload.is_some() {
            pre.push(D3d12ResourceBarrier::transition(
                meta_gpu.as_ptr(),
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ));
        }
        barrier(cmd_list.as_ptr(), pre.len() as u32, pre.as_ptr());

        set_rs(cmd_list.as_ptr(), root_sig.as_ptr());
        set_pso(cmd_list.as_ptr(), pso.as_ptr());
        set_const(
            cmd_list.as_ptr(),
            0,
            1,
            (&pages_u32 as *const u32).cast::<c_void>(),
            0,
        );
        set_srv(cmd_list.as_ptr(), 1, gpu_va(src_gpu));
        set_uav(cmd_list.as_ptr(), 2, gpu_va(dst_gpu));
        set_uav(cmd_list.as_ptr(), 3, gpu_va(meta_gpu));
        dispatch(cmd_list.as_ptr(), pages_u32, 1, 1);

        let post = [
            D3d12ResourceBarrier::transition(
                dst_gpu.as_ptr(),
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            ),
            D3d12ResourceBarrier::transition(
                meta_gpu.as_ptr(),
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            ),
        ];
        barrier(cmd_list.as_ptr(), post.len() as u32, post.as_ptr());

        copy_buf(
            cmd_list.as_ptr(),
            readback_staging.as_ptr(),
            0,
            dst_gpu.as_ptr(),
            0,
            data_bytes as u64,
        );
        copy_buf(
            cmd_list.as_ptr(),
            meta_readback.as_ptr(),
            0,
            meta_gpu.as_ptr(),
            0,
            meta_bytes as u64,
        );

        let reset_states = [
            D3d12ResourceBarrier::transition(
                src_gpu.as_ptr(),
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            ),
            D3d12ResourceBarrier::transition(
                dst_gpu.as_ptr(),
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            ),
            D3d12ResourceBarrier::transition(
                meta_gpu.as_ptr(),
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            ),
        ];
        barrier(
            cmd_list.as_ptr(),
            reset_states.len() as u32,
            reset_states.as_ptr(),
        );
    }
    Ok(())
}
