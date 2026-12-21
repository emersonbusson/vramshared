// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/d3d12/mod.rs
//! Isolated single-thread D3D12 copy-queue VRAM provider and LZ4 bridge.
//!
//! No allocation authority is synthesized here; callers supply a checked grant
//! and supervise blocking driver calls outside the worker thread.

use core::fmt;
use std::time::Instant;

use ramshared_vram::{HostPlacementAuthority, VramError};

use crate::AdapterLuid;

pub mod carveout_provider;
pub mod codec;
pub mod com_abi;
pub mod com_runtime;
pub mod compute_lz4;
pub mod ffi;
pub mod host_placement;
pub mod provider;

pub use carveout_provider::{
    CARVEOUT_CODEC_DEADLINE, CARVEOUT_RUNTIME_CUSHION_BYTES, D3d12CarveoutMemory,
    D3d12CarveoutVramProvider, SharedLiveD3d12Ops, canonical_d3d12_adapter_identity,
    carveout_display_floor_bytes, carveout_reserve_policy, clamp_carveout_budget_snapshot,
    validate_carveout_admission,
};

pub use codec::D3d12VramLz4Codec;
pub use com_runtime::{LiveCanaryOutcome, LiveD3d12Backend, run_default_placement_canary};
pub use compute_lz4::{
    ComputeDispatchOps, ComputePageMeta, D3d12ComputeLz4Codec, EMBEDDED_LZ4_COMPRESS_DXBC,
    EMBEDDED_LZ4_DECOMPRESS_DXBC, validate_embedded_dxbc_image,
};
pub use host_placement::{
    DEFAULT_WDDM_PROBE_TIMEOUT, WddmSegmentSample, build_verified_authority,
    observe_wddm_segment_windows, parse_wddm_counter_lines, wddm_luid_token,
};
pub use provider::{
    CopyDirection, CopyRequest, D3D12VramMemory, D3D12VramProvider, DEFAULT_COPY_DEADLINE,
    MAX_DMA_SLICE_BYTES, MAX_INFLIGHT_QUEUE, MAX_STAGING_TOTAL_BYTES, MIN_ALLOC_ALIGNMENT_BYTES,
    STAGING_READBACK_BYTES, STAGING_UPLOAD_BYTES,
};

/// Scoped guest adapter coordinates for isolated worker open.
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

/// Typed failure boundary for D3D12 library custody, queue, and DMA errors.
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

/// Opens a thread-local D3D12 copy-queue provider after verifying library custody.
///
/// Verifying WSL2 DXCore/D3D12 custody never synthesizes host placement authority:
/// synthesizes host placement authority: production open fails closed once
/// library custody is checked until an approved host producer contract exists.
pub fn open(node: GuestNode, deadline: Instant) -> Result<D3D12VramProvider, DeviceError> {
    let vars: Vec<(String, String)> = std::env::vars().collect();
    open_with_env(
        node,
        deadline,
        vars.iter().map(|(k, v)| (k.as_str(), v.as_str())),
    )
}

pub(crate) fn open_with_env<'a>(
    node: GuestNode,
    deadline: Instant,
    env: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<D3D12VramProvider, DeviceError> {
    if (node.adapter_luid.high == 0 && node.adapter_luid.low == 0)
        || node.physical_adapter_index >= u32::BITS
    {
        return Err(DeviceError::InvalidRange);
    }
    if Instant::now() >= deadline {
        return Err(DeviceError::DeadlineExceeded);
    }
    let root = ffi::open_trusted_wsl_lib_dir()?;
    let bindings = ffi::load_with_env(&root, env)?;
    drop(bindings);
    Err(DeviceError::Unavailable("host_placement_authority_absent"))
}

/// Opens a thread-local live WSL2 D3D12 provider ONLY when backed by an
/// authenticated, LUID-matching [`HostPlacementAuthority`] minted by a verified
/// dual-segment placement canary.
pub fn open_verified(
    node: GuestNode,
    authority: HostPlacementAuthority,
    deadline: Instant,
) -> Result<D3D12VramProvider, DeviceError> {
    let Some((auth_high, auth_low)) = authority.adapter_luid() else {
        return Err(DeviceError::Unavailable("host_placement_authority_absent"));
    };
    if auth_high != node.adapter_luid.high as i32 || auth_low != node.adapter_luid.low {
        return Err(DeviceError::Unavailable("host_placement_luid_mismatch"));
    }
    let backend = LiveD3d12Backend::open_for_node(node.clone(), deadline)?;
    Ok(D3D12VramProvider::from_ops(node, Box::new(backend)))
}

#[cfg(test)]
mod open_verified_tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use std::time::Duration;

    use ramshared_vram::PlacementVerificationEvidence;

    use super::*;

    #[test]
    fn open_verified_refuses_absent_or_mismatched_authority() {
        let node = GuestNode {
            adapter_luid: AdapterLuid {
                low: 0x110a0,
                high: 0,
            },
            physical_adapter_index: 0,
            adapter_interface_id: None,
        };
        let deadline = Instant::now() + Duration::from_secs(1);
        assert_eq!(
            open_verified(node.clone(), HostPlacementAuthority::absent(), deadline).err(),
            Some(DeviceError::Unavailable("host_placement_authority_absent"))
        );

        let mib = 1024 * 1024u64;
        let wrong_auth =
            HostPlacementAuthority::from_verified_probe(PlacementVerificationEvidence {
                adapter_luid_high: 0,
                adapter_luid_low: 0x9999,
                dedicated_total_bytes: 2048 * mib,
                dedicated_used_before_bytes: 500 * mib,
                dedicated_used_during_bytes: 516 * mib,
                shared_used_before_bytes: 100 * mib,
                shared_used_during_bytes: 100 * mib,
                probe_bytes: 16 * mib,
                sample_age_ms: 100,
            })
            .expect("valid probe for other LUID");
        assert_eq!(
            open_verified(node.clone(), wrong_auth, deadline).err(),
            Some(DeviceError::Unavailable("host_placement_luid_mismatch"))
        );

        // Matching authority with expired deadline fails closed inside LiveD3d12Backend::open_for_node.
        let matching_auth =
            HostPlacementAuthority::from_verified_probe(PlacementVerificationEvidence {
                adapter_luid_high: 0,
                adapter_luid_low: 0x110a0,
                dedicated_total_bytes: 2048 * mib,
                dedicated_used_before_bytes: 500 * mib,
                dedicated_used_during_bytes: 516 * mib,
                shared_used_before_bytes: 100 * mib,
                shared_used_during_bytes: 100 * mib,
                probe_bytes: 16 * mib,
                sample_age_ms: 100,
            })
            .expect("valid probe for matching LUID");
        assert_eq!(
            open_verified(
                node.clone(),
                matching_auth,
                Instant::now() - Duration::from_secs(1)
            )
            .err(),
            Some(DeviceError::DeadlineExceeded)
        );
        if ffi::open_trusted_wsl_lib_dir().is_ok() {
            assert_eq!(
                open_with_env(
                    node,
                    Instant::now() + Duration::from_secs(1),
                    std::iter::empty::<(&str, &str)>()
                )
                .err(),
                Some(DeviceError::Unavailable("host_placement_authority_absent"))
            );
        }
    }
}
