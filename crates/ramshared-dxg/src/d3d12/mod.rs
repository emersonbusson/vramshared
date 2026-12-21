// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/d3d12/mod.rs
//! Isolated single-thread D3D12 copy-queue VRAM provider and LZ4 bridge (`contract requirement`).
//!
//! No allocation authority is synthesized here; callers supply a checked grant
//! and supervise blocking driver calls outside the worker thread.

use core::fmt;
use std::time::Instant;

use ramshared_vram::VramError;

use crate::AdapterLuid;

pub mod codec;
pub mod ffi;
pub mod provider;

pub use codec::D3d12VramLz4Codec;
pub use provider::{
    CopyDirection, CopyRequest, D3D12VramMemory, D3D12VramProvider, DEFAULT_COPY_DEADLINE,
    MAX_DMA_SLICE_BYTES, MAX_INFLIGHT_QUEUE, MAX_STAGING_TOTAL_BYTES, MIN_ALLOC_ALIGNMENT_BYTES,
    STAGING_READBACK_BYTES, STAGING_UPLOAD_BYTES,
};

/// Scoped guest adapter coordinates for isolated worker open (`contract requirement`, `contract requirement`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuestNode {
    pub adapter_luid: AdapterLuid,
    pub physical_adapter_index: u32,
    pub adapter_interface_id: Option<String>,
}

/// Checked device allocation grant supplied by the policy/worker boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Grant {
    pub max_slab_bytes: u64,
    pub max_frames: u32,
    pub generation: u64,
    pub policy_digest: [u8; 32],
}

/// Typed failure boundary for D3D12 library custody, queue, and DMA errors (`contract requirement`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeviceError {
    Unavailable(&'static str),
    BadLibraryCustody(&'static str),
    MissingSymbol(&'static str),
    AbiMismatch(&'static str),
    DeviceRemoved,
    DeadlineExceeded,
    Busy,
    InvalidRange,
    InvalidAlignment,
    OutOfMemory,
    Quarantined,
    TransientPreSubmit(&'static str),
    HResult { op: &'static str, hr: i32 },
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(msg) => write!(f, "d3d12 unavailable: {msg}"),
            Self::BadLibraryCustody(msg) => write!(f, "d3d12 library custody refused: {msg}"),
            Self::MissingSymbol(sym) => write!(f, "d3d12 missing required symbol: {sym}"),
            Self::AbiMismatch(msg) => write!(f, "d3d12 abi mismatch: {msg}"),
            Self::DeviceRemoved => write!(f, "d3d12 device removed or reset"),
            Self::DeadlineExceeded => write!(f, "d3d12 copy deadline exceeded"),
            Self::Busy => write!(f, "d3d12 provider busy"),
            Self::InvalidRange => write!(f, "d3d12 invalid range"),
            Self::InvalidAlignment => write!(f, "d3d12 invalid alignment"),
            Self::OutOfMemory => write!(f, "d3d12 out of memory"),
            Self::Quarantined => write!(f, "d3d12 provider quarantined after incomplete cleanup"),
            Self::TransientPreSubmit(msg) => write!(f, "d3d12 pre-submit transient: {msg}"),
            Self::HResult { op, hr } => {
                write!(f, "d3d12 {op} failed with HRESULT 0x{:08x}", *hr as u32)
            }
        }
    }
}

impl std::error::Error for DeviceError {}

impl From<DeviceError> for VramError {
    fn from(error: DeviceError) -> Self {
        match error {
            DeviceError::Busy => VramError::Busy,
            DeviceError::OutOfMemory => VramError::OutOfMemory,
            DeviceError::InvalidAlignment => VramError::InvalidAlignment,
            DeviceError::InvalidRange => VramError::OutOfRange {
                off: 0,
                len: 0,
                size: 0,
            },
            other => VramError::Provider(other.to_string()),
        }
    }
}

/// Opens a thread-local D3D12 copy-queue provider after verifying library custody (`contract requirement`).
///
/// Per `contract requirement` (Round 4 closure), verifying WSL2 DXCore/D3D12 custody never
/// synthesizes host placement authority: production open fails closed once
/// library custody is checked until an approved host producer contract exists.
pub fn open(node: GuestNode, deadline: Instant) -> Result<D3D12VramProvider, DeviceError> {
    if (node.adapter_luid.high == 0 && node.adapter_luid.low == 0)
        || node.physical_adapter_index >= u32::BITS
    {
        return Err(DeviceError::InvalidRange);
    }
    if Instant::now() >= deadline {
        return Err(DeviceError::DeadlineExceeded);
    }
    let root = ffi::open_trusted_wsl_lib_dir()?;
    let bindings = ffi::load(&root)?;
    drop(bindings);
    Err(DeviceError::Unavailable("host_placement_authority_absent"))
}
