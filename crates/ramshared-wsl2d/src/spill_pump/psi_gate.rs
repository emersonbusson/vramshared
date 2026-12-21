// SPDX-License-Identifier: GPL-2.0-only
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-wsl2d/src/spill_pump/psi_gate.rs
//! Memory-PSI deferral gate and bounded urgent batch calculator (`contract requirement`).
//!
//! Optional `recompress` and `drain_idle` work run ONLY on fresh finite
//! `full avg10` in `[0.0, 1.0)` percent. Urgent pressure relief stays
//! independent and bounded so recovery is never starved.

use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Strict upper bound (`< 1.0%`) on memory PSI `full avg10` for optional work.
pub const PSI_OPTIONAL_CEILING_PCT: f64 = 1.0;
/// Maximum urgent writeback pages per tick (`contract requirement`).
pub const URGENT_BATCH_CAP_PAGES: u64 = 256;
/// Control-plane cadence invariants (`1,000 ms < 1,500 ms < 5,000 ms`).
pub const HEARTBEAT_MIN_MS: u64 = 1_000;
pub const URGENT_REFRESH_MS: u64 = 1_500;
pub const BUDGET_EXPIRY_MS: u64 = 5_000;

const PSI_MAX_READ_BYTES: usize = 4096;
const MEMORY_PSI_PATH: &str = "/proc/pressure/memory";

const _: () = {
    assert!(HEARTBEAT_MIN_MS < URGENT_REFRESH_MS);
    assert!(URGENT_REFRESH_MS < BUDGET_EXPIRY_MS);
};

/// Single-tick memory PSI sample with explicit freshness bit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PsiObservation {
    pub full_avg10_pct: Option<f64>,
    pub fresh: bool,
}

impl PsiObservation {
    pub const fn fresh(avg10_pct: f64) -> Self {
        Self {
            full_avg10_pct: Some(avg10_pct),
            fresh: true,
        }
    }

    pub const fn unavailable() -> Self {
        Self {
            full_avg10_pct: None,
            fresh: false,
        }
    }

    #[cfg(test)]
    pub const fn stale(avg10_pct: f64) -> Self {
        Self {
            full_avg10_pct: Some(avg10_pct),
            fresh: false,
        }
    }
}

/// Dispatch allowance returned once per tick for both two-phase and direct paths.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PumpAllowance {
    pub allow_recompress: bool,
    pub allow_idle_drain: bool,
    pub urgent_pages: u64,
}

/// Pure `contract requirement` decision function for optional deferral and bounded urgent pages.
pub fn decide(
    psi_full_avg10: Option<f64>,
    grant_pages: u64,
    measured_pages_per_sec: Option<u64>,
) -> PumpAllowance {
    let optional_ok = psi_full_avg10
        .is_some_and(|pct| pct.is_finite() && (0.0..PSI_OPTIONAL_CEILING_PCT).contains(&pct));
    let urgent_pages = if grant_pages == 0 {
        0
    } else if let Some(rate) = measured_pages_per_sec {
        // Exact integer floor(rate * 0.05), clamped to at least 1 page.
        let five_pct = ((u128::from(rate) * 5) / 100).max(1);
        let rate_cap = u64::try_from(five_pct).unwrap_or(u64::MAX);
        URGENT_BATCH_CAP_PAGES.min(grant_pages).min(rate_cap)
    } else {
        // Unknown measured rate: single supervised recovery page.
        1
    };
    PumpAllowance {
        allow_recompress: optional_ok,
        allow_idle_drain: optional_ok,
        urgent_pages,
    }
}

/// Evaluates [`decide`] while failing closed on stale PSI observations.
pub fn decide_timed(
    obs: PsiObservation,
    grant_pages: u64,
    measured_pages_per_sec: Option<u64>,
) -> PumpAllowance {
    let psi = obs.fresh.then_some(obs.full_avg10_pct).flatten();
    decide(psi, grant_pages, measured_pages_per_sec)
}

/// Parses Linux `/proc/pressure/memory` strictly for `full avg10=<f64>`.
pub fn parse_memory_psi_full_avg10(text: &str) -> Option<f64> {
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("full ") else {
            continue;
        };
        for field in rest.split_whitespace() {
            if let Some(raw) = field.strip_prefix("avg10=") {
                let value = raw.parse::<f64>().ok()?;
                return (value.is_finite() && (0.0..=100.0).contains(&value)).then_some(value);
            }
        }
    }
    None
}

/// Samples `/proc/pressure/memory` once with a strict 4 KiB read bound.
pub fn sample_memory_psi() -> PsiObservation {
    sample_memory_psi_from(Path::new(MEMORY_PSI_PATH))
}

pub fn sample_memory_psi_from(path: &Path) -> PsiObservation {
    let Ok(file) = File::open(path) else {
        return PsiObservation::unavailable();
    };
    let mut buf = String::new();
    let Ok(_) = file
        .take(PSI_MAX_READ_BYTES as u64)
        .read_to_string(&mut buf)
    else {
        return PsiObservation::unavailable();
    };
    match parse_memory_psi_full_avg10(&buf) {
        Some(pct) => PsiObservation::fresh(pct),
        None => PsiObservation::unavailable(),
    }
}
