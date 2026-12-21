// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/topology.rs
//! Scoped read-only `/dev/dxg` adapter topology discovery (`contract requirement`).
//!
//! Queries `GETSEGMENTSIZE(3)`, `ADAPTERREGISTRYINFO(8)`, `ADAPTERTYPE(15)` and
//! `VGPUINTERFACEID(79)` using C11-verified x86-64 WSL2 `d3dkmthk.h` layouts.
//! Every acquired adapter handle is closed exactly once on every exit path,
//! including mid-loop failure. Topology observation never grants allocation
//! authority or physical VRAM claims on UMA adapters.

use std::fs::{File, OpenOptions};
use std::mem::{align_of, offset_of, size_of};
use std::path::Path;

use crate::{
    AdapterLuid, AdapterLuidNamespace, BudgetQueryScope, DxgError, close_adapter,
    close_owned_infos, enumerate, ioctl_mut_allow_unsupported, open_error, query_adapter_interface,
    uapi, validate_adapter_infos,
};

pub const KMTQAITYPE_GETSEGMENTSIZE: u32 = 3;
pub const KMTQAITYPE_ADAPTERREGISTRYINFO: u32 = 8;
pub const KMTQAITYPE_ADAPTERTYPE: u32 = 15;

pub const REGISTRY_UTF16_LEN: usize = 260;
pub const MAX_DISPLAY_SCALARS: usize = 128;

pub const ADAPTER_TYPE_RENDER_SUPPORTED: u32 = 1 << 0;
pub const ADAPTER_TYPE_DISPLAY_SUPPORTED: u32 = 1 << 1;
pub const ADAPTER_TYPE_SOFTWARE_DEVICE: u32 = 1 << 2;
pub const ADAPTER_TYPE_HYBRID_DISCRETE: u32 = 1 << 4;
pub const ADAPTER_TYPE_HYBRID_INTEGRATED: u32 = 1 << 5;
pub const ADAPTER_TYPE_PARAVIRTUALIZED: u32 = 1 << 7;
pub const ADAPTER_TYPE_COMPUTE_ONLY: u32 = 1 << 11;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SegmentSizeInfo {
    pub dedicated_video_memory_size: u64,
    pub dedicated_system_memory_size: u64,
    pub shared_system_memory_size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdapterRegistryInfo {
    pub adapter_string: [u16; REGISTRY_UTF16_LEN],
    pub bios_string: [u16; REGISTRY_UTF16_LEN],
    pub dac_type: [u16; REGISTRY_UTF16_LEN],
    pub chip_type: [u16; REGISTRY_UTF16_LEN],
}

impl AdapterRegistryInfo {
    pub fn sentinel_filled() -> Self {
        Self {
            adapter_string: [u16::MAX; REGISTRY_UTF16_LEN],
            bios_string: [u16::MAX; REGISTRY_UTF16_LEN],
            dac_type: [u16::MAX; REGISTRY_UTF16_LEN],
            chip_type: [u16::MAX; REGISTRY_UTF16_LEN],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AdapterTypeFlags {
    pub value: u32,
}

impl AdapterTypeFlags {
    pub const fn render_supported(self) -> bool {
        (self.value & ADAPTER_TYPE_RENDER_SUPPORTED) != 0
    }
    pub const fn software_device(self) -> bool {
        (self.value & ADAPTER_TYPE_SOFTWARE_DEVICE) != 0
    }
    pub const fn hybrid_discrete(self) -> bool {
        (self.value & ADAPTER_TYPE_HYBRID_DISCRETE) != 0
    }
    pub const fn hybrid_integrated(self) -> bool {
        (self.value & ADAPTER_TYPE_HYBRID_INTEGRATED) != 0
    }
    pub const fn paravirtualized(self) -> bool {
        (self.value & ADAPTER_TYPE_PARAVIRTUALIZED) != 0
    }
    pub const fn compute_only(self) -> bool {
        (self.value & ADAPTER_TYPE_COMPUTE_ONLY) != 0
    }
}

// Compile-time ABI assertions verified against WSL2 6.18 d3dkmthk.h (`contract requirement`).
const _: () = {
    assert!(size_of::<SegmentSizeInfo>() == 24);
    assert!(align_of::<SegmentSizeInfo>() == 8);
    assert!(offset_of!(SegmentSizeInfo, dedicated_video_memory_size) == 0);
    assert!(offset_of!(SegmentSizeInfo, dedicated_system_memory_size) == 8);
    assert!(offset_of!(SegmentSizeInfo, shared_system_memory_size) == 16);

    assert!(size_of::<AdapterRegistryInfo>() == 2080);
    assert!(align_of::<AdapterRegistryInfo>() == 2);
    assert!(offset_of!(AdapterRegistryInfo, adapter_string) == 0);
    assert!(offset_of!(AdapterRegistryInfo, bios_string) == 520);
    assert!(offset_of!(AdapterRegistryInfo, dac_type) == 1040);
    assert!(offset_of!(AdapterRegistryInfo, chip_type) == 1560);

    assert!(size_of::<AdapterTypeFlags>() == 4);
    assert!(align_of::<AdapterTypeFlags>() == 4);

    assert!(size_of::<uapi::QueryAdapterInfo>() == 24);
    assert!(align_of::<uapi::QueryAdapterInfo>() == 8);
    assert!(offset_of!(uapi::QueryAdapterInfo, adapter) == 0);
    assert!(offset_of!(uapi::QueryAdapterInfo, query_type) == 4);
    assert!(offset_of!(uapi::QueryAdapterInfo, private_driver_data) == 8);
    assert!(offset_of!(uapi::QueryAdapterInfo, private_driver_data_size) == 16);

    assert!(size_of::<uapi::EnumAdapters2>() == 16);
    assert!(align_of::<uapi::EnumAdapters2>() == 8);
    assert!(size_of::<uapi::AdapterInfo>() == 20);
    assert!(align_of::<uapi::AdapterInfo>() == 4);
    assert!(size_of::<uapi::QueryVideoMemoryInfo>() == 56);
    assert!(align_of::<uapi::QueryVideoMemoryInfo>() == 8);
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdapterKind {
    Discrete,
    IntegratedUma,
    HardwareRender,
    Software,
    NonRender,
    Ambiguous,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdapterTopology {
    pub adapter_luid: AdapterLuid,
    pub adapter_namespace: AdapterLuidNamespace,
    pub adapter_interface_id: Option<String>,
    /// Sanitized display string (`<= 128` Unicode scalars). Never used for identity.
    pub description: Option<String>,
    pub kind: AdapterKind,
    pub raw_type_flags: u32,
    pub dedicated_video_memory_bytes: u64,
    pub dedicated_system_memory_bytes: u64,
    pub shared_system_memory_bytes: u64,
    pub claims_physical_vram: bool,
}

impl AdapterTopology {
    /// Fail-closed hardware eligibility check (`contract requirement`): refuses software nodes,
    /// non-render/ambiguous classifications, or zero dedicated bytes.
    pub fn validate_hardware_candidate(&self) -> Result<(), DxgError> {
        let flags = AdapterTypeFlags {
            value: self.raw_type_flags,
        };
        if !flags.render_supported() || flags.software_device() {
            return Err(DxgError::UnsupportedHardware);
        }
        if matches!(
            self.kind,
            AdapterKind::Software | AdapterKind::NonRender | AdapterKind::Ambiguous
        ) {
            return Err(DxgError::UnsupportedHardware);
        }
        if self.dedicated_video_memory_bytes == 0 {
            return Err(DxgError::UnsupportedHardware);
        }
        Ok(())
    }
}

/// Validates and decodes a NUL-terminated UTF-16 registry field (`contract requirement`).
///
/// Rejects missing NUL terminator (including untouched `u16::MAX` sentinels),
/// malformed UTF-16 surrogates, C0/C1/DEL control characters, terminal escapes,
/// and BiDi override controls. Bounds display output to 128 Unicode scalars.
pub fn sanitize_registry_utf16(units: &[u16; REGISTRY_UTF16_LEN]) -> Result<String, DxgError> {
    let nul_pos = units
        .iter()
        .position(|&unit| unit == 0)
        .ok_or(DxgError::Malformed("adapter_registry_info"))?;
    let mut out = String::new();
    let mut scalars = 0usize;
    for decoded in char::decode_utf16(units[..nul_pos].iter().copied()) {
        let ch = decoded.map_err(|_| DxgError::Malformed("adapter_registry_info"))?;
        if is_forbidden_display_char(ch) {
            return Err(DxgError::Malformed("adapter_registry_info"));
        }
        if scalars < MAX_DISPLAY_SCALARS {
            out.push(ch);
            scalars += 1;
        }
    }
    Ok(out)
}

fn is_forbidden_display_char(ch: char) -> bool {
    ch.is_control()
        || matches!(ch, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}')
}

/// Classifies DXG adapter type flags and segment geometry (`contract requirement`).
pub fn classify_topology(
    flags: AdapterTypeFlags,
    segments: &SegmentSizeInfo,
) -> (AdapterKind, bool) {
    if flags.software_device() {
        return (AdapterKind::Software, false);
    }
    if !flags.render_supported() {
        return (AdapterKind::NonRender, false);
    }
    if flags.hybrid_discrete() && flags.hybrid_integrated() {
        return (AdapterKind::Ambiguous, false);
    }
    if flags.hybrid_integrated() {
        return (AdapterKind::IntegratedUma, false);
    }
    if flags.hybrid_discrete() {
        return (
            AdapterKind::Discrete,
            segments.dedicated_video_memory_size > 0,
        );
    }
    // Without explicit non-UMA confirmation, DXG flags alone never assert
    // independent physical VRAM (desktop APUs often leave hybrid bits unset).
    if segments.dedicated_video_memory_size == 0 {
        (AdapterKind::IntegratedUma, false)
    } else {
        (AdapterKind::HardwareRender, false)
    }
}

/// Opens `/dev/dxg` and enumerates scoped read-only adapter topologies.
pub fn open_and_enumerate_topologies() -> Result<Vec<AdapterTopology>, DxgError> {
    open_and_enumerate_topologies_at("/dev/dxg")
}

pub fn open_and_enumerate_topologies_at(
    path: impl AsRef<Path>,
) -> Result<Vec<AdapterTopology>, DxgError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(open_error)?;
    enumerate_topologies(&file)
}

/// Enumerates every adapter on an open `/dev/dxg` descriptor (`contract requirement`).
///
/// Closes every owned adapter handle exactly once on every path, including
/// partial/mid-loop query failures.
pub fn enumerate_topologies(file: &File) -> Result<Vec<AdapterTopology>, DxgError> {
    let scope = BudgetQueryScope::current_process_local(0);
    enumerate_topologies_with(
        file,
        &scope,
        enumerate,
        |f, query| ioctl_mut_allow_unsupported(f, uapi::QUERY_ADAPTER_INFO_IOCTL, query),
        close_adapter,
    )
}

pub(crate) fn enumerate_topologies_with(
    file: &File,
    scope: &BudgetQueryScope,
    enumerate_fn: impl FnOnce(&File) -> Result<Vec<uapi::AdapterInfo>, DxgError>,
    mut query_fn: impl FnMut(&File, &mut uapi::QueryAdapterInfo) -> Result<bool, DxgError>,
    close_fn: fn(&File, u32),
) -> Result<Vec<AdapterTopology>, DxgError> {
    if !scope.is_current_process_local() {
        return Err(DxgError::Malformed("process_scope"));
    }
    let infos = enumerate_fn(file)?;
    let result = (|| {
        validate_adapter_infos(&infos, scope)?;
        let mut out = Vec::with_capacity(infos.len());
        for &info in &infos {
            let luid = AdapterLuid {
                low: info.luid_low,
                high: info.luid_high,
            };
            let segments = query_typed_struct::<SegmentSizeInfo>(
                file,
                info.adapter_handle,
                KMTQAITYPE_GETSEGMENTSIZE,
                SegmentSizeInfo::default(),
                &mut query_fn,
            )?
            .ok_or(DxgError::UnsupportedHardware)?;
            let type_flags = query_typed_struct::<AdapterTypeFlags>(
                file,
                info.adapter_handle,
                KMTQAITYPE_ADAPTERTYPE,
                AdapterTypeFlags::default(),
                &mut query_fn,
            )?
            .ok_or(DxgError::UnsupportedHardware)?;
            let description = match query_typed_struct::<AdapterRegistryInfo>(
                file,
                info.adapter_handle,
                KMTQAITYPE_ADAPTERREGISTRYINFO,
                AdapterRegistryInfo::sentinel_filled(),
                &mut query_fn,
            )? {
                Some(reg) => Some(sanitize_registry_utf16(&reg.adapter_string)?),
                None => None,
            };
            let adapter_interface_id =
                query_adapter_interface(info.adapter_handle, scope, |query| query_fn(file, query))?;
            let (kind, claims_physical_vram) = classify_topology(type_flags, &segments);
            out.push(AdapterTopology {
                adapter_luid: luid,
                adapter_namespace: AdapterLuidNamespace::WslGuest,
                adapter_interface_id,
                description,
                kind,
                raw_type_flags: type_flags.value,
                dedicated_video_memory_bytes: segments.dedicated_video_memory_size,
                dedicated_system_memory_bytes: segments.dedicated_system_memory_size,
                shared_system_memory_bytes: segments.shared_system_memory_size,
                claims_physical_vram,
            });
        }
        Ok(out)
    })();
    close_owned_infos(&infos, None, |handle| close_fn(file, handle));
    result
}

fn query_typed_struct<T>(
    file: &File,
    adapter_handle: u32,
    query_type: u32,
    mut payload: T,
    query_fn: &mut impl FnMut(&File, &mut uapi::QueryAdapterInfo) -> Result<bool, DxgError>,
) -> Result<Option<T>, DxgError> {
    let payload_ptr = (&mut payload as *mut T) as u64;
    let payload_size =
        u32::try_from(size_of::<T>()).map_err(|_| DxgError::Malformed("query_adapter_info"))?;
    let mut query = uapi::QueryAdapterInfo {
        adapter: adapter_handle,
        query_type,
        private_driver_data: payload_ptr,
        private_driver_data_size: payload_size,
        _pad: 0,
    };
    if !query_fn(file, &mut query)? {
        return Ok(None);
    }
    if query.adapter != adapter_handle
        || query.query_type != query_type
        || query.private_driver_data != payload_ptr
        || query.private_driver_data_size != payload_size
        || query._pad != 0
    {
        return Err(DxgError::Malformed("query_adapter_info"));
    }
    Ok(Some(payload))
}
