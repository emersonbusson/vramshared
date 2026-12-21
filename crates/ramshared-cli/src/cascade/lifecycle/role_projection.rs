// SPDX-License-Identifier: MIT
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/cascade/lifecycle/role_projection.rs
//! Role-aware swap aggregation for status, snapshot, compression, and top (`contract requirement`).
//!
//! Managed totals strictly exclude preserved foreign predecessors (`L`) and
//! lower fallbacks (`F`), even when foreign usage rises or falls.

#![cfg_attr(not(test), allow(dead_code))]

use std::collections::BTreeSet;

use crate::cascade::CascadeError;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SwapRoleTag {
    Managed,
    LegacyPredecessor,
    PreservedFallback,
    Ambiguous,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TaggedSwapEntry {
    pub(crate) path: String,
    pub(crate) role: SwapRoleTag,
    pub(crate) size_kib: u64,
    pub(crate) used_kib: u64,
    pub(crate) priority: i32,
}

/// Immutable role-separated totals shared across status, snapshot, and dashboard.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TierTotals {
    pub(crate) managed_size_kib: u64,
    pub(crate) managed_used_kib: u64,
    pub(crate) predecessor_size_kib: u64,
    pub(crate) predecessor_used_kib: u64,
    pub(crate) preserved_fallback_size_kib: u64,
    pub(crate) preserved_fallback_used_kib: u64,
    pub(crate) preserved_count: usize,
    pub(crate) managed_paths: Vec<String>,
}

/// Projects signed-off swap roles into managed vs preserved counters (`contract requirement`).
///
/// Refuses duplicate paths, empty paths, or any [`SwapRoleTag::Ambiguous`] member
/// so aggregate claims are disabled rather than silently misattributed.
pub(crate) fn project(entries: &[TaggedSwapEntry]) -> Result<TierTotals, CascadeError> {
    let mut seen = BTreeSet::new();
    let mut totals = TierTotals::default();
    for entry in entries {
        if entry.path.is_empty() || !seen.insert(entry.path.as_str()) {
            return Err(CascadeError::Precondition(
                "duplicate or empty swap path in role projection".into(),
            ));
        }
        match entry.role {
            SwapRoleTag::Managed => {
                totals.managed_size_kib = totals
                    .managed_size_kib
                    .checked_add(entry.size_kib)
                    .ok_or_else(|| CascadeError::Precondition("managed size overflow".into()))?;
                totals.managed_used_kib = totals
                    .managed_used_kib
                    .checked_add(entry.used_kib)
                    .ok_or_else(|| CascadeError::Precondition("managed used overflow".into()))?;
                totals.managed_paths.push(entry.path.clone());
            }
            SwapRoleTag::LegacyPredecessor => {
                totals.predecessor_size_kib = totals
                    .predecessor_size_kib
                    .checked_add(entry.size_kib)
                    .ok_or_else(|| {
                        CascadeError::Precondition("predecessor size overflow".into())
                    })?;
                totals.predecessor_used_kib = totals
                    .predecessor_used_kib
                    .checked_add(entry.used_kib)
                    .ok_or_else(|| {
                        CascadeError::Precondition("predecessor used overflow".into())
                    })?;
                totals.preserved_count += 1;
            }
            SwapRoleTag::PreservedFallback => {
                totals.preserved_fallback_size_kib = totals
                    .preserved_fallback_size_kib
                    .checked_add(entry.size_kib)
                    .ok_or_else(|| CascadeError::Precondition("fallback size overflow".into()))?;
                totals.preserved_fallback_used_kib = totals
                    .preserved_fallback_used_kib
                    .checked_add(entry.used_kib)
                    .ok_or_else(|| CascadeError::Precondition("fallback used overflow".into()))?;
                totals.preserved_count += 1;
            }
            SwapRoleTag::Ambiguous => {
                return Err(CascadeError::Precondition(format!(
                    "ambiguous swap role membership disables aggregate claims: {}",
                    entry.path
                )));
            }
        }
    }
    totals.managed_paths.sort();
    Ok(totals)
}
