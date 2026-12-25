// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/d3d12/host_placement.rs
//! Pure locale-invariant Windows WDDM per-LUID segment parsers and `B1` evidence
//! builder, paired with bounded Windows interop probes in `win_probe.rs`.
//!
//! Reads Windows host `\GPU Adapter Memory(luid_<hi>_<lo>_phys_0)\{Dedicated Usage,Shared Usage}`
//! as invariant ASCII integer records (`PATH|UINT64`) so localized Windows decimal
//! separators (e.g. `pt-BR`) never corrupt byte measurements, and refuses any
//! mismatched LUID, missing counter, or truncated/oversized payload.

mod win_probe;

use std::time::{Duration, Instant};

use ramshared_vram::{CarveoutRefusal, HostPlacementAuthority, PlacementVerificationEvidence};

use super::DeviceError;
use super::com_abi::DxcoreHardwareId;
use crate::AdapterLuid;

pub use win_probe::{observe_wddm_segment_windows, resolve_windows_host_luid};

/// Maximum bytes read from the bounded Windows WDDM observer stdout (`64 KiB`).
pub const MAX_WDDM_PROBE_BYTES: usize = 64 * 1024;
/// Default wall timeout for a bounded Windows WDDM counter snapshot, capped by evidence freshness.
pub const DEFAULT_WDDM_PROBE_TIMEOUT: Duration =
    Duration::from_millis(ramshared_vram::MAX_PLACEMENT_SAMPLE_AGE_MS);

/// Point-in-time Windows WDDM segment usage for one exact adapter LUID.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WddmSegmentSample {
    pub adapter_luid: AdapterLuid,
    pub dedicated_usage_bytes: u64,
    pub shared_usage_bytes: u64,
    pub observed_at: Instant,
}

/// Formats the canonical Windows WDDM counter token for `luid` (`luid_0xHHHHHHHH_0xLLLLLLLL_phys_0`).
pub fn wddm_luid_token(luid: AdapterLuid) -> String {
    format!("luid_0x{:08x}_0x{:08x}_phys_0", luid.high, luid.low)
}

/// Pure, zero-dependency parser for invariant `PATH|UINT64` lines emitted by the
/// Windows WDDM GPU Adapter Memory query.
///
/// Requires BOTH `dedicated usage` AND `shared usage` lines matching the exact
/// `luid_0xHHHHHHHH_0xLLLLLLLL_phys_0` token; rejects zero-LUID, oversized input,
/// duplicate conflicting lines, non-integer values, or missing counters.
pub fn parse_wddm_counter_lines(
    raw: &[u8],
    luid: AdapterLuid,
    observed_at: Instant,
) -> Result<WddmSegmentSample, DeviceError> {
    if (luid.high == 0 && luid.low == 0) || raw.is_empty() || raw.len() > MAX_WDDM_PROBE_BYTES {
        return Err(DeviceError::Unavailable("wddm_counter_invalid"));
    }
    let text =
        std::str::from_utf8(raw).map_err(|_| DeviceError::Unavailable("wddm_counter_utf8"))?;
    let instance = format!("gpu adapter memory({})", wddm_luid_token(luid));
    let mut dedicated: Option<u64> = None;
    let mut shared: Option<u64> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((path, val_str)) = line.rsplit_once('|') else {
            return Err(DeviceError::Unavailable("wddm_counter_format"));
        };
        let val = val_str
            .trim()
            .parse::<u64>()
            .map_err(|_| DeviceError::Unavailable("wddm_counter_value"))?;
        let path_lc = path.trim().to_ascii_lowercase();
        let mut parts = path_lc.rsplit('\\');
        let counter = parts.next();
        if parts.next() != Some(instance.as_str()) {
            continue;
        }
        if counter == Some("dedicated usage") {
            if dedicated.replace(val).is_some() {
                return Err(DeviceError::Unavailable("wddm_counter_duplicate"));
            }
        } else if counter == Some("shared usage") && shared.replace(val).is_some() {
            return Err(DeviceError::Unavailable("wddm_counter_duplicate"));
        }
    }

    let (Some(dedicated_usage_bytes), Some(shared_usage_bytes)) = (dedicated, shared) else {
        return Err(DeviceError::Unavailable("wddm_luid_not_found"));
    };
    Ok(WddmSegmentSample {
        adapter_luid: luid,
        dedicated_usage_bytes,
        shared_usage_bytes,
        observed_at,
    })
}

/// Builds checked `PlacementVerificationEvidence` and validates it into a
/// `HostPlacementAuthority` via `ramshared-vram::carveout_policy`.
pub fn build_verified_authority(
    dedicated_total_bytes: u64,
    before: WddmSegmentSample,
    during: WddmSegmentSample,
    probe_bytes: u64,
    now: Instant,
) -> Result<(PlacementVerificationEvidence, HostPlacementAuthority), CarveoutRefusal> {
    if before.adapter_luid != during.adapter_luid
        || during.observed_at < before.observed_at
        || during.observed_at > now
    {
        return Err(CarveoutRefusal::StaleOrInconsistentSample);
    }
    let age_ms = u64::try_from(
        now.saturating_duration_since(before.observed_at)
            .as_millis(),
    )
    .unwrap_or(u64::MAX);
    let evidence = PlacementVerificationEvidence {
        adapter_luid_high: before.adapter_luid.high as i32,
        adapter_luid_low: before.adapter_luid.low,
        dedicated_total_bytes,
        dedicated_used_before_bytes: before.dedicated_usage_bytes,
        dedicated_used_during_bytes: during.dedicated_usage_bytes,
        shared_used_before_bytes: before.shared_usage_bytes,
        shared_used_during_bytes: during.shared_usage_bytes,
        probe_bytes,
        sample_age_ms: age_ms,
    };
    let authority = HostPlacementAuthority::from_verified_probe(evidence)?;
    Ok((evidence, authority))
}

impl super::LiveCanaryOutcome {
    /// Recheck the measurement window after pipeline compilation, with
    /// the driver's actual local process charge and budget.
    pub fn initial_target(
        &self,
        budget: super::com_abi::DxcoreMemoryBudgetOutput,
        requested: u64,
        now: Instant,
    ) -> Result<u64, CarveoutRefusal> {
        let total = self.evidence.dedicated_total_bytes;
        let (_, authority) = build_verified_authority(
            total,
            self.before,
            self.during,
            self.evidence.probe_bytes,
            now,
        )?;
        if self.authority != authority
            || self.host_luid != self.before.adapter_luid
            || self.after.adapter_luid != self.host_luid
            || self.after.observed_at < self.during.observed_at
            || self.after.observed_at > now
            || budget.budget == 0
        {
            return Err(CarveoutRefusal::StaleOrInconsistentSample);
        }
        let policy = super::carveout_reserve_policy();
        let sample = ramshared_vram::VerifiedSample {
            dedicated_bytes: total,
            process_budget_bytes: budget.budget,
            host_segment_used_bytes: self.after.dedicated_usage_bytes,
            process_used_bytes: budget.current_usage,
            overhead_bytes: 0,
            cap_bytes: requested.min(policy.trial_ceiling_bytes),
            pending_commitment_bytes: 0,
            current_slab_bytes: 0,
            pending_slab_bytes: 0,
            fresh_and_consistent: true,
            authority,
        };
        ramshared_vram::carveout_policy::target(&policy, &sample)
    }
}

/// Pure, zero-dependency parser for invariant `VEN|DEV|SUBSYS|REV|LUID_HI|LUID_LO|DED_BYTES`
/// lines emitted by Windows `CreateDXGIFactory1`/`DXGI_ADAPTER_DESC1`.
///
/// Requires strictly ONE unique matching hardware adapter on the exact 5-tuple
/// `(vendor_id, device_id, sub_sys_id, revision, dedicated_total_bytes)` and
/// refuses `0` matches, `>= 2` ambiguous matches, zero LUIDs, or malformed rows.
pub fn resolve_host_luid_from_dxgi_lines(
    raw: &[u8],
    hw_id: DxcoreHardwareId,
    dedicated_total_bytes: u64,
) -> Result<AdapterLuid, DeviceError> {
    if (hw_id.vendor_id == 0 && hw_id.device_id == 0)
        || dedicated_total_bytes == 0
        || raw.is_empty()
        || raw.len() > MAX_WDDM_PROBE_BYTES
    {
        return Err(DeviceError::Unavailable("dxgi_map_invalid"));
    }
    let text = std::str::from_utf8(raw).map_err(|_| DeviceError::Unavailable("dxgi_map_utf8"))?;
    let mut matched: Option<AdapterLuid> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() != 7 {
            return Err(DeviceError::Unavailable("dxgi_map_format"));
        }
        let ven = parse_hex_u32(parts[0])?;
        let dev = parse_hex_u32(parts[1])?;
        let sub = parse_hex_u32(parts[2])?;
        let rev = parse_hex_u32(parts[3])?;
        let luid_hi = parse_hex_u32(parts[4])?;
        let luid_lo = parse_hex_u32(parts[5])?;
        let ded = parts[6]
            .trim()
            .parse::<u64>()
            .map_err(|_| DeviceError::Unavailable("dxgi_map_value"))?;
        if ven == hw_id.vendor_id
            && dev == hw_id.device_id
            && sub == hw_id.sub_sys_id
            && rev == hw_id.revision
            && ded == dedicated_total_bytes
        {
            if luid_hi == 0 && luid_lo == 0 {
                return Err(DeviceError::Unavailable("dxgi_host_luid_zero"));
            }
            let cand = AdapterLuid {
                high: luid_hi,
                low: luid_lo,
            };
            if matched.replace(cand).is_some() {
                return Err(DeviceError::Unavailable("dxgi_host_luid_ambiguous"));
            }
        }
    }

    matched.ok_or(DeviceError::Unavailable("dxgi_host_luid_not_found"))
}

fn parse_hex_u32(raw: &str) -> Result<u32, DeviceError> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u32::from_str_radix(hex, 16).map_err(|_| DeviceError::Unavailable("dxgi_map_hex"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    const MIB: u64 = 1024 * 1024;
    const VEGA_LUID: AdapterLuid = AdapterLuid {
        low: 0x0001_10a0,
        high: 0,
    };

    #[test]
    fn parses_exact_luid_and_refuses_malformed_or_mismatched() {
        let now = Instant::now();
        let raw = b"\r\n\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\dedicated usage|773275648\r\n\\\\host\\gpu adapter memory(luid_0x00000000_0x000122df_phys_0)\\dedicated usage|0\r\n\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\shared usage|266555392\r\n\\\\host\\gpu adapter memory(luid_0x00000000_0x000122df_phys_0)\\shared usage|8192\r\n";

        let sample = parse_wddm_counter_lines(raw, VEGA_LUID, now).expect("exact LUID parses");
        assert_eq!(sample.dedicated_usage_bytes, 773_275_648);
        assert_eq!(sample.shared_usage_bytes, 266_555_392);
        assert_eq!(
            wddm_luid_token(VEGA_LUID),
            "luid_0x00000000_0x000110a0_phys_0"
        );

        let during = WddmSegmentSample {
            adapter_luid: VEGA_LUID,
            dedicated_usage_bytes: sample.dedicated_usage_bytes + 16 * MIB,
            shared_usage_bytes: sample.shared_usage_bytes + MIB,
            observed_at: now + Duration::from_millis(25),
        };
        assert!(build_verified_authority(2_130_460_672, sample, during, 16 * MIB, now).is_err());
        let lines = std::str::from_utf8(raw).unwrap();
        for alias in ["_phys_01", "_phys_0_extra", "_phys_0)\\other(_phys_0"] {
            let invalid = lines.replace("_phys_0", alias);
            assert!(parse_wddm_counter_lines(invalid.as_bytes(), VEGA_LUID, now).is_err());
        }
        let (ev, auth) = build_verified_authority(
            2_130_460_672,
            sample,
            during,
            16 * MIB,
            now + Duration::from_millis(50),
        )
        .expect("verified carve-out canary must mint authority");
        assert!(auth.is_authorized());
        assert_eq!(ev.adapter_luid_low, VEGA_LUID.low);

        let finish = now + Duration::from_millis(50);
        let mut outcome = crate::d3d12::LiveCanaryOutcome {
            host_luid: VEGA_LUID,
            before: sample,
            during,
            after: WddmSegmentSample {
                observed_at: finish,
                ..sample
            },
            evidence: ev,
            authority: auth,
        };
        let mut budget = crate::d3d12::com_abi::DxcoreMemoryBudgetOutput::default();
        assert!(outcome.initial_target(budget, 512 * MIB, finish).is_err());
        budget.budget = ev.dedicated_total_bytes;
        assert!(outcome.initial_target(budget, 512 * MIB, finish).unwrap() > 0);
        budget.current_usage = budget.budget;
        assert_eq!(outcome.initial_target(budget, 512 * MIB, finish), Ok(0));
        budget.current_usage = 0;
        assert!(
            outcome
                .initial_target(budget, 512 * MIB, finish + Duration::from_secs(6))
                .is_err()
        );
        assert!(
            outcome
                .initial_target(budget, 512 * MIB, during.observed_at)
                .is_err()
        );
        outcome.after.adapter_luid.low += 1;
        assert!(outcome.initial_target(budget, 512 * MIB, finish).is_err());

        // Adverse controls (#13):
        let wrong_during = WddmSegmentSample {
            adapter_luid: AdapterLuid {
                low: 0xdead,
                high: 0,
            },
            ..during
        };
        assert_eq!(
            build_verified_authority(2_130_460_672, sample, wrong_during, 16 * MIB, now),
            Err(CarveoutRefusal::StaleOrInconsistentSample)
        );
        assert!(parse_wddm_counter_lines(raw, AdapterLuid { low: 0, high: 0 }, now).is_err());
        assert!(parse_wddm_counter_lines(b"", VEGA_LUID, now).is_err());
        assert!(
            parse_wddm_counter_lines(&vec![b'a'; MAX_WDDM_PROBE_BYTES + 1], VEGA_LUID, now)
                .is_err()
        );
        assert!(parse_wddm_counter_lines(&[0xff, 0xfe], VEGA_LUID, now).is_err());
        assert!(parse_wddm_counter_lines(b"no-pipe-separator", VEGA_LUID, now).is_err());
        assert!(
            parse_wddm_counter_lines(
                b"\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\dedicated usage|12,34",
                VEGA_LUID,
                now
            )
            .is_err()
        );
        assert!(
            parse_wddm_counter_lines(
                b"\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\dedicated usage|1\n\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\dedicated usage|2\n\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\shared usage|3\n",
                VEGA_LUID,
                now
            )
            .is_err()
        );
        assert!(
            parse_wddm_counter_lines(
                b"\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\dedicated usage|1\n\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\shared usage|3\n\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\shared usage|4\n",
                VEGA_LUID,
                now
            )
            .is_err()
        );
        assert!(
            parse_wddm_counter_lines(
                raw,
                AdapterLuid {
                    low: 0x9999,
                    high: 0
                },
                now
            )
            .is_err()
        );

        let hw = DxcoreHardwareId {
            vendor_id: 0x1002,
            device_id: 0x1638,
            sub_sys_id: 0x8809_1043,
            revision: 0xc9,
        };
        let dxgi_raw = b"\r\n0x1002|0x1638|0x88091043|0xc9|0x00000000|0x000110a0|2130460672\r\n0x1414|0x008c|0x00000000|0x00|0x00000000|0x000122df|0\r\n";
        assert_eq!(
            resolve_host_luid_from_dxgi_lines(dxgi_raw, hw, 2_130_460_672),
            Ok(VEGA_LUID)
        );
        let extra = std::str::from_utf8(dxgi_raw)
            .unwrap()
            .replace("2130460672", "2130460672|0");
        assert!(resolve_host_luid_from_dxgi_lines(extra.as_bytes(), hw, 2_130_460_672).is_err());
        let dup_raw = b"0x1002|0x1638|0x88091043|0xc9|0x00000000|0x000110a0|2130460672\n0x1002|0x1638|0x88091043|0xc9|0x00000000|0x000110a1|2130460672\n";
        assert_eq!(
            resolve_host_luid_from_dxgi_lines(dup_raw, hw, 2_130_460_672),
            Err(DeviceError::Unavailable("dxgi_host_luid_ambiguous"))
        );
        assert_eq!(
            resolve_host_luid_from_dxgi_lines(dxgi_raw, hw, 1024),
            Err(DeviceError::Unavailable("dxgi_host_luid_not_found"))
        );
        let zero_luid_raw = b"0x1002|0x1638|0x88091043|0xc9|0x00000000|0x00000000|2130460672\n";
        assert_eq!(
            resolve_host_luid_from_dxgi_lines(zero_luid_raw, hw, 2_130_460_672),
            Err(DeviceError::Unavailable("dxgi_host_luid_zero"))
        );
        assert!(resolve_host_luid_from_dxgi_lines(b"bad|row", hw, 2_130_460_672).is_err());
        assert!(resolve_host_luid_from_dxgi_lines(&[0xff], hw, 2_130_460_672).is_err());
        assert!(
            resolve_host_luid_from_dxgi_lines(
                b"zz|0x1638|0x88091043|0xc9|0x0|0x1|2130460672",
                hw,
                2_130_460_672
            )
            .is_err()
        );
        assert!(
            resolve_host_luid_from_dxgi_lines(dxgi_raw, DxcoreHardwareId::default(), 2_130_460_672)
                .is_err()
        );
    }
}
