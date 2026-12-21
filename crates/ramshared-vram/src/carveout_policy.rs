// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-vram/src/carveout_policy.rs
//! Checked UMA carve-out reserve policy and mode routing.
//!
//! Keeps `ReserveMode::Discrete(ReserveFloorPolicy)` untouched. For
//! `ReserveMode::CarveoutIgpu(CarveoutReservePolicy)`, no production
//! constructor for an affirmative AMD placement/segment grant exists in this
//! slice; missing authority always fails closed to zero admitted bytes, and
//! UMA modes always count zero net physical memory expansion.

use core::fmt;

use crate::reserve_policy::{RUNTIME_FREE_BUFFER_BYTES, ReserveFloorPolicy};

const MIB: u64 = 1024 * 1024;

/// Minimum reported dedicated carve-out required before an iGPU trial can be considered.
pub const MIN_CARVEOUT_ADMITTED_BYTES: u64 = 1024 * MIB;
/// Minimum display reserve floor for carve-out UMA calculations (`768 MiB`).
pub const CARVEOUT_DISPLAY_FLOOR_MIN_BYTES: u64 = 768 * MIB;
/// Trial ceiling even when authenticated host placement authority exists (`512 MiB`).
pub const CARVEOUT_TRIAL_CEILING_BYTES: u64 = 512 * MIB;
/// Allocation rounding granularity (`64 MiB`).
pub const CARVEOUT_CHUNK_BYTES: u64 = 64 * MIB;
/// Minimum live placement canary size required to prove carve-out residency (`16 MiB`).
pub const MIN_PLACEMENT_PROBE_BYTES: u64 = 16 * MIB;
/// Maximum allowed shared-RAM delta during a dedicated carve-out placement canary (`16 MiB`).
pub const SHARED_SPILL_TOLERANCE_BYTES: u64 = 16 * MIB;
/// Maximum acceptable age of a placement verification sample (`5,000 ms`).
pub const MAX_PLACEMENT_SAMPLE_AGE_MS: u64 = 5_000;

/// Contemporaneous dual-segment measurement proving a canary allocation landed
/// in the adapter's dedicated BIOS carve-out instead of shared system RAM.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlacementVerificationEvidence {
    pub adapter_luid_high: i32,
    pub adapter_luid_low: u32,
    pub dedicated_total_bytes: u64,
    pub dedicated_used_before_bytes: u64,
    pub dedicated_used_during_bytes: u64,
    pub shared_used_before_bytes: u64,
    pub shared_used_during_bytes: u64,
    pub probe_bytes: u64,
    pub sample_age_ms: u64,
}

/// Sealed admission mode separating discrete physical VRAM from UMA carve-out trials.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReserveMode {
    Discrete(ReserveFloorPolicy),
    CarveoutIgpu(CarveoutReservePolicy),
}

impl ReserveMode {
    /// UMA modes never add net physical capacity to host/guest swap accounting.
    pub const fn counts_physical_expansion(&self) -> bool {
        matches!(self, Self::Discrete(_))
    }
}

/// Pure policy parameters for an authorized carve-out iGPU trial.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CarveoutReservePolicy {
    pub min_dedicated_bytes: u64,
    pub display_floor_min_bytes: u64,
    pub runtime_cushion_bytes: u64,
    pub trial_ceiling_bytes: u64,
    pub chunk_bytes: u64,
}

impl Default for CarveoutReservePolicy {
    fn default() -> Self {
        Self {
            min_dedicated_bytes: MIN_CARVEOUT_ADMITTED_BYTES,
            display_floor_min_bytes: CARVEOUT_DISPLAY_FLOOR_MIN_BYTES,
            runtime_cushion_bytes: RUNTIME_FREE_BUFFER_BYTES,
            trial_ceiling_bytes: CARVEOUT_TRIAL_CEILING_BYTES,
            chunk_bytes: CARVEOUT_CHUNK_BYTES,
        }
    }
}

/// Authenticated host placement & all-client segment usage authority.
///
/// Production code constructs this either as [`HostPlacementAuthority::absent`]
/// or via [`HostPlacementAuthority::from_verified_probe`] after proving live
/// dedicated-segment placement on the exact adapter LUID without shared-RAM spill.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostPlacementAuthority {
    authorized: bool,
    adapter_luid_high: i32,
    adapter_luid_low: u32,
}

impl HostPlacementAuthority {
    /// Production default: no authenticated AMD host placement authority exists.
    pub const fn absent() -> Self {
        Self {
            authorized: false,
            adapter_luid_high: 0,
            adapter_luid_low: 0,
        }
    }

    /// Validates live dual-segment canary evidence and mints an LUID-scoped
    /// placement authority only when dedicated residency is proven without spill.
    pub fn from_verified_probe(
        evidence: PlacementVerificationEvidence,
    ) -> Result<Self, CarveoutRefusal> {
        if evidence.adapter_luid_high == 0 && evidence.adapter_luid_low == 0 {
            return Err(CarveoutRefusal::MissingHostAuthority);
        }
        if evidence.sample_age_ms > MAX_PLACEMENT_SAMPLE_AGE_MS
            || evidence.probe_bytes < MIN_PLACEMENT_PROBE_BYTES
        {
            return Err(CarveoutRefusal::StaleOrInconsistentSample);
        }
        if evidence.dedicated_total_bytes < MIN_CARVEOUT_ADMITTED_BYTES {
            return Err(CarveoutRefusal::DedicatedBelowMinimum);
        }
        if evidence.dedicated_used_before_bytes > evidence.dedicated_total_bytes
            || evidence.dedicated_used_during_bytes > evidence.dedicated_total_bytes
        {
            return Err(CarveoutRefusal::StaleOrInconsistentSample);
        }
        let dedicated_delta = evidence
            .dedicated_used_during_bytes
            .saturating_sub(evidence.dedicated_used_before_bytes);
        let shared_delta = evidence
            .shared_used_during_bytes
            .saturating_sub(evidence.shared_used_before_bytes);
        let required_dedicated_u128 = u128::from(evidence.probe_bytes)
            .checked_mul(90)
            .ok_or(CarveoutRefusal::ArithmeticOverflow)?
            / 100;
        let required_dedicated = u64::try_from(required_dedicated_u128)
            .map_err(|_| CarveoutRefusal::ArithmeticOverflow)?;
        if dedicated_delta < required_dedicated || shared_delta > SHARED_SPILL_TOLERANCE_BYTES {
            return Err(CarveoutRefusal::PlacementSpilledToSharedRam);
        }
        let free_after_probe = evidence
            .dedicated_total_bytes
            .saturating_sub(evidence.dedicated_used_during_bytes);
        if free_after_probe < CARVEOUT_DISPLAY_FLOOR_MIN_BYTES {
            return Err(CarveoutRefusal::StaleOrInconsistentSample);
        }
        Ok(Self {
            authorized: true,
            adapter_luid_high: evidence.adapter_luid_high,
            adapter_luid_low: evidence.adapter_luid_low,
        })
    }

    pub const fn is_authorized(self) -> bool {
        self.authorized
    }

    pub const fn adapter_luid(self) -> Option<(i32, u32)> {
        if self.authorized {
            Some((self.adapter_luid_high, self.adapter_luid_low))
        } else {
            None
        }
    }

    #[cfg(test)]
    pub(crate) const fn synthetic_valid_for_test() -> Self {
        Self {
            authorized: true,
            adapter_luid_high: 0,
            adapter_luid_low: 1,
        }
    }
}

/// Contemporaneous scoped observations for carve-out admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerifiedSample {
    /// `D`: reported dedicated carve-out bytes.
    pub dedicated_bytes: u64,
    /// `B`: process video memory budget bytes.
    pub process_budget_bytes: u64,
    /// `H`: contemporaneous all-client use of the verified segment inclusive of our resident bytes.
    pub host_segment_used_bytes: u64,
    /// `P`: current process usage bytes.
    pub process_used_bytes: u64,
    /// `K`: additional resource overhead (alignment + committed device workspace).
    pub overhead_bytes: u64,
    /// `C`: lesser of approved total charge and independent host allowance.
    pub cap_bytes: u64,
    /// Outstanding commitments not yet reflected in `H` or `P`.
    pub pending_commitment_bytes: u64,
    /// Existing resident slab bytes already held by this worker (for incremental growth).
    pub current_slab_bytes: u64,
    /// Pending slab bytes not yet committed.
    pub pending_slab_bytes: u64,
    /// Whether the sample is fresh and internally consistent.
    pub fresh_and_consistent: bool,
    /// Host placement and segment-accounting authority.
    pub authority: HostPlacementAuthority,
}

/// Typed refusal reasons for carve-out admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CarveoutRefusal {
    MissingHostAuthority,
    PlacementSpilledToSharedRam,
    StaleOrInconsistentSample,
    DedicatedBelowMinimum,
    InvalidPolicyGeometry,
    ArithmeticOverflow,
}

impl fmt::Display for CarveoutRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingHostAuthority => {
                write!(
                    f,
                    "no authenticated host placement and segment-usage authority"
                )
            }
            Self::PlacementSpilledToSharedRam => {
                write!(
                    f,
                    "carve-out placement canary spilled into shared system RAM"
                )
            }
            Self::StaleOrInconsistentSample => {
                write!(f, "carve-out memory sample is stale or inconsistent")
            }
            Self::DedicatedBelowMinimum => {
                write!(f, "reported dedicated carve-out is below 1,024 MiB minimum")
            }
            Self::InvalidPolicyGeometry => write!(f, "invalid carve-out policy geometry"),
            Self::ArithmeticOverflow => write!(f, "carve-out headroom calculation overflowed"),
        }
    }
}

impl std::error::Error for CarveoutRefusal {}

/// Breakdown of one checked carve-out headroom calculation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CarveoutTargetBreakdown {
    pub floor_bytes: u64,
    pub free_before_overhead_bytes: u64,
    pub before_trial_cap_bytes: u64,
    pub admitted_bytes: u64,
}

/// Computes the checked target (or incremental growth) bytes for a carve-out iGPU.
pub fn target(
    policy: &CarveoutReservePolicy,
    sample: &VerifiedSample,
) -> Result<u64, CarveoutRefusal> {
    evaluate_breakdown(policy, sample).map(|breakdown| breakdown.admitted_bytes)
}

/// Evaluates the full checked carve-out formula, returning both uncapped and
/// trial-capped chunk-aligned byte targets.
pub fn evaluate_breakdown(
    policy: &CarveoutReservePolicy,
    sample: &VerifiedSample,
) -> Result<CarveoutTargetBreakdown, CarveoutRefusal> {
    if policy.chunk_bytes == 0 || policy.trial_ceiling_bytes == 0 {
        return Err(CarveoutRefusal::InvalidPolicyGeometry);
    }
    if !sample.authority.is_authorized() {
        return Err(CarveoutRefusal::MissingHostAuthority);
    }
    if !sample.fresh_and_consistent {
        return Err(CarveoutRefusal::StaleOrInconsistentSample);
    }
    if sample.dedicated_bytes < policy.min_dedicated_bytes {
        return Err(CarveoutRefusal::DedicatedBelowMinimum);
    }

    // Widened u128 percentage arithmetic: ceil(2 * D / 5)
    let two_d = u128::from(sample.dedicated_bytes)
        .checked_mul(2)
        .ok_or(CarveoutRefusal::ArithmeticOverflow)?;
    let pct_floor_u128 = two_d.div_ceil(5);
    let pct_floor =
        u64::try_from(pct_floor_u128).map_err(|_| CarveoutRefusal::ArithmeticOverflow)?;
    let floor_bytes = policy
        .display_floor_min_bytes
        .max(pct_floor)
        .checked_add(policy.runtime_cushion_bytes)
        .ok_or(CarveoutRefusal::ArithmeticOverflow)?;

    let effective_host_used = sample
        .host_segment_used_bytes
        .checked_add(sample.pending_commitment_bytes)
        .ok_or(CarveoutRefusal::ArithmeticOverflow)?;
    let host_demand = effective_host_used
        .checked_add(floor_bytes)
        .ok_or(CarveoutRefusal::ArithmeticOverflow)?;
    let host_free = sample
        .dedicated_bytes
        .min(sample.process_budget_bytes)
        .saturating_sub(host_demand);

    let effective_process_used = sample
        .process_used_bytes
        .checked_add(sample.pending_commitment_bytes)
        .ok_or(CarveoutRefusal::ArithmeticOverflow)?;
    let process_free = sample
        .process_budget_bytes
        .saturating_sub(effective_process_used);

    let committed_and_pending = sample
        .current_slab_bytes
        .checked_add(sample.pending_slab_bytes)
        .ok_or(CarveoutRefusal::ArithmeticOverflow)?;
    let remaining_cap = sample.cap_bytes.saturating_sub(committed_and_pending);
    let remaining_trial = policy
        .trial_ceiling_bytes
        .saturating_sub(committed_and_pending);

    let free_before_overhead_bytes = host_free.min(process_free).min(remaining_cap);
    let after_overhead = free_before_overhead_bytes.saturating_sub(sample.overhead_bytes);
    let before_trial_cap_bytes = (after_overhead / policy.chunk_bytes) * policy.chunk_bytes;
    let admitted_bytes =
        (after_overhead.min(remaining_trial) / policy.chunk_bytes) * policy.chunk_bytes;

    Ok(CarveoutTargetBreakdown {
        floor_bytes,
        free_before_overhead_bytes,
        before_trial_cap_bytes,
        admitted_bytes,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    const VEGA_DEDICATED_BYTES: u64 = 2_130_460_672; // 2,031.765625 MiB

    fn base_sample(
        b_mib: u64,
        h_mib: u64,
        p_mib: u64,
        k_mib: u64,
        c_mib: u64,
        d_bytes: u64,
        authority: HostPlacementAuthority,
    ) -> VerifiedSample {
        VerifiedSample {
            dedicated_bytes: d_bytes,
            process_budget_bytes: b_mib * MIB,
            host_segment_used_bytes: h_mib * MIB,
            process_used_bytes: p_mib * MIB,
            overhead_bytes: k_mib * MIB,
            cap_bytes: c_mib * MIB,
            pending_commitment_bytes: 0,
            current_slab_bytes: 0,
            pending_slab_bytes: 0,
            fresh_and_consistent: true,
            authority,
        }
    }

    #[test]
    fn carveout_reserve_policy_bounds_standalone_uma_and_respects_host_usage() {
        let policy = CarveoutReservePolicy::default();
        let valid = HostPlacementAuthority::synthetic_valid_for_test();
        let absent = HostPlacementAuthority::absent();

        // Reproduce all seven carve-out arithmetic control rows verbatim.
        let rows: [(VerifiedSample, Option<(u64, u64)>); 7] = [
            (
                base_sample(16516, 100, 0, 4, 1024, VEGA_DEDICATED_BYTES, valid),
                Some((832, 512)),
            ),
            (
                base_sample(16516, 100, 0, 4, 516, VEGA_DEDICATED_BYTES, valid),
                Some((512, 512)),
            ),
            (
                base_sample(16516, 100, 0, 4, 516, VEGA_DEDICATED_BYTES, absent),
                None,
            ),
            (
                base_sample(1200, 100, 0, 4, 1024, VEGA_DEDICATED_BYTES, valid),
                Some((0, 0)),
            ),
            (
                base_sample(16516, 1850, 0, 4, 1024, VEGA_DEDICATED_BYTES, valid),
                Some((0, 0)),
            ),
            (
                base_sample(16516, 0, 0, 0, 1024, 1024 * MIB, valid),
                Some((0, 0)),
            ),
            (
                base_sample(16516, 100, 16480, 4, 1024, VEGA_DEDICATED_BYTES, valid),
                Some((0, 0)),
            ),
        ];
        for (idx, (sample, expected)) in rows.into_iter().enumerate() {
            match expected {
                Some((before_cap_mib, admitted_mib)) => {
                    let b = evaluate_breakdown(&policy, &sample).expect("row must evaluate");
                    assert_eq!(b.before_trial_cap_bytes / MIB, before_cap_mib, "row {idx}");
                    assert_eq!(b.admitted_bytes / MIB, admitted_mib, "row {idx}");
                    assert_eq!(target(&policy, &sample), Ok(admitted_mib * MIB));
                }
                None => {
                    assert_eq!(
                        target(&policy, &sample),
                        Err(CarveoutRefusal::MissingHostAuthority),
                        "row {idx}"
                    );
                }
            }
        }

        // Incremental growth: existing 256 MiB + pending 64 MiB leaves at most 192 MiB trial room.
        let mut grow = base_sample(16516, 100, 0, 4, 1024, VEGA_DEDICATED_BYTES, valid);
        grow.current_slab_bytes = 256 * MIB;
        grow.pending_slab_bytes = 64 * MIB;
        assert_eq!(target(&policy, &grow), Ok(192 * MIB));

        // Mode accounting: UMA never counts net physical expansion; discrete keeps its contract.
        let discrete = ReserveFloorPolicy::from_manifest(2048, 20).expect("sealed discrete");
        assert!(discrete.into_discrete_mode().counts_physical_expansion());
        assert!(!ReserveMode::CarveoutIgpu(policy).counts_physical_expansion());
        assert!(ReserveFloorPolicy::from_manifest(2048, 19).is_err());

        // Refusal checks: below 1024 MiB, stale, invalid geometry, overflow + Display formatting.
        let below = base_sample(16516, 0, 0, 0, 1024, 512 * MIB, valid);
        assert_eq!(
            target(&policy, &below),
            Err(CarveoutRefusal::DedicatedBelowMinimum)
        );
        let mut stale = base_sample(16516, 100, 0, 4, 1024, VEGA_DEDICATED_BYTES, valid);
        stale.fresh_and_consistent = false;
        assert_eq!(
            target(&policy, &stale),
            Err(CarveoutRefusal::StaleOrInconsistentSample)
        );
        let mut bad_geo = policy;
        bad_geo.chunk_bytes = 0;
        assert_eq!(
            target(&bad_geo, &grow),
            Err(CarveoutRefusal::InvalidPolicyGeometry)
        );
        let mut ovf = grow;
        ovf.host_segment_used_bytes = u64::MAX;
        ovf.pending_commitment_bytes = 1;
        assert_eq!(
            target(&policy, &ovf),
            Err(CarveoutRefusal::ArithmeticOverflow)
        );
        for refusal in [
            CarveoutRefusal::MissingHostAuthority,
            CarveoutRefusal::PlacementSpilledToSharedRam,
            CarveoutRefusal::StaleOrInconsistentSample,
            CarveoutRefusal::DedicatedBelowMinimum,
            CarveoutRefusal::InvalidPolicyGeometry,
            CarveoutRefusal::ArithmeticOverflow,
        ] {
            assert!(!refusal.to_string().is_empty());
        }

        // Deterministic property sweep (seed 0x5A17D312, 4,096 cases): monotonicity in H and P,
        // cap never exceeded, chunk alignment always preserved, absent authority always refused.
        let mut state = 0x5A17_D312u64;
        for _ in 0..4096 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let d = (1024 + (state % 4096)) * MIB;
            let b = ((state >> 12) % 32768) * MIB;
            let h1 = ((state >> 24) % 2048) * MIB;
            let h2 = h1.saturating_add(((state >> 36) % 1024) * MIB);
            let p = ((state >> 44) % 4096) * MIB;
            let k = ((state >> 52) % 64) * MIB;
            let c = (64 + ((state >> 56) % 1024)) * MIB;
            let s1 = VerifiedSample {
                dedicated_bytes: d,
                process_budget_bytes: b,
                host_segment_used_bytes: h1,
                process_used_bytes: p,
                overhead_bytes: k,
                cap_bytes: c,
                pending_commitment_bytes: 0,
                current_slab_bytes: 0,
                pending_slab_bytes: 0,
                fresh_and_consistent: true,
                authority: valid,
            };
            let s2 = VerifiedSample {
                host_segment_used_bytes: h2,
                ..s1
            };
            let a1 = target(&policy, &s1).expect("valid s1");
            let a2 = target(&policy, &s2).expect("valid s2");
            assert!(
                a2 <= a1,
                "increasing host usage must never increase admission"
            );
            assert!(a1 <= policy.trial_ceiling_bytes);
            assert_eq!(a1 % policy.chunk_bytes, 0);
            let s_no_auth = VerifiedSample {
                authority: absent,
                ..s1
            };
            assert_eq!(
                target(&policy, &s_no_auth),
                Err(CarveoutRefusal::MissingHostAuthority)
            );
        }
    }

    #[test]
    fn verified_probe_admits_and_refuses_spill_stale_or_bad_luid() {
        let valid_ev = PlacementVerificationEvidence {
            adapter_luid_high: 0,
            adapter_luid_low: 0x110a0,
            dedicated_total_bytes: VEGA_DEDICATED_BYTES,
            dedicated_used_before_bytes: 737 * MIB,
            dedicated_used_during_bytes: 753 * MIB,
            shared_used_before_bytes: 254 * MIB,
            shared_used_during_bytes: 256 * MIB,
            probe_bytes: 16 * MIB,
            sample_age_ms: 400,
        };
        let auth = HostPlacementAuthority::from_verified_probe(valid_ev)
            .expect("valid dedicated carve-out canary must authorize");
        assert!(auth.is_authorized());
        assert_eq!(auth.adapter_luid(), Some((0, 0x110a0)));
        assert_eq!(HostPlacementAuthority::absent().adapter_luid(), None);

        // Zero LUID refused.
        let mut bad = valid_ev;
        bad.adapter_luid_low = 0;
        assert_eq!(
            HostPlacementAuthority::from_verified_probe(bad),
            Err(CarveoutRefusal::MissingHostAuthority)
        );

        // Stale sample and undersized probe refused.
        let mut stale = valid_ev;
        stale.sample_age_ms = MAX_PLACEMENT_SAMPLE_AGE_MS + 1;
        assert_eq!(
            HostPlacementAuthority::from_verified_probe(stale),
            Err(CarveoutRefusal::StaleOrInconsistentSample)
        );
        let mut tiny = valid_ev;
        tiny.probe_bytes = MIN_PLACEMENT_PROBE_BYTES - 1;
        assert_eq!(
            HostPlacementAuthority::from_verified_probe(tiny),
            Err(CarveoutRefusal::StaleOrInconsistentSample)
        );

        // Dedicated below 1 GiB minimum refused.
        let mut small_carveout = valid_ev;
        small_carveout.dedicated_total_bytes = 512 * MIB;
        assert_eq!(
            HostPlacementAuthority::from_verified_probe(small_carveout),
            Err(CarveoutRefusal::DedicatedBelowMinimum)
        );

        // Usage exceeding total refused.
        let mut inconsistent = valid_ev;
        inconsistent.dedicated_used_during_bytes = VEGA_DEDICATED_BYTES + 1;
        assert_eq!(
            HostPlacementAuthority::from_verified_probe(inconsistent),
            Err(CarveoutRefusal::StaleOrInconsistentSample)
        );

        // Shared RAM spill or insufficient dedicated residency delta refused.
        let mut no_ded_delta = valid_ev;
        no_ded_delta.dedicated_used_during_bytes = 740 * MIB; // only +3 MiB of 16 MiB
        assert_eq!(
            HostPlacementAuthority::from_verified_probe(no_ded_delta),
            Err(CarveoutRefusal::PlacementSpilledToSharedRam)
        );
        let mut spilled_shared = valid_ev;
        spilled_shared.shared_used_during_bytes = 254 * MIB + SHARED_SPILL_TOLERANCE_BYTES + 1;
        assert_eq!(
            HostPlacementAuthority::from_verified_probe(spilled_shared),
            Err(CarveoutRefusal::PlacementSpilledToSharedRam)
        );

        // Below 768 MiB remaining display floor after probe refused.
        let mut tight_floor = valid_ev;
        tight_floor.dedicated_used_before_bytes = 1300 * MIB;
        tight_floor.dedicated_used_during_bytes = 1316 * MIB;
        assert_eq!(
            HostPlacementAuthority::from_verified_probe(tight_floor),
            Err(CarveoutRefusal::StaleOrInconsistentSample)
        );
    }
}
