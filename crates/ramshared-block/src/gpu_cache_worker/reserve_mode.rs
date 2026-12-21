// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-block/src/gpu_cache_worker/reserve_mode.rs
//! Checked reservation adapter routing discrete and carve-out growth (`contract requirement`, `contract requirement`).
//!
//! Logical eviction alone never finances new backing allocations: only
//! confirmed physical drops reduce active device charges.

use ramshared_vram::carveout_policy::{CarveoutRefusal, ReserveMode, VerifiedSample, target};
use ramshared_vram::{GpuBudgetSnapshot, RUNTIME_FREE_BUFFER_BYTES};

/// Active and pending device/staging charges held by one isolated worker.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Charges {
    pub raw_bytes: u64,
    pub compressed_slab_bytes: u64,
    pub workspace_bytes: u64,
    pub device_codec_reservation: u64,
    pub pending_bytes: u64,
    pub host_staging_bytes: u64,
}

impl Charges {
    /// Total device-resident and pending bytes, checked against overflow.
    /// Excludes separately charged host staging.
    pub fn total_device_bytes(&self) -> Result<u64, CarveoutRefusal> {
        self.raw_bytes
            .checked_add(self.compressed_slab_bytes)
            .and_then(|v| v.checked_add(self.workspace_bytes))
            .and_then(|v| v.checked_add(self.device_codec_reservation))
            .and_then(|v| v.checked_add(self.pending_bytes))
            .ok_or(CarveoutRefusal::ArithmeticOverflow)
    }
}

/// Scoped inputs for one incremental backing growth check.
#[derive(Clone, Debug)]
pub struct GrowthRequest {
    pub requested_bytes: u64,
    pub target_bytes: u64,
    pub budget: Option<GpuBudgetSnapshot>,
    pub carveout_sample: Option<VerifiedSample>,
}

/// Evaluates whether `mode` admits `request.requested_bytes` on top of `usage`.
///
/// For `ReserveMode::Discrete`, preserves the sealed floor + runtime cushion.
/// For `ReserveMode::CarveoutIgpu`, delegates strictly to checked `carveout_policy::target`
/// and fails closed (`Err(MissingHostAuthority)`) when no authenticated host
/// placement authority exists.
pub fn plan_growth(
    mode: &ReserveMode,
    usage: &Charges,
    request: &GrowthRequest,
) -> Result<u64, CarveoutRefusal> {
    plan_growth_with(mode, usage, request, target)
}

pub(crate) fn plan_growth_with(
    mode: &ReserveMode,
    usage: &Charges,
    request: &GrowthRequest,
    eval_carveout: fn(
        &ramshared_vram::carveout_policy::CarveoutReservePolicy,
        &VerifiedSample,
    ) -> Result<u64, CarveoutRefusal>,
) -> Result<u64, CarveoutRefusal> {
    if request.requested_bytes == 0 {
        return Ok(0);
    }
    let committed = usage.total_device_bytes()?;
    let projected = committed
        .checked_add(request.requested_bytes)
        .ok_or(CarveoutRefusal::ArithmeticOverflow)?;
    match mode {
        ReserveMode::Discrete(policy) => {
            if projected > request.target_bytes {
                return Ok(0);
            }
            let Some(budget) = request.budget.as_ref() else {
                return Err(CarveoutRefusal::StaleOrInconsistentSample);
            };
            if !budget.can_admit(0) {
                return Ok(0);
            }
            let capacity = ramshared_vram::ReserveFloorPolicy::helper_capacity(
                budget.total_bytes,
                budget.budget_bytes,
            );
            let configured = policy.configured_reserve_bytes(capacity);
            let required = budget.required_free_bytes(configured, RUNTIME_FREE_BUFFER_BYTES);
            let needed = request
                .requested_bytes
                .checked_add(required)
                .ok_or(CarveoutRefusal::ArithmeticOverflow)?;
            if budget.available_bytes() >= needed {
                Ok(request.requested_bytes)
            } else {
                Ok(0)
            }
        }
        ReserveMode::CarveoutIgpu(policy) => {
            let Some(sample) = request.carveout_sample.as_ref() else {
                return Err(CarveoutRefusal::StaleOrInconsistentSample);
            };
            let admitted = eval_carveout(policy, sample)?;
            Ok(clamp_admitted_growth(
                admitted,
                request.requested_bytes,
                projected,
                request.target_bytes,
            ))
        }
    }
}

/// Bounds an already-admitted carve-out budget against the worker's projected ceiling.
pub const fn clamp_admitted_growth(
    admitted_bytes: u64,
    requested_bytes: u64,
    projected_bytes: u64,
    target_bytes: u64,
) -> u64 {
    if admitted_bytes >= requested_bytes && projected_bytes <= target_bytes {
        requested_bytes
    } else {
        0
    }
}

/// Credits physical bytes only when an underlying backing allocation actually dropped.
pub const fn confirmed_physical_release(logical_evicted: bool, physical_released: u64) -> u64 {
    if logical_evicted {
        physical_released
    } else {
        0
    }
}
