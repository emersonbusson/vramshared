// SPDX-License-Identifier: MIT
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/cascade/cascade_io/stack_budget.rs
//! Pure memory grant for bounded ZRAM stacking over verified backing (`contract requirement`).
//!
//! Delegates guest, host physical, Windows commit, and cgroup-ancestor math
//! strictly to `ramshared_tier::memory_headroom::shared_headroom`.

#![cfg_attr(not(test), allow(dead_code))]

use ramshared_tier::memory_headroom::{CgroupSample, HostScope, MemorySample, shared_headroom};

use super::CascadeError;

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

pub(crate) const GUEST_FLOOR_BYTES: u64 = 512 * MIB;
pub(crate) const HOST_FLOOR_MIN_BYTES: u64 = 2 * GIB;
pub(crate) const MAX_STACK_MEM_LIMIT_BYTES: u64 = 4 * GIB;
pub(crate) const MAX_STACK_SAMPLE_AGE_MS: u64 = 5_000;
/// Worst-case incompressible + zsmalloc/metadata overhead ratio (108% of logical size).
const WORST_CASE_OVERHEAD_NUM: u128 = 108;
const WORST_CASE_OVERHEAD_DEN: u128 = 100;

/// Fresh independent guest, host, and cgroup samples captured prior to activation.
#[derive(Clone, Debug)]
pub(crate) struct FreshMemory {
    pub(crate) guest: MemorySample,
    pub(crate) host: HostScope,
    pub(crate) cgroups: Option<Vec<CgroupSample>>,
    pub(crate) now_unix_ms: u64,
}

/// Phase-specific costs, floors, and backing/teardown capacity for stacking admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct StackRequest {
    pub(crate) host_policy_floor_bytes: u64,
    pub(crate) guest_pending_bytes: u64,
    pub(crate) host_pending_bytes: u64,
    pub(crate) fixed_costs_bytes: u64,
    pub(crate) approved_increment_bytes: u64,
    pub(crate) page_size_bytes: u64,
    pub(crate) logical_zram_bytes: u64,
    pub(crate) backing_free_bytes: u64,
    pub(crate) teardown_safe_capacity_bytes: u64,
}

/// Admitted strictly positive, page-aligned ZRAM `mem_limit` and worst-case proof.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Limits {
    pub(crate) mem_limit_bytes: u64,
    pub(crate) worst_case_storage_bytes: u64,
    pub(crate) guest_reserve_bytes: u64,
    pub(crate) host_reserve_bytes: u64,
    pub(crate) shared_headroom_bytes: u64,
}

/// Computes worst-case incompressible + allocator storage upper bound for `logical_bytes`.
pub(crate) fn worst_case_zram_bytes(logical_bytes: u64) -> Result<u64, CascadeError> {
    let widened = u128::from(logical_bytes)
        .checked_mul(WORST_CASE_OVERHEAD_NUM)
        .ok_or_else(|| CascadeError::Precondition("zram worst-case bound overflow".into()))?
        .div_ceil(WORST_CASE_OVERHEAD_DEN);
    u64::try_from(widened)
        .map_err(|_| CascadeError::Precondition("zram worst-case bound exceeds u64".into()))
}

/// Evaluates `contract requirement` stacking memory grant using [`shared_headroom`].
pub(crate) fn admit(sample: &FreshMemory, request: &StackRequest) -> Result<Limits, CascadeError> {
    if request.page_size_bytes == 0
        || !request.page_size_bytes.is_power_of_two()
        || request.logical_zram_bytes == 0
        || request.approved_increment_bytes == 0
    {
        return Err(CascadeError::Precondition(
            "stack memory request has zero size, increment, or invalid page size".into(),
        ));
    }
    let guest_reserve_bytes = GUEST_FLOOR_BYTES
        .checked_add(request.guest_pending_bytes)
        .ok_or_else(|| CascadeError::Precondition("guest reserve overflow".into()))?;
    let host_reserve_bytes = request
        .host_policy_floor_bytes
        .max(HOST_FLOOR_MIN_BYTES)
        .checked_add(request.host_pending_bytes)
        .ok_or_else(|| CascadeError::Precondition("host reserve overflow".into()))?;

    let shared_headroom_bytes = shared_headroom(
        sample.guest,
        sample.host,
        sample.cgroups.as_deref(),
        guest_reserve_bytes,
        host_reserve_bytes,
        sample.now_unix_ms,
        MAX_STACK_SAMPLE_AGE_MS,
    )
    .ok_or_else(|| {
        CascadeError::Precondition(
            "fresh guest, host physical/commit, or cgroup-ancestor headroom unavailable".into(),
        )
    })?;

    let grant = shared_headroom_bytes.min(request.approved_increment_bytes);
    let after_fixed = grant
        .checked_sub(request.fixed_costs_bytes)
        .ok_or_else(|| {
            CascadeError::Precondition(
                "available headroom cannot cover fixed activation costs".into(),
            )
        })?;
    let guest_quarter = sample.guest.total_bytes / 4;
    let bounded = after_fixed
        .min(guest_quarter)
        .min(MAX_STACK_MEM_LIMIT_BYTES);
    let mem_limit_bytes = (bounded / request.page_size_bytes) * request.page_size_bytes;
    if mem_limit_bytes == 0 {
        return Err(CascadeError::Precondition(
            "admitted ZRAM mem_limit rounds to zero (zero disables kernel limit)".into(),
        ));
    }

    let worst_case_storage_bytes = worst_case_zram_bytes(request.logical_zram_bytes)?;
    if worst_case_storage_bytes > mem_limit_bytes {
        return Err(CascadeError::Precondition(
            "worst-case incompressible ZRAM footprint exceeds admitted positive mem_limit".into(),
        ));
    }
    if request.backing_free_bytes < request.logical_zram_bytes
        || request.teardown_safe_capacity_bytes < request.logical_zram_bytes
    {
        return Err(CascadeError::Precondition(
            "independent backing or safe teardown capacity cannot cover managed logical ZRAM size"
                .into(),
        ));
    }

    Ok(Limits {
        mem_limit_bytes,
        worst_case_storage_bytes,
        guest_reserve_bytes,
        host_reserve_bytes,
        shared_headroom_bytes,
    })
}
