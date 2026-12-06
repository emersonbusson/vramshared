// SPDX-License-Identifier: MIT
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/customer/package_tree/journal.rs
//! Durable package-tree creation journal: record schema, strict history
//! validation, bounded append-and-fsync persistence, and ownership-gated clear.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::super::CustomerError;
use super::super::package_stage::StageSlot;
use super::super::transition::{
    CustomerTransitionGuard, OperationOwner, PackageAction, PackagePending, TransitionPaths,
    read_journal_body, read_pending, recovery_refusal,
};
use super::super::transition_custody::MAX_JOURNAL_BODY_BYTES;

pub(super) const JOURNAL: &str = "package-tree.json";
pub(super) type Identity = (u64, u64);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    Intent,
    Ready,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub(super) pending: PackagePending,
    pub(super) parent: PathBuf,
    pub(super) parent_identity: Identity,
    pub(super) root_name: String,
    pub(super) relative: PathBuf,
    pub(super) directory_parent_identity: Identity,
    pub(super) mount_id: u64,
    pub(super) nonce: [u8; 32],
    pub(super) identity: Option<Identity>,
    pub(super) phase: Phase,
}

pub(in crate::customer) fn tree_journal_present(
    paths: &TransitionPaths,
) -> Result<bool, CustomerError> {
    read_journal_body(paths, OsStr::new(JOURNAL), "package tree journal")
        .map(|body| body.is_some())
        .map_err(|_| recovery_refusal("package tree journal unavailable; retain evidence"))
}

/// Remove the tree journal only under `OperationOwner::Package` for a matching transaction.
pub(in crate::customer) fn clear_tree_journal(
    guard: &CustomerTransitionGuard,
    pending: &PackagePending,
) -> Result<(), CustomerError> {
    if guard.owner() != OperationOwner::Package {
        return Err(recovery_refusal(
            "clearing tree journal requires package transition owner",
        ));
    }
    guard.revalidate()?;
    if read_pending(guard.paths())?.as_ref() != Some(pending) {
        return Err(recovery_refusal(
            "pending record does not match tree journal clear target",
        ));
    }
    if let Some(history) = read_history(guard.paths())?
        && history.iter().any(|entry| &entry.pending != pending)
    {
        return Err(recovery_refusal(
            "tree journal belongs to another transaction; retain evidence",
        ));
    }
    super::super::transition_custody::clear_journal_file(
        guard,
        OsStr::new(JOURNAL),
        "package tree journal",
    )
}

/// Canonical validated evidence for the read-only reconciliation observation.
pub(in crate::customer) fn reconciliation_evidence(
    paths: &TransitionPaths,
) -> Result<Vec<u8>, CustomerError> {
    let history =
        read_history(paths)?.ok_or_else(|| recovery_refusal("package tree history is absent"))?;
    serde_json::to_vec(&history)
        .map_err(|_| recovery_refusal("cannot encode package tree evidence"))
}

pub(super) fn valid_relative(path: &Path) -> bool {
    path.components()
        .all(|part| matches!(part, Component::Normal(_)))
}

fn validate(record: &Record) -> Result<(), CustomerError> {
    if !record.parent.is_absolute()
        || record
            .parent
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::Prefix(_)))
        || !super::super::package::is_role(&record.root_name)
        || record.root_name.contains('/')
        || !valid_relative(&record.relative)
        || record.parent_identity.1 == 0
        || record.directory_parent_identity.1 == 0
        || record.mount_id == 0
        || record.nonce.iter().all(|byte| *byte == 0)
        || !super::super::package::is_lowercase_sha256(&record.pending.old_hash)
        || !super::super::package::is_lowercase_sha256(&record.pending.new_hash)
        || record.pending.action == PackageAction::Remove
        || match record.phase {
            Phase::Intent => record.identity.is_some(),
            Phase::Ready => record.identity.is_none_or(|id| id.1 == 0),
        }
    {
        return Err(recovery_refusal("package tree journal identity is invalid"));
    }
    Ok(())
}

pub(super) fn read_history(paths: &TransitionPaths) -> Result<Option<Vec<Record>>, CustomerError> {
    let Some(body) = read_journal_body(paths, OsStr::new(JOURNAL), "package tree journal")? else {
        return Ok(None);
    };
    if !body.ends_with('\n') {
        return Err(recovery_refusal("package tree journal is incomplete"));
    }
    let mut entries: Vec<Record> = Vec::new();
    let mut names = BTreeSet::new();
    for line in body.lines() {
        let entry: Record = serde_json::from_str(line)
            .map_err(|_| recovery_refusal("package tree journal is malformed"))?;
        validate(&entry)?;
        if let Some(prior) = entries.last() {
            if prior.pending != entry.pending
                || prior.parent != entry.parent
                || prior.parent_identity != entry.parent_identity
                || prior.root_name != entry.root_name
                || prior.mount_id != entry.mount_id
            {
                return Err(recovery_refusal("package tree transaction changed"));
            }
            match (prior.phase, entry.phase) {
                (Phase::Intent, Phase::Ready) => {
                    let mut expected = prior.clone();
                    expected.phase = Phase::Ready;
                    expected.identity = entry.identity;
                    if expected != entry {
                        return Err(recovery_refusal("package tree confirmation changed"));
                    }
                }
                (Phase::Ready, Phase::Intent) => (),
                _ => return Err(recovery_refusal("package tree journal sequence changed")),
            }
        } else if entry.phase != Phase::Intent || !entry.relative.as_os_str().is_empty() {
            return Err(recovery_refusal("package tree root intent is absent"));
        }
        if entry.phase == Phase::Intent && !names.insert(entry.relative.clone()) {
            return Err(recovery_refusal("package tree journal repeats a directory"));
        }
        entries.push(entry);
    }
    if entries.is_empty() {
        return Err(recovery_refusal("package tree journal is empty"));
    }
    Ok(Some(entries))
}

pub(super) fn persist(
    guard: &CustomerTransitionGuard,
    journal: &mut StageSlot,
    record: &Record,
) -> Result<(), CustomerError> {
    let bytes =
        serde_json::to_vec(record).map_err(|_| recovery_refusal("cannot encode tree journal"))?;
    guard.revalidate()?;
    journal
        .revalidate()
        .ok_or_else(|| recovery_refusal("tree journal identity changed"))?;
    let file = journal.file_mut();
    let used = file
        .metadata()
        .map_err(|_| recovery_refusal("tree journal unavailable"))?
        .len();
    if used
        .checked_add(bytes.len() as u64)
        .and_then(|n| n.checked_add(1))
        .is_none_or(|n| n > MAX_JOURNAL_BODY_BYTES)
    {
        return Err(recovery_refusal("tree journal exceeds its limit"));
    }
    file.seek(SeekFrom::End(0))
        .and_then(|_| file.write_all(&bytes))
        .and_then(|_| file.write_all(b"\n"))
        .and_then(|_| file.sync_all())
        .map_err(|_| recovery_refusal("cannot persist tree journal; retain evidence"))?;
    journal
        .revalidate()
        .ok_or_else(|| recovery_refusal("tree journal identity changed"))?;
    journal
        .sync_directory()
        .ok_or_else(|| recovery_refusal("cannot sync tree journal directory"))?;
    guard.revalidate()?;
    if read_history(guard.paths())?
        .and_then(|history| history.last().cloned())
        .as_ref()
        != Some(record)
    {
        return Err(recovery_refusal("tree journal readback changed"));
    }
    Ok(())
}
