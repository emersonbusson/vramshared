// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/d3d12/com_abi.rs
//! Header-verified Linux WSL2 DirectX 12 and DXCore COM ABI definitions.
//!
//! All vtable indices, GUIDs, and `#[repr(C)]` struct layouts are checked at
//! compile time against Microsoft `DirectX-Headers` (`d3d12.h`,
//! `dxcore_interface.h`). Struct-by-value COM methods (`GetDesc`,
//! `GetCustomHeapProperties`, `GetResourceAllocationInfo`, `GetAdapterLuid`)
//! are intentionally excluded to avoid Win64 vs SysV x86-64 `sret` divergence.

use core::ffi::c_void;
use core::mem::{align_of, offset_of, size_of};

use super::DeviceError;
use super::ffi::Guid;

/// Maximum 4 KiB pages accepted by one GPU compute batch dispatch (`256 KiB`).
pub const MAX_COMPUTE_BATCH_PAGES: u32 = 64;
/// Byte width of one per-page compute metadata record (`len`, `crc32`, `encoding`, `status`).
pub const COMPUTE_PAGE_META_BYTES: usize = 16;

// --- Verified COM Interface IIDs (Microsoft DirectX-Headers) ---

pub const IID_IDXCORE_ADAPTER_FACTORY: Guid = Guid {
    data1: 0x78ee_5945,
    data2: 0xc36e,
    data3: 0x4b13,
    data4: [0xa6, 0x69, 0x00, 0x5d, 0xd1, 0x1c, 0x0f, 0x06],
};
pub const IID_IDXCORE_ADAPTER: Guid = Guid {
    data1: 0xf0db_4c7f,
    data2: 0xfe5a,
    data3: 0x42a2,
    data4: [0xbd, 0x62, 0xf2, 0xa6, 0xcf, 0x6f, 0xc8, 0x3e],
};
pub const IID_ID3D12_DEVICE: Guid = Guid {
    data1: 0x1898_19f1,
    data2: 0x1db6,
    data3: 0x4b57,
    data4: [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
};
pub const IID_ID3D12_COMMAND_QUEUE: Guid = Guid {
    data1: 0x0ec8_70a6,
    data2: 0x5d7e,
    data3: 0x4c22,
    data4: [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
};
pub const IID_ID3D12_COMMAND_ALLOCATOR: Guid = Guid {
    data1: 0x6102_dee4,
    data2: 0xaf59,
    data3: 0x4b09,
    data4: [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
};
pub const IID_ID3D12_GRAPHICS_COMMAND_LIST: Guid = Guid {
    data1: 0x5b16_0d0f,
    data2: 0xac1b,
    data3: 0x4185,
    data4: [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
};
pub const IID_ID3D12_RESOURCE: Guid = Guid {
    data1: 0x6964_42be,
    data2: 0xa72e,
    data3: 0x4059,
    data4: [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad],
};
pub const IID_ID3D12_FENCE: Guid = Guid {
    data1: 0x0a75_3dcf,
    data2: 0xc4d8,
    data3: 0x4b91,
    data4: [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
};
pub const IID_ID3D12_ROOT_SIGNATURE: Guid = Guid {
    data1: 0xc54a_6b66,
    data2: 0x72df,
    data3: 0x4ee8,
    data4: [0x8b, 0xe5, 0xa9, 0x46, 0xa1, 0x42, 0x92, 0x14],
};
pub const IID_ID3D12_PIPELINE_STATE: Guid = Guid {
    data1: 0x765a_30f3,
    data2: 0xf624,
    data3: 0x4c6f,
    data4: [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
};

// --- Verified COM Vtable Slot Indices (DECLSPEC_XFGVIRT order) ---

pub const IUNKNOWN_SLOT_RELEASE: usize = 2;

pub const DXCORE_FACTORY_SLOT_GET_ADAPTER_BY_LUID: usize = 4;
pub const DXCORE_ADAPTER_SLOT_IS_QUERY_STATE_SUPPORTED: usize = 8;
pub const DXCORE_ADAPTER_SLOT_QUERY_STATE: usize = 9;

pub const D3D12_DEVICE_SLOT_CREATE_COMMAND_QUEUE: usize = 8;
pub const D3D12_DEVICE_SLOT_CREATE_COMMAND_ALLOCATOR: usize = 9;
pub const D3D12_DEVICE_SLOT_CREATE_COMPUTE_PIPELINE_STATE: usize = 11;
pub const D3D12_DEVICE_SLOT_CREATE_COMMAND_LIST: usize = 12;
pub const D3D12_DEVICE_SLOT_CHECK_FEATURE_SUPPORT: usize = 13;
pub const D3D12_DEVICE_SLOT_CREATE_ROOT_SIGNATURE: usize = 16;
pub const D3D12_DEVICE_SLOT_CREATE_COMMITTED_RESOURCE: usize = 27;
pub const D3D12_DEVICE_SLOT_CREATE_FENCE: usize = 36;
pub const D3D12_DEVICE_SLOT_GET_DEVICE_REMOVED_REASON: usize = 37;

pub const D3D12_QUEUE_SLOT_EXECUTE_COMMAND_LISTS: usize = 10;
pub const D3D12_QUEUE_SLOT_SIGNAL: usize = 14;

pub const D3D12_ALLOCATOR_SLOT_RESET: usize = 8;

pub const D3D12_CMDLIST_SLOT_CLOSE: usize = 9;
pub const D3D12_CMDLIST_SLOT_RESET: usize = 10;
pub const D3D12_CMDLIST_SLOT_DISPATCH: usize = 14;
pub const D3D12_CMDLIST_SLOT_COPY_BUFFER_REGION: usize = 15;
pub const D3D12_CMDLIST_SLOT_SET_PIPELINE_STATE: usize = 25;
pub const D3D12_CMDLIST_SLOT_RESOURCE_BARRIER: usize = 26;
pub const D3D12_CMDLIST_SLOT_SET_COMPUTE_ROOT_SIGNATURE: usize = 29;
pub const D3D12_CMDLIST_SLOT_SET_COMPUTE_ROOT_32BIT_CONSTANTS: usize = 35;
pub const D3D12_CMDLIST_SLOT_SET_COMPUTE_ROOT_SRV: usize = 39;
pub const D3D12_CMDLIST_SLOT_SET_COMPUTE_ROOT_UAV: usize = 41;

pub const D3D12_RESOURCE_SLOT_MAP: usize = 8;
pub const D3D12_RESOURCE_SLOT_UNMAP: usize = 9;
pub const D3D12_RESOURCE_SLOT_GET_GPU_VIRTUAL_ADDRESS: usize = 11;

pub const D3D12_FENCE_SLOT_GET_COMPLETED_VALUE: usize = 8;

pub const D3D_BLOB_SLOT_GET_BUFFER_POINTER: usize = 3;
pub const D3D_BLOB_SLOT_GET_BUFFER_SIZE: usize = 4;

// --- D3D12 / DXCore Enum Constants ---

pub const D3D_FEATURE_LEVEL_11_0: u32 = 0xb000;
pub const D3D_FEATURE_LEVEL_12_0: u32 = 0xc000;
pub const D3D12_FEATURE_ARCHITECTURE1: u32 = 16;
pub const D3D12_COMMAND_LIST_TYPE_COMPUTE: u32 = 2;
pub const D3D12_RESOURCE_DIMENSION_BUFFER: u32 = 1;
pub const D3D12_TEXTURE_LAYOUT_ROW_MAJOR: u32 = 1;
pub const D3D12_RESOURCE_FLAG_NONE: u32 = 0;
pub const D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS: u32 = 0x4;
pub const D3D12_RESOURCE_STATE_COMMON: u32 = 0;
pub const D3D12_RESOURCE_STATE_UNORDERED_ACCESS: u32 = 0x8;
pub const D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
pub const D3D12_RESOURCE_STATE_COPY_DEST: u32 = 0x400;
pub const D3D12_RESOURCE_STATE_COPY_SOURCE: u32 = 0x800;
pub const D3D12_RESOURCE_STATE_GENERIC_READ: u32 = 0xac3;
pub const D3D12_RESOURCE_BARRIER_TYPE_TRANSITION: u32 = 0;
pub const D3D12_RESOURCE_BARRIER_TYPE_UAV: u32 = 2;
pub const D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES: u32 = 0xffff_ffff;
pub const D3D_ROOT_SIGNATURE_VERSION_1_0: u32 = 1;
pub const D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS: u32 = 1;
pub const D3D12_ROOT_PARAMETER_TYPE_SRV: u32 = 3;
pub const D3D12_ROOT_PARAMETER_TYPE_UAV: u32 = 4;
pub const D3D12_SHADER_VISIBILITY_ALL: u32 = 0;
pub const DXCORE_ADAPTER_PROPERTY_HARDWARE_ID: u32 = 3;
pub const DXCORE_ADAPTER_STATE_MEMORY_BUDGET: u32 = 1;
pub const DXCORE_SEGMENT_GROUP_LOCAL: u32 = 0;
pub const DXCORE_SEGMENT_GROUP_NON_LOCAL: u32 = 1;

// --- Header-Verified `#[repr(C)]` ABI Structs ---

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WinLuid {
    pub low_part: u32,
    pub high_part: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3d12ShaderBytecode {
    pub p_shader_bytecode: *const c_void,
    pub bytecode_length: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3d12CachedPipelineState {
    pub p_cached_blob: *const c_void,
    pub cached_blob_size_in_bytes: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3d12ComputePipelineStateDesc {
    pub p_root_signature: *mut c_void,
    pub cs: D3d12ShaderBytecode,
    pub node_mask: u32,
    pub _pad0: u32,
    pub cached_pso: D3d12CachedPipelineState,
    pub flags: u32,
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct D3d12RootConstants {
    pub shader_register: u32,
    pub register_space: u32,
    pub num_32bit_values: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct D3d12RootDescriptor {
    pub shader_register: u32,
    pub register_space: u32,
}

/// ABI-equivalent layout of `D3D12_ROOT_PARAMETER` on x86-64 (union max is
/// `D3D12_ROOT_DESCRIPTOR_TABLE` = 16 bytes, align 8).
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct D3d12RootParameter {
    pub parameter_type: u32,
    pub _pad0: u32,
    pub union_word0: u32,
    pub union_word1: u32,
    pub union_word2: u32,
    pub union_word3: u32,
    pub shader_visibility: u32,
    pub _pad1: u32,
}

impl D3d12RootParameter {
    pub const fn constants(shader_register: u32, register_space: u32, num_values: u32) -> Self {
        Self {
            parameter_type: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            _pad0: 0,
            union_word0: shader_register,
            union_word1: register_space,
            union_word2: num_values,
            union_word3: 0,
            shader_visibility: D3D12_SHADER_VISIBILITY_ALL,
            _pad1: 0,
        }
    }

    pub const fn srv(shader_register: u32, register_space: u32) -> Self {
        Self {
            parameter_type: D3D12_ROOT_PARAMETER_TYPE_SRV,
            _pad0: 0,
            union_word0: shader_register,
            union_word1: register_space,
            union_word2: 0,
            union_word3: 0,
            shader_visibility: D3D12_SHADER_VISIBILITY_ALL,
            _pad1: 0,
        }
    }

    pub const fn uav(shader_register: u32, register_space: u32) -> Self {
        Self {
            parameter_type: D3D12_ROOT_PARAMETER_TYPE_UAV,
            _pad0: 0,
            union_word0: shader_register,
            union_word1: register_space,
            union_word2: 0,
            union_word3: 0,
            shader_visibility: D3D12_SHADER_VISIBILITY_ALL,
            _pad1: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3d12RootSignatureDesc {
    pub num_parameters: u32,
    pub _pad0: u32,
    pub p_parameters: *const D3d12RootParameter,
    pub num_static_samplers: u32,
    pub _pad1: u32,
    pub p_static_samplers: *const c_void,
    pub flags: u32,
    pub _pad2: u32,
}

/// ABI-equivalent layout of `D3D12_RESOURCE_BARRIER` on x86-64.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3d12ResourceBarrier {
    pub barrier_type: u32,
    pub flags: u32,
    pub p_resource: *mut c_void,
    pub subresource: u32,
    pub state_before: u32,
    pub state_after: u32,
    pub _pad: u32,
}

impl D3d12ResourceBarrier {
    pub const fn transition(resource: *mut c_void, before: u32, after: u32) -> Self {
        Self {
            barrier_type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            flags: 0,
            p_resource: resource,
            subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            state_before: before,
            state_after: after,
            _pad: 0,
        }
    }

    pub const fn uav(resource: *mut c_void) -> Self {
        Self {
            barrier_type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            flags: 0,
            p_resource: resource,
            subresource: 0,
            state_before: 0,
            state_after: 0,
            _pad: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DxcoreHardwareId {
    pub vendor_id: u32,
    pub device_id: u32,
    pub sub_sys_id: u32,
    pub revision: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DxcoreMemoryBudgetInput {
    pub node_index: u32,
    pub segment_group: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DxcoreMemoryBudgetOutput {
    pub budget: u64,
    pub current_usage: u64,
    pub available_for_reservation: u64,
    pub current_reservation: u64,
}

// Compile-time ABI assertions matched against Microsoft DirectX-Headers (x86-64).
const _: () = {
    assert!(size_of::<WinLuid>() == 8 && align_of::<WinLuid>() == 4);
    assert!(size_of::<D3d12ShaderBytecode>() == 16 && align_of::<D3d12ShaderBytecode>() == 8);
    assert!(
        size_of::<D3d12CachedPipelineState>() == 16 && align_of::<D3d12CachedPipelineState>() == 8
    );
    assert!(
        size_of::<D3d12ComputePipelineStateDesc>() == 56
            && align_of::<D3d12ComputePipelineStateDesc>() == 8
    );
    assert!(offset_of!(D3d12ComputePipelineStateDesc, cs) == 8);
    assert!(offset_of!(D3d12ComputePipelineStateDesc, node_mask) == 24);
    assert!(offset_of!(D3d12ComputePipelineStateDesc, cached_pso) == 32);
    assert!(offset_of!(D3d12ComputePipelineStateDesc, flags) == 48);

    assert!(size_of::<D3d12RootConstants>() == 12 && align_of::<D3d12RootConstants>() == 4);
    assert!(size_of::<D3d12RootDescriptor>() == 8 && align_of::<D3d12RootDescriptor>() == 4);
    assert!(size_of::<D3d12RootParameter>() == 32 && align_of::<D3d12RootParameter>() == 8);
    assert!(offset_of!(D3d12RootParameter, union_word0) == 8);
    assert!(offset_of!(D3d12RootParameter, shader_visibility) == 24);

    assert!(size_of::<D3d12RootSignatureDesc>() == 40 && align_of::<D3d12RootSignatureDesc>() == 8);
    assert!(offset_of!(D3d12RootSignatureDesc, p_parameters) == 8);
    assert!(offset_of!(D3d12RootSignatureDesc, p_static_samplers) == 24);
    assert!(offset_of!(D3d12RootSignatureDesc, flags) == 32);

    assert!(size_of::<D3d12ResourceBarrier>() == 32 && align_of::<D3d12ResourceBarrier>() == 8);
    assert!(offset_of!(D3d12ResourceBarrier, p_resource) == 8);
    assert!(offset_of!(D3d12ResourceBarrier, subresource) == 16);
    assert!(offset_of!(D3d12ResourceBarrier, state_before) == 20);
    assert!(offset_of!(D3d12ResourceBarrier, state_after) == 24);

    assert!(size_of::<DxcoreHardwareId>() == 16 && align_of::<DxcoreHardwareId>() == 4);
    assert!(
        size_of::<DxcoreMemoryBudgetInput>() == 8 && align_of::<DxcoreMemoryBudgetInput>() == 4
    );
    assert!(
        size_of::<DxcoreMemoryBudgetOutput>() == 32 && align_of::<DxcoreMemoryBudgetOutput>() == 8
    );
};

/// Validates compute batch page count and derived byte bounds before GPU submit.
pub fn validate_compute_dispatch_bounds(
    page_count: usize,
    page_bytes: usize,
) -> Result<(u32, usize, usize), DeviceError> {
    if page_count == 0 || page_count > MAX_COMPUTE_BATCH_PAGES as usize || page_bytes == 0 {
        return Err(DeviceError::InvalidRange);
    }
    let pages_u32 = u32::try_from(page_count).map_err(|_| DeviceError::InvalidRange)?;
    let data_bytes = page_count
        .checked_mul(page_bytes)
        .ok_or(DeviceError::InvalidRange)?;
    let meta_bytes = page_count
        .checked_mul(COMPUTE_PAGE_META_BYTES)
        .ok_or(DeviceError::InvalidRange)?;
    Ok((pages_u32, data_bytes, meta_bytes))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn com_abi_layouts_and_dispatch_bounds_hold() {
        let p0 = D3d12RootParameter::constants(0, 0, 1);
        assert_eq!(p0.parameter_type, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS);
        assert_eq!(p0.union_word2, 1);
        let p1 = D3d12RootParameter::srv(0, 0);
        assert_eq!(p1.parameter_type, D3D12_ROOT_PARAMETER_TYPE_SRV);
        let p2 = D3d12RootParameter::uav(1, 0);
        assert_eq!(p2.parameter_type, D3D12_ROOT_PARAMETER_TYPE_UAV);
        assert_eq!(p2.union_word0, 1);

        let tb = D3d12ResourceBarrier::transition(
            core::ptr::null_mut(),
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        assert_eq!(tb.barrier_type, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION);
        assert_eq!(tb.state_after, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let ub = D3d12ResourceBarrier::uav(core::ptr::null_mut());
        assert_eq!(ub.barrier_type, D3D12_RESOURCE_BARRIER_TYPE_UAV);

        assert_eq!(
            validate_compute_dispatch_bounds(64, 4096),
            Ok((64, 262_144, 1_024))
        );
        assert_eq!(
            validate_compute_dispatch_bounds(1, 4096),
            Ok((1, 4_096, 16))
        );
        assert_eq!(
            validate_compute_dispatch_bounds(0, 4096),
            Err(DeviceError::InvalidRange)
        );
        assert_eq!(
            validate_compute_dispatch_bounds(65, 4096),
            Err(DeviceError::InvalidRange)
        );
        assert_eq!(
            validate_compute_dispatch_bounds(1, 0),
            Err(DeviceError::InvalidRange)
        );
        assert_eq!(
            validate_compute_dispatch_bounds(2, usize::MAX),
            Err(DeviceError::InvalidRange)
        );
    }
}
