// SPDX-License-Identifier: MIT
// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/cascade/cascade_io/predecessor_swap.rs
//! Exact disjoint swap role partition (`M`, `L`, `F`) and strict v3 schema.
//!
//! Predecessor ZRAM swaps (`L`) and lower fallbacks (`F`) are observed and
//! pinned by exact kernel/filesystem identity, never owned, reset, or credited
//! into managed capacity.

#![allow(clippy::too_many_lines)]

pub(crate) mod observe;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::device_identity::{
    BoundDeviceIdentity, BoundOriginIdentity, BoundSocketIdentity, ManagedDeviceKind,
    canonical_boot_id, canonical_invocation_id,
};
use super::page_cluster::SettingReceipt;
use super::{
    CascadeError, LIFECYCLE_BINDING_MAX_BYTES, canonical_device_number, canonical_origin_uuid,
    canonical_sha256,
};

/// Reserved draft schema version (always refused).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const LIFECYCLE_BINDING_SCHEMA_RESERVED_DRAFT: u32 = 2;
/// Strict schema v3 created only on a clean quiesced lifecycle.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const LIFECYCLE_BINDING_SCHEMA_V3: u32 = 3;
/// Managed ZRAM swap priority; predecessors must sit strictly below this.
pub(crate) const MANAGED_ZRAM_PRIORITY: i32 = 200;
/// Maximum total role entries admitted in one baseline/binding record.
pub(crate) const MAX_ROLE_ENTRIES: usize = 64;

/// Pinned legacy ZRAM predecessor swap (`L`): active ZRAM, no backing, `fallback < prio < 200`.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PinnedPredecessorSwap {
    pub(crate) path: String,
    pub(crate) dev_t: String,
    pub(crate) sysfs_target: String,
    pub(crate) sysfs_dev_t: String,
    pub(crate) boot_id: String,
    pub(crate) disk_generation: u64,
    pub(crate) size_kib: u64,
    pub(crate) priority: i32,
}

/// Pinned pre-existing lower fallback (`F`): partition/block or file with exact inode/mount custody.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PinnedFallbackSwap {
    pub(crate) path: String,
    pub(crate) dev_t: Option<String>,
    pub(crate) fs_dev: Option<u64>,
    pub(crate) inode: Option<u64>,
    pub(crate) mount_id: Option<u64>,
    pub(crate) size_kib: u64,
    pub(crate) priority: i32,
}

/// Managed ZRAM/backing bounds captured at activation time for schema v3.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManagedBounds {
    pub(crate) zram_disksize_bytes: u64,
    pub(crate) zram_mem_limit_bytes: u64,
    pub(crate) backing_size_bytes: u64,
}

/// Strict schema v3 lifecycle binding: zero defaulted fields, explicit absence only.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LifecycleBindingV3 {
    pub(crate) schema_version: u32,
    pub(crate) generation: u64,
    pub(crate) boot_id: String,
    pub(crate) daemon_invocation_id: String,
    pub(crate) daemon_pid: u32,
    pub(crate) daemon_start_ticks: u64,
    pub(crate) daemon_instance_id: String,
    pub(crate) export_socket: BoundSocketIdentity,
    pub(crate) origin: BoundOriginIdentity,
    pub(crate) devices: Vec<BoundDeviceIdentity>,
    pub(crate) legacy_predecessor_swaps: Vec<PinnedPredecessorSwap>,
    pub(crate) preserved_fallbacks: Vec<PinnedFallbackSwap>,
    pub(crate) managed_bounds: ManagedBounds,
    pub(crate) page_cluster_receipt: Option<SettingReceipt>,
}

/// Live observed swap identity passed into [`partition`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ObservedSwapIdentity {
    pub(crate) path: String,
    pub(crate) is_zram: bool,
    pub(crate) is_deleted: bool,
    pub(crate) dev_t: Option<String>,
    pub(crate) sysfs_target: Option<String>,
    pub(crate) sysfs_dev_t: Option<String>,
    pub(crate) boot_id: String,
    pub(crate) disk_generation: Option<u64>,
    pub(crate) backing_dev: Option<String>,
    pub(crate) fs_dev: Option<u64>,
    pub(crate) inode: Option<u64>,
    pub(crate) mount_id: Option<u64>,
    pub(crate) size_kib: u64,
    pub(crate) used_kib: u64,
    pub(crate) priority: i32,
}

/// Pinned disjoint baseline of managed (`M`), legacy ZRAM (`L`), and fallback (`F`) sets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PinnedBaseline {
    pub(crate) boot_id: String,
    pub(crate) managed: Vec<BoundDeviceIdentity>,
    pub(crate) legacy_predecessor_swaps: Vec<PinnedPredecessorSwap>,
    pub(crate) preserved_fallbacks: Vec<PinnedFallbackSwap>,
}

/// Exact disjoint ordered partition (`M`, `L`, `F`) derived from live swap observation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Roles {
    pub(crate) managed: Vec<ObservedSwapIdentity>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) legacy_predecessors: Vec<ObservedSwapIdentity>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) preserved_fallbacks: Vec<ObservedSwapIdentity>,
}

/// Validates schema v3 invariants, bounded entry count, and canonical identities.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn validate_lifecycle_binding_v3(
    binding: &LifecycleBindingV3,
) -> Result<(), CascadeError> {
    if binding.schema_version == LIFECYCLE_BINDING_SCHEMA_RESERVED_DRAFT {
        return Err(CascadeError::Precondition(
            "lifecycle binding schema v2 is reserved and unsupported".into(),
        ));
    }
    if binding.schema_version != LIFECYCLE_BINDING_SCHEMA_V3
        || binding.generation == 0
        || !canonical_boot_id(&binding.boot_id)
        || !canonical_invocation_id(&binding.daemon_invocation_id)
        || binding.daemon_pid == 0
        || binding.daemon_start_ticks == 0
        || binding.daemon_instance_id
            != format!("{}-{}", binding.daemon_pid, binding.daemon_start_ticks)
        || binding.export_socket.path.is_empty()
        || binding.export_socket.inode == 0
        || !canonical_origin_uuid(&binding.origin.partuuid)
        || !canonical_origin_uuid(&binding.origin.ptuuid)
        || !canonical_origin_uuid(&binding.origin.expected_swap_uuid)
        || !canonical_device_number(&binding.origin.partition_dev_t)
        || !canonical_device_number(&binding.origin.parent_dev_t)
        || !canonical_sha256(&binding.origin.host_manifest_sha256)
        || !canonical_sha256(&binding.origin.configuration_sha256)
        || binding.managed_bounds.zram_disksize_bytes == 0
        || binding.managed_bounds.zram_mem_limit_bytes == 0
        || binding.managed_bounds.backing_size_bytes == 0
    {
        return Err(CascadeError::Precondition(
            "lifecycle binding v3 has invalid schema, generation, identity, or bounds".into(),
        ));
    }
    let total_entries = binding
        .devices
        .len()
        .saturating_add(binding.legacy_predecessor_swaps.len())
        .saturating_add(binding.preserved_fallbacks.len());
    if total_entries > MAX_ROLE_ENTRIES {
        return Err(CascadeError::Precondition(
            "lifecycle binding v3 exceeds 64 total entries".into(),
        ));
    }
    if let Some(receipt) = &binding.page_cluster_receipt
        && receipt.boot_id != binding.boot_id
    {
        return Err(CascadeError::Precondition(
            "page-cluster receipt boot_id mismatches lifecycle binding v3".into(),
        ));
    }
    validate_baseline_disjointness(&PinnedBaseline {
        boot_id: binding.boot_id.clone(),
        managed: binding.devices.clone(),
        legacy_predecessor_swaps: binding.legacy_predecessor_swaps.clone(),
        preserved_fallbacks: binding.preserved_fallbacks.clone(),
    })
}

/// Parses raw bytes as strict schema v3, refusing v1 live translation, v2 draft,
/// duplicate JSON keys, trailing bytes, or size > 64 KiB.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn parse_lifecycle_binding_v3_bytes(
    raw: &[u8],
) -> Result<LifecycleBindingV3, CascadeError> {
    if raw.is_empty() || raw.len() as u64 > LIFECYCLE_BINDING_MAX_BYTES {
        return Err(CascadeError::Precondition(
            "lifecycle binding v3 is empty or exceeds 64 KiB".into(),
        ));
    }
    reject_duplicate_json_keys(raw)?;
    let val: serde_json::Value = serde_json::from_slice(raw).map_err(|e| {
        CascadeError::Precondition(format!("malformed lifecycle binding JSON: {e}"))
    })?;
    match val
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
    {
        Some(1) => {
            return Err(CascadeError::Precondition(
                "active schema v1 lifecycle cannot be silently translated to v3".into(),
            ));
        }
        Some(2) => {
            return Err(CascadeError::Precondition(
                "schema v2 is a reserved unsupported draft identifier".into(),
            ));
        }
        Some(3) => {}
        _ => {
            return Err(CascadeError::Precondition(
                "lifecycle binding schema_version missing or unsupported".into(),
            ));
        }
    }
    let parsed: LifecycleBindingV3 = serde_json::from_slice(raw).map_err(|e| {
        CascadeError::Precondition(format!("lifecycle binding v3 schema invalid: {e}"))
    })?;
    validate_lifecycle_binding_v3(&parsed)?;
    Ok(parsed)
}

#[cfg_attr(not(test), allow(dead_code))]
fn reject_duplicate_json_keys(raw: &[u8]) -> Result<(), CascadeError> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| CascadeError::Precondition("lifecycle binding is not UTF-8".into()))?;
    // Scan top-level JSON object keys for duplicates before serde deserialization.
    let mut keys = BTreeSet::new();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escape = false;
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_str {
            if escape {
                escape = false;
                current.push(ch);
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
                if depth == 1 {
                    while chars.peek().is_some_and(|c| c.is_whitespace()) {
                        chars.next();
                    }
                    if chars.peek() == Some(&':') && !keys.insert(std::mem::take(&mut current)) {
                        return Err(CascadeError::Precondition(
                            "lifecycle binding contains duplicate JSON key".into(),
                        ));
                    }
                }
                current.clear();
            } else if depth == 1 {
                current.push(ch);
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

fn validate_baseline_disjointness(proof: &PinnedBaseline) -> Result<(), CascadeError> {
    let mut paths = BTreeSet::new();
    let mut devs = BTreeSet::new();
    let mut sysfs = BTreeSet::new();
    let mut inodes = BTreeSet::new();
    let mut max_fallback_prio: Option<i32> = None;

    for m in &proof.managed {
        if m.path.is_empty()
            || !canonical_device_number(&m.dev_t)
            || !paths.insert(m.path.clone())
            || !devs.insert(m.dev_t.clone())
            || !sysfs.insert(m.sysfs_path.clone())
        {
            return Err(CascadeError::Precondition(
                "managed baseline alias or invalid identity".into(),
            ));
        }
    }
    for f in &proof.preserved_fallbacks {
        if f.path.is_empty() || f.size_kib == 0 || !paths.insert(f.path.clone()) {
            return Err(CascadeError::Precondition(
                "fallback baseline alias or zero size".into(),
            ));
        }
        if let Some(dt) = &f.dev_t
            && (!canonical_device_number(dt) || !devs.insert(dt.clone()))
        {
            return Err(CascadeError::Precondition(
                "fallback dev_t invalid or aliased".into(),
            ));
        }
        if let (Some(fs_d), Some(ino)) = (f.fs_dev, f.inode)
            && (f.mount_id.is_none() || !inodes.insert((fs_d, ino)))
        {
            return Err(CascadeError::Precondition(
                "fallback file inode invalid or aliased".into(),
            ));
        }
        if f.dev_t.is_none() && (f.fs_dev.is_none() || f.inode.is_none()) {
            return Err(CascadeError::Precondition(
                "fallback lacks pinned block or file identity".into(),
            ));
        }
        max_fallback_prio = Some(max_fallback_prio.map_or(f.priority, |p| p.max(f.priority)));
    }
    for l in &proof.legacy_predecessor_swaps {
        if l.path.is_empty()
            || l.size_kib == 0
            || l.boot_id != proof.boot_id
            || !canonical_device_number(&l.dev_t)
            || !canonical_device_number(&l.sysfs_dev_t)
            || l.dev_t != l.sysfs_dev_t
            || l.priority >= MANAGED_ZRAM_PRIORITY
            || max_fallback_prio.is_some_and(|fp| l.priority <= fp)
            || !paths.insert(l.path.clone())
            || !devs.insert(l.dev_t.clone())
            || !sysfs.insert(l.sysfs_target.clone())
        {
            return Err(CascadeError::Precondition(
                "legacy predecessor violates priority ordering, boot identity, or disjointness"
                    .into(),
            ));
        }
    }
    Ok(())
}

/// Computes the exact disjoint partition `M`, `L`, `F` against `proof`.
pub(crate) fn partition(
    live: &[ObservedSwapIdentity],
    proof: &PinnedBaseline,
    require_legacy_nonempty: bool,
) -> Result<Roles, CascadeError> {
    if live.len() > MAX_ROLE_ENTRIES {
        return Err(CascadeError::Precondition(
            "live swap table exceeds 64 entries".into(),
        ));
    }
    validate_baseline_disjointness(proof)?;
    if require_legacy_nonempty && proof.legacy_predecessor_swaps.is_empty() {
        return Err(CascadeError::Precondition(
            "predecessor opt-in requires a non-empty verified legacy ZRAM set".into(),
        ));
    }
    let managed_map: BTreeMap<&str, &BoundDeviceIdentity> = proof
        .managed
        .iter()
        .filter(|d| d.kind == ManagedDeviceKind::Zram)
        .map(|d| (d.path.as_str(), d))
        .collect();
    let legacy_map: BTreeMap<&str, &PinnedPredecessorSwap> = proof
        .legacy_predecessor_swaps
        .iter()
        .map(|l| (l.path.as_str(), l))
        .collect();
    let fallback_map: BTreeMap<&str, &PinnedFallbackSwap> = proof
        .preserved_fallbacks
        .iter()
        .map(|f| (f.path.as_str(), f))
        .collect();

    let mut seen_paths = BTreeSet::new();
    let mut seen_devs = BTreeSet::new();
    let mut seen_inodes = BTreeSet::new();
    let mut managed = Vec::new();
    let mut legacy_predecessors = Vec::new();
    let mut preserved_fallbacks = Vec::new();

    for entry in live {
        if entry.is_deleted
            || entry.path.is_empty()
            || entry.boot_id != proof.boot_id
            || !seen_paths.insert(entry.path.as_str())
        {
            return Err(CascadeError::Precondition(
                "deleted, foreign-boot, or aliased live swap".into(),
            ));
        }
        if let Some(dt) = entry.dev_t.as_deref()
            && !seen_devs.insert(dt)
        {
            return Err(CascadeError::Precondition(
                "duplicate live swap dev_t alias".into(),
            ));
        }
        if let (Some(fd), Some(ino)) = (entry.fs_dev, entry.inode)
            && !seen_inodes.insert((fd, ino))
        {
            return Err(CascadeError::Precondition(
                "duplicate live swap file inode alias".into(),
            ));
        }
        if let Some(m) = managed_map.get(entry.path.as_str()) {
            if entry.dev_t.as_deref() != Some(m.dev_t.as_str())
                || entry.sysfs_target.as_deref() != Some(m.sysfs_path.as_str())
                || entry.sysfs_dev_t.as_deref() != Some(m.sysfs_dev_t.as_str())
            {
                return Err(CascadeError::Precondition(
                    "managed swap identity drift".into(),
                ));
            }
            managed.push(entry.clone());
        } else if let Some(l) = legacy_map.get(entry.path.as_str()) {
            if !entry.is_zram
                || entry.backing_dev.is_some()
                || entry.dev_t.as_deref() != Some(l.dev_t.as_str())
                || entry.sysfs_target.as_deref() != Some(l.sysfs_target.as_str())
                || entry.sysfs_dev_t.as_deref() != Some(l.sysfs_dev_t.as_str())
                || entry.disk_generation != Some(l.disk_generation)
                || entry.size_kib != l.size_kib
                || entry.priority != l.priority
            {
                return Err(CascadeError::Precondition(
                    "legacy predecessor swap identity, generation, backing, or priority drifted"
                        .into(),
                ));
            }
            legacy_predecessors.push(entry.clone());
        } else if let Some(f) = fallback_map.get(entry.path.as_str()) {
            if entry.dev_t != f.dev_t
                || entry.fs_dev != f.fs_dev
                || entry.inode != f.inode
                || entry.mount_id != f.mount_id
                || entry.size_kib != f.size_kib
                || entry.priority != f.priority
            {
                return Err(CascadeError::Precondition(
                    "preserved fallback swap identity drifted".into(),
                ));
            }
            preserved_fallbacks.push(entry.clone());
        } else {
            return Err(CascadeError::Precondition(format!(
                "unclassified or orphan live swap outside pinned baseline: {}",
                entry.path
            )));
        }
    }
    if legacy_predecessors.len() != proof.legacy_predecessor_swaps.len()
        || preserved_fallbacks.len() != proof.preserved_fallbacks.len()
    {
        return Err(CascadeError::Precondition(
            "preserved predecessor or fallback swap disappeared from live set".into(),
        ));
    }
    managed.sort_by(|a, b| a.path.cmp(&b.path));
    legacy_predecessors.sort_by(|a, b| a.path.cmp(&b.path));
    preserved_fallbacks.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Roles {
        managed,
        legacy_predecessors,
        preserved_fallbacks,
    })
}

/// Verifies exact post-teardown residual baseline `L ∪ F` with zero active managed swaps.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn verify_residual_baseline(
    live: &[ObservedSwapIdentity],
    proof: &PinnedBaseline,
) -> Result<Roles, CascadeError> {
    let roles = partition(live, proof, false)?;
    if !roles.managed.is_empty() {
        return Err(CascadeError::Precondition(
            "managed swap still present in residual post-teardown baseline".into(),
        ));
    }
    Ok(roles)
}
