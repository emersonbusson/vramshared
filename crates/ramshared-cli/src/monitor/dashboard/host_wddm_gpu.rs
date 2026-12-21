// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/dashboard/host_wddm_gpu.rs
//! Pure parsers and types for read-only Windows WDDM GPU VRAM and engine-busy
//! observations surfaced in interactive `ramshared top` sessions on WSL2 when
//! no daemon worker publishes live GPU telemetry.

mod poller;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub(in crate::monitor) use poller::HostWddmGpuPoller;

/// Maximum bytes read from a bounded Windows WDDM counter snapshot (`256 KiB`).
pub(super) const MAX_HOST_WDDM_BYTES: usize = 256 * 1024;
/// Maximum freshness age before an unobserved host WDDM sample expires (`15 s`).
pub(super) const HOST_WDDM_MAX_AGE: Duration = Duration::from_secs(15);

/// Verified PCI hardware identity fields returned by Windows `DXGI_ADAPTER_DESC1`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::monitor) struct HostGpuHardwareIds {
    pub(in crate::monitor) vendor_id: u32,
    pub(in crate::monitor) device_id: u32,
    pub(in crate::monitor) subsys_id: u32,
    pub(in crate::monitor) revision: u32,
}

impl HostGpuHardwareIds {
    pub(in crate::monitor) const fn subsys_vendor_id(self) -> u16 {
        (self.subsys_id & 0xFFFF) as u16
    }

    pub(in crate::monitor) const fn subsys_device_id(self) -> u16 {
        ((self.subsys_id >> 16) & 0xFFFF) as u16
    }

    pub(in crate::monitor) fn pci_vendor_name(vendor_id: u32) -> Option<&'static str> {
        match vendor_id {
            0x1002 => Some("AMD"),
            0x10DE => Some("NVIDIA"),
            0x8086 => Some("Intel"),
            0x1043 => Some("ASUS"),
            0x1462 => Some("MSI"),
            0x1458 => Some("Gigabyte"),
            0x1849 => Some("ASRock"),
            0x1028 => Some("Dell"),
            0x103C => Some("HP"),
            0x17AA => Some("Lenovo"),
            0x1DA2 => Some("Sapphire"),
            0x148C => Some("PowerColor"),
            0x1682 => Some("XFX"),
            0x3842 => Some("EVGA"),
            0x19DA => Some("ZOTAC"),
            0x1025 => Some("Acer"),
            0x1569 => Some("Palit"),
            0x196E => Some("PNY"),
            _ => None,
        }
    }

    /// Formats a factual PCI GPU & board identity line, e.g.
    /// `"AMD [1002:1638] · ASUS [1043:8809] · rev C9"`.
    pub(in crate::monitor) fn format_board_summary(self) -> String {
        let gpu_prefix = Self::pci_vendor_name(self.vendor_id)
            .map(|name| format!("{name} "))
            .unwrap_or_default();
        let mut out = format!(
            "{gpu_prefix}[{:04x}:{:04x}]",
            self.vendor_id & 0xFFFF,
            self.device_id & 0xFFFF
        );
        if self.subsys_id != 0 {
            let sv = self.subsys_vendor_id();
            let sd = self.subsys_device_id();
            let board_prefix = Self::pci_vendor_name(u32::from(sv))
                .map(|name| format!("{name} "))
                .unwrap_or_default();
            out.push_str(&format!(" · {board_prefix}[{sv:04x}:{sd:04x}]"));
        }
        if self.revision != 0 {
            out.push_str(&format!(" · rev {:02X}", self.revision & 0xFF));
        }
        out
    }
}

/// Resolved Windows DXGI adapter identity (WDDM LUID token + optional PCI IDs).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct HostDxgiIdentity {
    pub(super) luid_token: String,
    pub(super) hardware_ids: Option<HostGpuHardwareIds>,
}

/// Point-in-time read-only Windows host WDDM VRAM and busiest-engine snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::monitor) struct HostWddmGpuSample {
    pub(in crate::monitor) dedicated_used_bytes: u64,
    pub(in crate::monitor) shared_used_bytes: u64,
    pub(in crate::monitor) busy_pct: u8,
    pub(in crate::monitor) engine_kind: String,
    pub(in crate::monitor) hardware_ids: Option<HostGpuHardwareIds>,
    pub(in crate::monitor) observed_at: Instant,
}

impl HostWddmGpuSample {
    pub(in crate::monitor) fn is_fresh_at(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.observed_at) <= HOST_WDDM_MAX_AGE
    }
}

/// Resolves one unique canonical Windows WDDM LUID token (and optional PCI IDs)
/// from invariant `NAME|LUID_HI|LUID_LO|DED_BYTES[|VEN|DEV|SUBSYS|REV]` lines
/// matching `expected_dedicated_bytes` (and `expected_name` when multiple
/// adapters share the same dedicated capacity). Refuses `0`, `>= 2` ambiguous,
/// zero-LUID, or malformed rows.
pub(super) fn parse_host_dxgi_identity(
    raw: &[u8],
    expected_dedicated_bytes: u64,
    expected_name: &str,
) -> Option<HostDxgiIdentity> {
    if expected_dedicated_bytes == 0 || raw.is_empty() || raw.len() > MAX_HOST_WDDM_BYTES {
        return None;
    }
    let text = std::str::from_utf8(raw).ok()?;
    let target_name = expected_name.trim().to_ascii_lowercase();
    let mut by_ded: Vec<(String, HostDxgiIdentity)> = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('|').map(str::trim).collect();
        if cols.len() != 4 && cols.len() != 8 {
            return None;
        }
        let name = cols[0];
        let hi = parse_hex_u32(cols[1])?;
        let lo = parse_hex_u32(cols[2])?;
        let ded = cols[3].parse::<u64>().ok()?;
        let hardware_ids = if cols.len() == 8 {
            let vendor_id = parse_hex_u32(cols[4])?;
            let device_id = parse_hex_u32(cols[5])?;
            let subsys_id = parse_hex_u32(cols[6])?;
            let revision = parse_hex_u32(cols[7])?;
            (vendor_id != 0 && device_id != 0).then_some(HostGpuHardwareIds {
                vendor_id,
                device_id,
                subsys_id,
                revision,
            })
        } else {
            None
        };
        if ded != expected_dedicated_bytes {
            continue;
        }
        if hi == 0 && lo == 0 {
            return None;
        }
        let identity = HostDxgiIdentity {
            luid_token: format!("luid_0x{hi:08x}_0x{lo:08x}_phys_0"),
            hardware_ids,
        };
        by_ded.push((name.to_ascii_lowercase(), identity));
    }

    if by_ded.len() == 1 {
        return Some(by_ded.remove(0).1);
    }
    if by_ded.is_empty() || target_name.is_empty() {
        return None;
    }
    let mut name_matches: Vec<HostDxgiIdentity> = by_ded
        .into_iter()
        .filter_map(|(name, id)| (name == target_name).then_some(id))
        .collect();
    if name_matches.len() == 1 {
        Some(name_matches.remove(0))
    } else {
        None
    }
}

#[cfg(test)]
pub(super) fn parse_host_luid_for_adapter(
    raw: &[u8],
    expected_dedicated_bytes: u64,
    expected_name: &str,
) -> Option<String> {
    parse_host_dxgi_identity(raw, expected_dedicated_bytes, expected_name).map(|id| id.luid_token)
}

fn parse_hex_u32(raw: &str) -> Option<u32> {
    let hex = raw
        .strip_prefix("0x")
        .or_else(|| raw.strip_prefix("0X"))
        .unwrap_or(raw);
    u32::from_str_radix(hex, 16).ok()
}

/// Pure, locale-invariant parser for combined Windows WDDM counter lines
/// (`PATH|FLOAT_INVARIANT`) scoped to one exact `luid_token`.
///
/// Aggregates per-PID `\GPU Engine(..._engtype_<kind>)\Utilization Percentage`
/// into per-engine totals (clamped `0..=100%`) and selects the busiest engine.
pub(super) fn parse_host_wddm_gpu_lines(
    raw: &[u8],
    luid_token: &str,
    observed_at: Instant,
) -> Option<HostWddmGpuSample> {
    if luid_token.is_empty() || raw.is_empty() || raw.len() > MAX_HOST_WDDM_BYTES {
        return None;
    }
    let text = std::str::from_utf8(raw).ok()?;
    let token_lc = luid_token.to_ascii_lowercase();
    let mut dedicated: Option<u64> = None;
    let mut shared: u64 = 0;
    let mut engines: BTreeMap<String, f64> = BTreeMap::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let (path, val_str) = line.rsplit_once('|')?;
        let val = val_str.trim().parse::<f64>().ok()?;
        if !val.is_finite() || val < 0.0 {
            return None;
        }
        let path_lc = path.trim().to_ascii_lowercase();
        if !path_lc.contains(&token_lc) {
            continue;
        }
        if path_lc.ends_with("\\dedicated usage") {
            dedicated = Some(val.round() as u64);
        } else if path_lc.ends_with("\\shared usage") {
            shared = val.round() as u64;
        } else if path_lc.ends_with("\\utilization percentage") {
            let kind = extract_engine_kind(&path_lc).unwrap_or_else(|| "3D".to_string());
            let entry = engines.entry(kind).or_insert(0.0);
            *entry += val;
        }
    }

    let dedicated_used_bytes = dedicated?;
    let (engine_kind, busy_pct) = engines
        .into_iter()
        .max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|(kind, pct)| (kind, pct.round().clamp(0.0, 100.0) as u8))
        .unwrap_or_else(|| ("3D".to_string(), 0));

    Some(HostWddmGpuSample {
        dedicated_used_bytes,
        shared_used_bytes: shared,
        busy_pct,
        engine_kind,
        hardware_ids: None,
        observed_at,
    })
}

fn extract_engine_kind(path_lc: &str) -> Option<String> {
    let idx = path_lc.find("engtype_")?;
    let rest = &path_lc[idx + "engtype_".len()..];
    let end = rest.find(')').unwrap_or(rest.len());
    let raw = rest[..end].trim();
    if raw.is_empty() {
        return None;
    }
    Some(match raw {
        "3d" => "3D".to_string(),
        "copy" => "Copy".to_string(),
        "compute" => "Compute".to_string(),
        "videodecode" => "VideoDecode".to_string(),
        "videoencode" => "VideoEncode".to_string(),
        "videoprocessing" => "VideoProc".to_string(),
        other => other.to_string(),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn parses_host_luid_and_wddm_vram_plus_engine_busy_and_refuses_bad_input() {
        let dxgi = b"AMD Radeon(TM) Graphics|0x00000000|0x000110a0|2130460672|0x1002|0x1638|0x88091043|0xc9\r\nMicrosoft Basic Render Driver|0x00000000|0x000122df|0|0x1414|0x008c|0x00000000|0x00\r\n";
        let resolved =
            parse_host_dxgi_identity(dxgi, 2_130_460_672, "AMD Radeon(TM) Graphics").expect("dxgi");
        assert_eq!(resolved.luid_token, "luid_0x00000000_0x000110a0_phys_0");
        let hw = resolved.hardware_ids.expect("PCI IDs");
        assert_eq!(
            hw.format_board_summary(),
            "AMD [1002:1638] · ASUS [1043:8809] · rev C9"
        );
        assert_eq!(
            HostGpuHardwareIds {
                vendor_id: 0x10DE,
                device_id: 0x1F08,
                subsys_id: 0,
                revision: 0xA1,
            }
            .format_board_summary(),
            "NVIDIA [10de:1f08] · rev A1"
        );
        assert_eq!(
            parse_host_luid_for_adapter(dxgi, 2_130_460_672, "AMD Radeon(TM) Graphics"),
            Some("luid_0x00000000_0x000110a0_phys_0".to_string())
        );
        // Tie-break by exact adapter name when two adapters report identical dedicated bytes.
        let dup_same_ded = b"AMD Radeon(TM) Graphics|0x00000000|0x000110a0|2130460672\nOther GPU|0x00000000|0x000220b0|2130460672\n";
        assert_eq!(
            parse_host_luid_for_adapter(dup_same_ded, 2_130_460_672, "AMD Radeon(TM) Graphics"),
            Some("luid_0x00000000_0x000110a0_phys_0".to_string())
        );
        // Ambiguous duplicate same name, empty target, extra fields, zero LUID, wrong bytes, or malformed refused.
        let dup_same_name = b"AMD Radeon(TM) Graphics|0x00000000|0x000110a0|2130460672\nAMD Radeon(TM) Graphics|0x00000000|0x000220b0|2130460672\n";
        assert!(
            parse_host_luid_for_adapter(dup_same_name, 2_130_460_672, "AMD Radeon(TM) Graphics")
                .is_none()
        );
        assert!(parse_host_luid_for_adapter(dup_same_ded, 2_130_460_672, "   ").is_none());
        assert!(
            parse_host_luid_for_adapter(b"GPU|0x0|0x1|2130460672|extra", 2_130_460_672, "GPU")
                .is_none()
        );
        assert!(
            parse_host_luid_for_adapter(b"GPU|0x0|0x0|2130460672", 2_130_460_672, "GPU").is_none()
        );
        assert!(parse_host_luid_for_adapter(dxgi, 0, "AMD Radeon(TM) Graphics").is_none());
        assert!(parse_host_luid_for_adapter(b"malformed", 2_130_460_672, "GPU").is_none());

        let now = Instant::now();
        let raw = b"\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\dedicated usage|758284288\r\n\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\shared usage|292294656\r\n\\\\host\\gpu engine(pid_1376_luid_0x00000000_0x000110a0_phys_0_eng_0_engtype_3d)\\utilization percentage|1.4\r\n\\\\host\\gpu engine(pid_22360_luid_0x00000000_0x000110a0_phys_0_eng_0_engtype_3d)\\utilization percentage|2.2\r\n\\\\host\\gpu engine(pid_999_luid_0x00000000_0x000110a0_phys_0_eng_1_engtype_compute)\\utilization percentage|18.6\r\n\\\\host\\gpu engine(pid_1000_luid_0x00000000_0x000110a0_phys_0_eng_2_engtype_copy)\\utilization percentage|1.0\r\n\\\\host\\gpu engine(pid_1001_luid_0x00000000_0x000110a0_phys_0_eng_3_engtype_videodecode)\\utilization percentage|0.5\r\n\\\\host\\gpu engine(pid_1002_luid_0x00000000_0x000110a0_phys_0_eng_4_engtype_videoencode)\\utilization percentage|0.2\r\n\\\\host\\gpu engine(pid_1003_luid_0x00000000_0x000110a0_phys_0_eng_5_engtype_videoprocessing)\\utilization percentage|0.1\r\n\\\\host\\gpu engine(pid_1004_luid_0x00000000_0x000110a0_phys_0_eng_6_engtype_custom)\\utilization percentage|0.1\r\n";
        let sample = parse_host_wddm_gpu_lines(raw, "luid_0x00000000_0x000110a0_phys_0", now)
            .expect("valid WDDM sample");
        assert_eq!(sample.dedicated_used_bytes, 758_284_288);
        assert_eq!(sample.shared_used_bytes, 292_294_656);
        assert_eq!(sample.engine_kind, "Compute");
        assert_eq!(sample.busy_pct, 19);
        assert!(sample.is_fresh_at(now + Duration::from_secs(5)));
        assert!(!sample.is_fresh_at(now + HOST_WDDM_MAX_AGE + Duration::from_secs(1)));

        // Dedicated-only row defaults engine_kind to "3D" and busy_pct to 0.
        let ded_only =
            b"\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\dedicated usage|1048576\n";
        let idle = parse_host_wddm_gpu_lines(ded_only, "luid_0x00000000_0x000110a0_phys_0", now)
            .expect("dedicated-only sample");
        assert_eq!(idle.engine_kind, "3D");
        assert_eq!(idle.busy_pct, 0);

        // Adverse parser controls: negative, NaN, wrong LUID, empty, missing dedicated.
        assert!(parse_host_wddm_gpu_lines(raw, "luid_0x00000000_0x00099999_phys_0", now).is_none());
        assert!(parse_host_wddm_gpu_lines(b"", "luid_0x00000000_0x000110a0_phys_0", now).is_none());
        assert!(
            parse_host_wddm_gpu_lines(
                b"\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\dedicated usage|-5\n",
                "luid_0x00000000_0x000110a0_phys_0",
                now
            )
            .is_none()
        );
        assert!(
            parse_host_wddm_gpu_lines(
                b"\\\\host\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\dedicated usage|NaN\n",
                "luid_0x00000000_0x000110a0_phys_0",
                now
            )
            .is_none()
        );
    }
}
