// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/d3d12/carveout_provider.rs
//! Verified AMD/WSL2 D3D12 carve-out `VramProvider` and shared compute-dispatch
//! handle for live `ramsharedd` Tier 2 VRAM cache workers.
//!
//! Enforces `B1` host placement authority at construction, caps combined raw +
//! slab allocations at `cap_bytes <= CARVEOUT_TRIAL_CEILING_BYTES (512 MiB)`,
//! clamps UMA `DXCore` budget queries strictly to `dedicated_total_bytes`, and
//! uses non-panicking `try_borrow*` across both `VramProvider` and
//! `ComputeDispatchOps`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ramshared_vram::{
    CARVEOUT_DISPLAY_FLOOR_MIN_BYTES, CARVEOUT_TRIAL_CEILING_BYTES, CarveoutReservePolicy,
    FRAME_BYTES, GpuAdapterIdentity, GpuBudgetSnapshot, GpuBudgetSource, HostPlacementAuthority,
    MIN_CARVEOUT_ADMITTED_BYTES, PAGE_BYTES, VramError, VramMemory, VramProvider,
};

use super::DeviceError;
use super::com_runtime::{LiveCanaryOutcome, LiveD3d12Backend};
use super::compute_lz4::{ComputeDispatchOps, ComputePageMeta};
use super::ffi::D3d12BackendOps;
use super::provider::{DEFAULT_COPY_DEADLINE, MIN_ALLOC_ALIGNMENT_BYTES};
use crate::AdapterLuid;

/// Runtime staging cushion for verified D3D12 carve-out workers (`32 MiB`, `4x`
/// the `8 MiB` upload/readback staging pool).
pub const CARVEOUT_RUNTIME_CUSHION_BYTES: u64 = 32 * 1024 * 1024;

/// Steady-state per-batch GPU compute codec deadline (`250 ms`), strictly below
/// `DEFAULT_READ_TIMEOUT (350 ms)`.
pub const CARVEOUT_CODEC_DEADLINE: Duration = Duration::from_millis(250);

/// Reconciled carve-out reserve policy shared between D3D12 worker discovery
/// and `GpuCacheWorker` budget admission (`2 MiB` frame granularity, `32 MiB`
/// staging cushion, `<= 512 MiB` trial ceiling).
pub const fn carveout_reserve_policy() -> CarveoutReservePolicy {
    CarveoutReservePolicy {
        min_dedicated_bytes: MIN_CARVEOUT_ADMITTED_BYTES,
        display_floor_min_bytes: CARVEOUT_DISPLAY_FLOOR_MIN_BYTES,
        runtime_cushion_bytes: CARVEOUT_RUNTIME_CUSHION_BYTES,
        trial_ceiling_bytes: CARVEOUT_TRIAL_CEILING_BYTES,
        chunk_bytes: FRAME_BYTES as u64,
    }
}

/// Carve-out display reserve floor (`max(768 MiB, ceil(2 * D / 5))`), matching
/// `ramshared_vram::carveout_policy::evaluate_breakdown` byte-for-byte.
pub const fn carveout_display_floor_bytes(dedicated_total_bytes: u64) -> u64 {
    let pct_floor = dedicated_total_bytes.saturating_mul(2).div_ceil(5);
    if pct_floor > CARVEOUT_DISPLAY_FLOOR_MIN_BYTES {
        pct_floor
    } else {
        CARVEOUT_DISPLAY_FLOOR_MIN_BYTES
    }
}

/// Builds a canonical `d3d12` [`GpuAdapterIdentity`] using the verified Windows
/// host DXGI LUID and power-of-two `node_mask`, satisfying
/// `GpuAdapterIdentity::is_stable_driver_identity()`.
pub fn canonical_d3d12_adapter_identity(
    host_luid: AdapterLuid,
    physical_adapter_index: u32,
) -> Result<GpuAdapterIdentity, DeviceError> {
    if (host_luid.high == 0 && host_luid.low == 0) || physical_adapter_index >= u32::BITS {
        return Err(DeviceError::InvalidRange);
    }
    let luid_str = format!("{:08x}:{:08x}", host_luid.high, host_luid.low);
    Ok(GpuAdapterIdentity {
        backend: "d3d12".to_string(),
        key: format!("luid:{luid_str}"),
        luid: Some(luid_str),
        node_mask: Some(1u32 << physical_adapter_index),
    })
}

/// Fail-closed construction gate for [`D3d12CarveoutVramProvider`].
pub fn validate_carveout_admission(
    authority: HostPlacementAuthority,
    host_luid: AdapterLuid,
    dedicated_total_bytes: u64,
    cap_bytes: u64,
) -> Result<(), DeviceError> {
    if !authority.is_authorized() {
        return Err(DeviceError::Unavailable("host_placement_authority_absent"));
    }
    if authority.adapter_luid() != Some((host_luid.high as i32, host_luid.low)) {
        return Err(DeviceError::Unavailable("host_placement_luid_mismatch"));
    }
    if dedicated_total_bytes < MIN_CARVEOUT_ADMITTED_BYTES {
        return Err(DeviceError::Unavailable("dedicated_below_minimum"));
    }
    if cap_bytes == 0 || cap_bytes > CARVEOUT_TRIAL_CEILING_BYTES {
        return Err(DeviceError::InvalidRange);
    }
    Ok(())
}

/// Clamps live `DXCore` local budget queries strictly to the adapter's verified
/// `dedicated_total_bytes` so UMA shared system RAM can never inflate the
/// reported VRAM budget.
pub fn clamp_carveout_budget_snapshot(
    identity: GpuAdapterIdentity,
    dedicated_total_bytes: u64,
    host_baseline_used_bytes: u64,
    device_charged_bytes: u64,
    dxcore_local_budget: u64,
    dxcore_local_usage: u64,
    now: Instant,
) -> Result<GpuBudgetSnapshot, VramError> {
    if dedicated_total_bytes < MIN_CARVEOUT_ADMITTED_BYTES || dxcore_local_budget == 0 {
        return Err(VramError::Provider(
            "d3d12 carve-out budget is below minimum or unavailable".into(),
        ));
    }
    let budget_bytes = dedicated_total_bytes.min(dxcore_local_budget);
    let used_bytes = host_baseline_used_bytes
        .saturating_add(device_charged_bytes)
        .max(dxcore_local_usage)
        .min(budget_bytes);
    Ok(GpuBudgetSnapshot {
        adapter: Some(identity),
        total_bytes: Some(dedicated_total_bytes),
        budget_bytes,
        used_bytes,
        source: GpuBudgetSource::DriverReported,
        sampled_at: now,
    })
}

/// Shared single-thread accounting, cap enforcement, and poison state linking
/// `VramProvider` and `ComputeDispatchOps` on one D3D12 device.
pub(crate) struct CarveoutSharedState<B> {
    backend: B,
    charged_bytes: u64,
    cap_bytes: u64,
    poisoned: bool,
    allocations: BTreeMap<u64, u64>,
}

impl<B> CarveoutSharedState<B> {
    pub(crate) fn new(backend: B, cap_bytes: u64) -> Self {
        Self {
            backend,
            charged_bytes: 0,
            cap_bytes,
            poisoned: false,
            allocations: BTreeMap::new(),
        }
    }

    pub(crate) fn reserve_charge(&self, bytes: u64) -> Result<(), DeviceError> {
        if self.poisoned {
            return Err(DeviceError::Quarantined);
        }
        let next = self
            .charged_bytes
            .checked_add(bytes)
            .ok_or(DeviceError::OutOfMemory)?;
        if next > self.cap_bytes {
            return Err(DeviceError::OutOfMemory);
        }
        Ok(())
    }

    pub(crate) fn record_alloc(&mut self, handle: u64, bytes: u64) {
        self.charged_bytes = self.charged_bytes.saturating_add(bytes);
        self.allocations.insert(handle, bytes);
    }

    pub(crate) fn release_alloc(&mut self, handle: u64) -> u64 {
        let bytes = self.allocations.remove(&handle).unwrap_or(0);
        self.charged_bytes = self.charged_bytes.saturating_sub(bytes);
        bytes
    }

    pub(crate) fn note_error(&mut self, err: &DeviceError) {
        if matches!(
            err,
            DeviceError::DeviceRemoved | DeviceError::DeadlineExceeded | DeviceError::Quarantined
        ) {
            self.poisoned = true;
        }
    }
}

/// Shared `ComputeDispatchOps` handle backed by the exact same
/// `LiveD3d12Backend` and `cap_bytes` budget as [`D3d12CarveoutVramProvider`].
#[derive(Clone)]
pub struct SharedLiveD3d12Ops {
    state: Rc<RefCell<CarveoutSharedState<LiveD3d12Backend>>>,
}

impl ComputeDispatchOps for SharedLiveD3d12Ops {
    fn alloc_slab(&mut self, bytes: usize) -> Result<u64, DeviceError> {
        let mut st = self.state.try_borrow_mut().map_err(|_| DeviceError::Busy)?;
        let bytes_u64 = u64::try_from(bytes).map_err(|_| DeviceError::OutOfMemory)?;
        st.reserve_charge(bytes_u64)?;
        let handle = st
            .backend
            .alloc_slab(bytes)
            .inspect_err(|e| st.note_error(e))?;
        st.record_alloc(handle, bytes_u64);
        Ok(handle)
    }

    fn free_slab(&mut self, handle: u64) {
        if let Ok(mut st) = self.state.try_borrow_mut() {
            st.release_alloc(handle);
            st.backend.free_slab(handle);
        }
    }

    fn dispatch_compress_batch(
        &mut self,
        pages: &[[u8; PAGE_BYTES]],
        out_payloads: &mut [[u8; PAGE_BYTES]],
        out_meta: &mut [ComputePageMeta],
        deadline: Instant,
    ) -> Result<(), DeviceError> {
        let mut st = self.state.try_borrow_mut().map_err(|_| DeviceError::Busy)?;
        if st.poisoned {
            return Err(DeviceError::Quarantined);
        }
        st.backend
            .dispatch_compress_batch(pages, out_payloads, out_meta, deadline)
            .inspect_err(|e| st.note_error(e))
    }

    fn dispatch_decompress_batch(
        &mut self,
        payloads: &[[u8; PAGE_BYTES]],
        meta_in_out: &mut [ComputePageMeta],
        out_pages: &mut [[u8; PAGE_BYTES]],
        deadline: Instant,
    ) -> Result<(), DeviceError> {
        let mut st = self.state.try_borrow_mut().map_err(|_| DeviceError::Busy)?;
        if st.poisoned {
            return Err(DeviceError::Quarantined);
        }
        st.backend
            .dispatch_decompress_batch(payloads, meta_in_out, out_pages, deadline)
            .inspect_err(|e| st.note_error(e))
    }

    fn store_slab_bytes(
        &mut self,
        slab_handle: u64,
        offset: u64,
        bytes: &[u8],
        deadline: Instant,
    ) -> Result<(), DeviceError> {
        let mut st = self.state.try_borrow_mut().map_err(|_| DeviceError::Busy)?;
        if st.poisoned {
            return Err(DeviceError::Quarantined);
        }
        st.backend
            .store_slab_bytes(slab_handle, offset, bytes, deadline)
            .inspect_err(|e| st.note_error(e))
    }

    fn load_slab_bytes(
        &mut self,
        slab_handle: u64,
        offset: u64,
        dst: &mut [u8],
        deadline: Instant,
    ) -> Result<(), DeviceError> {
        let mut st = self.state.try_borrow_mut().map_err(|_| DeviceError::Busy)?;
        if st.poisoned {
            return Err(DeviceError::Quarantined);
        }
        st.backend
            .load_slab_bytes(slab_handle, offset, dst, deadline)
            .inspect_err(|e| st.note_error(e))
    }
}

/// Verified single-thread D3D12 carve-out VRAM provider for `ramsharedd`'s
/// isolated GPU worker (`!Send + !Sync`).
pub struct D3d12CarveoutVramProvider {
    state: Rc<RefCell<CarveoutSharedState<LiveD3d12Backend>>>,
    identity: GpuAdapterIdentity,
    dedicated_total_bytes: u64,
    host_baseline_used_bytes: u64,
    display_floor_bytes: u64,
    cap_bytes: u64,
}

impl D3d12CarveoutVramProvider {
    /// Constructs a live provider ONLY from an authenticated `B1` canary outcome.
    pub fn from_verified_canary(
        backend: LiveD3d12Backend,
        canary: &LiveCanaryOutcome,
        dedicated_total_bytes: u64,
        physical_adapter_index: u32,
        cap_bytes: u64,
    ) -> Result<Self, DeviceError> {
        validate_carveout_admission(
            canary.authority,
            canary.host_luid,
            dedicated_total_bytes,
            cap_bytes,
        )?;
        let identity = canonical_d3d12_adapter_identity(canary.host_luid, physical_adapter_index)?;
        let display_floor_bytes = carveout_display_floor_bytes(dedicated_total_bytes);
        Ok(Self {
            state: Rc::new(RefCell::new(CarveoutSharedState::new(backend, cap_bytes))),
            identity,
            dedicated_total_bytes,
            host_baseline_used_bytes: canary.after.dedicated_usage_bytes,
            display_floor_bytes,
            cap_bytes,
        })
    }

    pub fn shared_ops(&self) -> SharedLiveD3d12Ops {
        SharedLiveD3d12Ops {
            state: Rc::clone(&self.state),
        }
    }

    pub fn identity(&self) -> &GpuAdapterIdentity {
        &self.identity
    }

    pub fn cap_bytes(&self) -> u64 {
        self.cap_bytes
    }

    pub fn display_floor_bytes(&self) -> u64 {
        self.display_floor_bytes
    }
}

/// Allocated default-heap VRAM buffer owned by [`D3d12CarveoutVramProvider`].
pub struct D3d12CarveoutMemory<'p> {
    provider: &'p D3d12CarveoutVramProvider,
    handle: u64,
    len: usize,
}

impl Drop for D3d12CarveoutMemory<'_> {
    fn drop(&mut self) {
        if let Ok(mut st) = self.provider.state.try_borrow_mut() {
            st.release_alloc(self.handle);
            st.backend.destroy_default_buffer(self.handle);
        }
    }
}

impl VramMemory for D3d12CarveoutMemory<'_> {
    fn len(&self) -> usize {
        self.len
    }

    fn zero(&mut self) -> Result<(), VramError> {
        let mut st = self
            .provider
            .state
            .try_borrow_mut()
            .map_err(|_| VramError::Busy)?;
        if st.poisoned {
            return Err(VramError::from(DeviceError::Quarantined));
        }
        let zeros = vec![0u8; 64 * 1024];
        let mut off = 0u64;
        let total = self.len as u64;
        let deadline = Instant::now() + DEFAULT_COPY_DEADLINE;
        while off < total {
            let chunk = ((total - off) as usize).min(zeros.len());
            st.backend
                .store_slab_bytes(self.handle, off, &zeros[..chunk], deadline)
                .inspect_err(|e| st.note_error(e))
                .map_err(VramError::from)?;
            off += chunk as u64;
        }
        Ok(())
    }

    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), VramError> {
        let end = off
            .checked_add(dst.len() as u64)
            .ok_or(VramError::OutOfRange {
                off,
                len: dst.len() as u64,
                size: self.len as u64,
            })?;
        if end > self.len as u64 {
            return Err(VramError::OutOfRange {
                off,
                len: dst.len() as u64,
                size: self.len as u64,
            });
        }
        let mut st = self
            .provider
            .state
            .try_borrow_mut()
            .map_err(|_| VramError::Busy)?;
        if st.poisoned {
            return Err(VramError::from(DeviceError::Quarantined));
        }
        let deadline = Instant::now() + DEFAULT_COPY_DEADLINE;
        st.backend
            .load_slab_bytes(self.handle, off, dst, deadline)
            .inspect_err(|e| st.note_error(e))
            .map_err(VramError::from)
    }

    fn write_at(&mut self, off: u64, src: &[u8]) -> Result<(), VramError> {
        let end = off
            .checked_add(src.len() as u64)
            .ok_or(VramError::OutOfRange {
                off,
                len: src.len() as u64,
                size: self.len as u64,
            })?;
        if end > self.len as u64 {
            return Err(VramError::OutOfRange {
                off,
                len: src.len() as u64,
                size: self.len as u64,
            });
        }
        let mut st = self
            .provider
            .state
            .try_borrow_mut()
            .map_err(|_| VramError::Busy)?;
        if st.poisoned {
            return Err(VramError::from(DeviceError::Quarantined));
        }
        let deadline = Instant::now() + DEFAULT_COPY_DEADLINE;
        st.backend
            .store_slab_bytes(self.handle, off, src, deadline)
            .inspect_err(|e| st.note_error(e))
            .map_err(VramError::from)
    }
}

impl VramProvider for D3d12CarveoutVramProvider {
    type Mem<'p>
        = D3d12CarveoutMemory<'p>
    where
        Self: 'p;

    fn alloc(&self, bytes: usize) -> Result<Self::Mem<'_>, VramError> {
        if bytes == 0 || !bytes.is_multiple_of(MIN_ALLOC_ALIGNMENT_BYTES) {
            return Err(VramError::InvalidAlignment);
        }
        let mut st = self.state.try_borrow_mut().map_err(|_| VramError::Busy)?;
        let bytes_u64 = u64::try_from(bytes).map_err(|_| VramError::OutOfMemory)?;
        st.reserve_charge(bytes_u64).map_err(VramError::from)?;
        let handle = st
            .backend
            .create_default_buffer(bytes)
            .inspect_err(|e| st.note_error(e))
            .map_err(VramError::from)?;
        st.record_alloc(handle, bytes_u64);
        Ok(D3d12CarveoutMemory {
            provider: self,
            handle,
            len: bytes,
        })
    }

    fn mem_info(&self) -> Result<(u64, u64), VramError> {
        let snap = self.budget_snapshot()?;
        Ok((snap.available_bytes(), self.dedicated_total_bytes))
    }

    fn budget_snapshot(&self) -> Result<GpuBudgetSnapshot, VramError> {
        let st = self.state.try_borrow().map_err(|_| VramError::Busy)?;
        if st.poisoned {
            return Err(VramError::from(DeviceError::Quarantined));
        }
        let dxcore = st
            .backend
            .query_dxcore_memory_budget(0)
            .map_err(VramError::from)?;
        clamp_carveout_budget_snapshot(
            self.identity.clone(),
            self.dedicated_total_bytes,
            self.host_baseline_used_bytes,
            st.charged_bytes,
            dxcore.budget,
            dxcore.current_usage,
            Instant::now(),
        )
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use ramshared_vram::PlacementVerificationEvidence;

    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn carveout_budget_clamps_uma_and_enforces_authority_and_cap() {
        let host_luid = AdapterLuid {
            high: 0,
            low: 0x0001_10a0,
        };
        let policy = carveout_reserve_policy();
        assert_eq!(policy.runtime_cushion_bytes, 32 * MIB);
        assert_eq!(policy.chunk_bytes, FRAME_BYTES as u64);
        assert_eq!(carveout_display_floor_bytes(2_130_460_672), 852_184_269);
        assert_eq!(carveout_display_floor_bytes(1024 * MIB), 768 * MIB);

        // Canonical identity passes `is_stable_driver_identity()` and refuses zero LUID / bad index.
        let id = canonical_d3d12_adapter_identity(host_luid, 0).expect("valid identity");
        assert!(id.is_stable_driver_identity());
        assert_eq!(id.backend, "d3d12");
        assert_eq!(id.key, "luid:00000000:000110a0");
        assert_eq!(id.luid.as_deref(), Some("00000000:000110a0"));
        assert_eq!(id.node_mask, Some(1));
        assert_eq!(
            canonical_d3d12_adapter_identity(AdapterLuid { high: 0, low: 0 }, 0).err(),
            Some(DeviceError::InvalidRange)
        );
        assert_eq!(
            canonical_d3d12_adapter_identity(host_luid, 32).err(),
            Some(DeviceError::InvalidRange)
        );

        // Authority admission refusals: absent, mismatched LUID, below minimum dedicated, over cap.
        let valid_auth =
            HostPlacementAuthority::from_verified_probe(PlacementVerificationEvidence {
                adapter_luid_high: 0,
                adapter_luid_low: 0x0001_10a0,
                dedicated_total_bytes: 2_130_460_672,
                dedicated_used_before_bytes: 706 * MIB,
                dedicated_used_during_bytes: 722 * MIB,
                shared_used_before_bytes: 191 * MIB,
                shared_used_during_bytes: 191 * MIB,
                probe_bytes: 16 * MIB,
                sample_age_ms: 250,
            })
            .expect("valid auth");
        assert!(
            validate_carveout_admission(valid_auth, host_luid, 2_130_460_672, 480 * MIB).is_ok()
        );
        assert_eq!(
            validate_carveout_admission(
                HostPlacementAuthority::absent(),
                host_luid,
                2_130_460_672,
                480 * MIB
            )
            .err(),
            Some(DeviceError::Unavailable("host_placement_authority_absent"))
        );
        assert_eq!(
            validate_carveout_admission(
                valid_auth,
                AdapterLuid {
                    high: 0,
                    low: 0x0024_2adb
                },
                2_130_460_672,
                480 * MIB
            )
            .err(),
            Some(DeviceError::Unavailable("host_placement_luid_mismatch"))
        );
        assert_eq!(
            validate_carveout_admission(valid_auth, host_luid, 512 * MIB, 256 * MIB).err(),
            Some(DeviceError::Unavailable("dedicated_below_minimum"))
        );
        assert_eq!(
            validate_carveout_admission(valid_auth, host_luid, 2_130_460_672, 0).err(),
            Some(DeviceError::InvalidRange)
        );
        assert_eq!(
            validate_carveout_admission(valid_auth, host_luid, 2_130_460_672, 600 * MIB).err(),
            Some(DeviceError::InvalidRange)
        );

        // UMA DXCore reports ~16 GiB budget; clamp MUST cap budget_bytes strictly to 2,031 MiB carve-out.
        let now = Instant::now();
        let snap = clamp_carveout_budget_snapshot(
            id.clone(),
            2_130_460_672,
            707 * MIB,
            480 * MIB,
            16_516 * MIB,
            480 * MIB,
            now,
        )
        .expect("clamped snapshot");
        assert_eq!(snap.source, GpuBudgetSource::DriverReported);
        assert_eq!(snap.total_bytes, Some(2_130_460_672));
        assert_eq!(snap.budget_bytes, 2_130_460_672);
        assert_eq!(snap.used_bytes, (707 + 480) * MIB);
        assert!(snap.available_bytes() > carveout_display_floor_bytes(2_130_460_672) + 32 * MIB);
        assert!(
            clamp_carveout_budget_snapshot(id.clone(), 512 * MIB, 0, 0, 1024 * MIB, 0, now)
                .is_err()
        );
        assert!(clamp_carveout_budget_snapshot(id, 2_130_460_672, 0, 0, 0, 0, now).is_err());

        // Shared state cap enforcement, release accounting, and poison propagation.
        let mut st = CarveoutSharedState::new((), 500 * MIB);
        assert!(st.reserve_charge(480 * MIB).is_ok());
        st.record_alloc(1, 480 * MIB);
        assert_eq!(
            st.reserve_charge(32 * MIB).err(),
            Some(DeviceError::OutOfMemory)
        );
        assert_eq!(st.release_alloc(1), 480 * MIB);
        assert_eq!(st.charged_bytes, 0);
        st.note_error(&DeviceError::DeviceRemoved);
        assert!(st.poisoned);
        assert_eq!(
            st.reserve_charge(64 * 1024).err(),
            Some(DeviceError::Quarantined)
        );
    }
}
