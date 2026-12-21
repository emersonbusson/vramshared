// SPDX-License-Identifier: MIT
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/cascade/cascade_io/page_cluster.rs
//! Consented, boot-bound, race-safe `vm.page-cluster = 0` tuning & restoration (`contract requirement`).

#![cfg_attr(not(test), allow(dead_code))]

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::path::Path;

use rustix::fs::{Mode, OFlags, openat};
use serde::{Deserialize, Serialize};

use super::CascadeError;

pub(crate) const PAGE_CLUSTER_RECEIPT_SCHEMA: u32 = 1;
const PAGE_CLUSTER_FILE: &str = "page-cluster";
const RECEIPT_MAX_BYTES: usize = 4096;

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SettingReceipt {
    pub(crate) schema_version: u32,
    pub(crate) boot_id: String,
    pub(crate) generation: u64,
    pub(crate) prior_value: u32,
    pub(crate) requested_value: u32,
    pub(crate) owned_change: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Consent {
    pub(crate) attended_zram_activation: bool,
    pub(crate) allow_page_cluster_zero: bool,
    pub(crate) boot_id: String,
    pub(crate) generation: u64,
}

fn open_sysctl_dir(sysctl_dir: &Path) -> Result<rustix::fd::OwnedFd, CascadeError> {
    openat(
        rustix::fs::CWD,
        sysctl_dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| CascadeError::Precondition(format!("open sysctl dir failed: {e}")))
}

pub(crate) fn read_page_cluster(sysctl_dir: &Path) -> Result<u32, CascadeError> {
    let dir_fd = open_sysctl_dir(sysctl_dir)?;
    let fd = openat(
        dir_fd.as_fd(),
        PAGE_CLUSTER_FILE,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| CascadeError::Precondition(format!("open page-cluster read failed: {e}")))?;
    let mut text = String::new();
    File::from(fd)
        .take(64)
        .read_to_string(&mut text)
        .map_err(|e| CascadeError::Io(format!("read page-cluster: {e}")))?;
    text.trim()
        .parse::<u32>()
        .map_err(|_| CascadeError::Precondition("page-cluster value malformed".into()))
}

pub(crate) fn verify_page_cluster_reread(expected: u32, observed: u32) -> Result<(), CascadeError> {
    if observed != expected {
        return Err(CascadeError::Precondition(format!(
            "page-cluster reread mismatch: expected {expected}, observed {observed}"
        )));
    }
    Ok(())
}

pub(crate) fn write_and_verify_page_cluster(
    sysctl_dir: &Path,
    value: u32,
) -> Result<(), CascadeError> {
    let dir_fd = open_sysctl_dir(sysctl_dir)?;
    let fd = openat(
        dir_fd.as_fd(),
        PAGE_CLUSTER_FILE,
        OFlags::WRONLY | OFlags::TRUNC | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| CascadeError::Precondition(format!("open page-cluster write failed: {e}")))?;
    let mut file = File::from(fd);
    file.write_all(format!("{value}\n").as_bytes())
        .map_err(|e| CascadeError::Io(format!("write page-cluster: {e}")))?;
    let observed = read_page_cluster(sysctl_dir)?;
    verify_page_cluster_reread(value, observed)
}

pub(crate) fn write_durable_receipt(
    path: &Path,
    receipt: &SettingReceipt,
) -> Result<(), CascadeError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| CascadeError::Precondition("receipt path has no parent".into()))?;
    let tmp = parent.join(".page-cluster-receipt.tmp");
    let json = serde_json::to_vec(receipt)
        .map_err(|e| CascadeError::Io(format!("encode page-cluster receipt: {e}")))?;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)
        .map_err(|e| CascadeError::Io(format!("create temp receipt: {e}")))?;
    file.write_all(&json)
        .and_then(|()| file.sync_all())
        .map_err(|e| CascadeError::Io(format!("sync temp receipt: {e}")))?;
    fs::rename(&tmp, path).map_err(|e| CascadeError::Io(format!("rename receipt: {e}")))?;
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

pub(crate) fn read_receipt(path: &Path) -> Result<SettingReceipt, CascadeError> {
    let bytes = fs::read(path)
        .map_err(|e| CascadeError::Precondition(format!("read page-cluster receipt: {e}")))?;
    if bytes.is_empty() || bytes.len() > RECEIPT_MAX_BYTES {
        return Err(CascadeError::Precondition(
            "page-cluster receipt empty or oversize".into(),
        ));
    }
    let rec: SettingReceipt = serde_json::from_slice(&bytes)
        .map_err(|e| CascadeError::Precondition(format!("malformed page-cluster receipt: {e}")))?;
    if rec.schema_version != PAGE_CLUSTER_RECEIPT_SCHEMA || rec.boot_id.is_empty() {
        return Err(CascadeError::Precondition(
            "page-cluster receipt has invalid schema or boot_id".into(),
        ));
    }
    Ok(rec)
}

/// Applies consented `vm.page-cluster = 0` after persisting a durable boot-bound receipt (`contract requirement`).
pub(crate) fn apply_at(
    sysctl_dir: &Path,
    receipt_path: &Path,
    consent: &Consent,
    current_boot_id: &str,
) -> Result<SettingReceipt, CascadeError> {
    let current = read_page_cluster(sysctl_dir)?;
    if current == 0 {
        return Ok(SettingReceipt {
            schema_version: PAGE_CLUSTER_RECEIPT_SCHEMA,
            boot_id: current_boot_id.to_owned(),
            generation: consent.generation,
            prior_value: 0,
            requested_value: 0,
            owned_change: false,
        });
    }
    if !consent.attended_zram_activation
        || !consent.allow_page_cluster_zero
        || consent.boot_id != current_boot_id
        || consent.generation == 0
    {
        return Err(CascadeError::Precondition(
            "changing non-zero vm.page-cluster requires attended ZRAM activation with --allow-page-cluster-zero".into(),
        ));
    }
    let receipt = SettingReceipt {
        schema_version: PAGE_CLUSTER_RECEIPT_SCHEMA,
        boot_id: current_boot_id.to_owned(),
        generation: consent.generation,
        prior_value: current,
        requested_value: 0,
        owned_change: true,
    };
    write_durable_receipt(receipt_path, &receipt)?;
    write_and_verify_page_cluster(sysctl_dir, 0)?;
    Ok(receipt)
}

/// Restores only an owned same-boot unchanged `vm.page-cluster` setting (`contract requirement`).
pub(crate) fn restore_at(
    sysctl_dir: &Path,
    receipt_path: &Path,
    current_boot_id: &str,
) -> Result<bool, CascadeError> {
    if !receipt_path.exists() {
        return Ok(false);
    }
    let receipt = read_receipt(receipt_path)?;
    if !receipt.owned_change {
        let _ = fs::remove_file(receipt_path);
        return Ok(false);
    }
    if receipt.boot_id != current_boot_id {
        return Err(CascadeError::Precondition(
            "refusing cross-boot vm.page-cluster restore".into(),
        ));
    }
    let live = read_page_cluster(sysctl_dir)?;
    if live != receipt.requested_value {
        return Err(CascadeError::Precondition(format!(
            "external writer modified vm.page-cluster ({live} != {}); refusing blind overwrite",
            receipt.requested_value
        )));
    }
    write_and_verify_page_cluster(sysctl_dir, receipt.prior_value)?;
    let _ = fs::remove_file(receipt_path);
    Ok(true)
}
