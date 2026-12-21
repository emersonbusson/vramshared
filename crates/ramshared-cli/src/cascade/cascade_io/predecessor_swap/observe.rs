// SPDX-License-Identifier: MIT
// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/cascade/cascade_io/predecessor_swap/observe.rs
//! Live procfs/sysfs/mountinfo observer and pre-publication revalidator for
//! verified foreign ZRAM predecessor baselines.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use super::{
    MANAGED_ZRAM_PRIORITY, MAX_ROLE_ENTRIES, ObservedSwapIdentity, PinnedBaseline,
    PinnedFallbackSwap, PinnedPredecessorSwap, Roles, partition,
};
use crate::cascade::cascade_io::device_identity::{
    RuntimePaths, canonical_boot_id, linux_device_number, parse_sysfs_device_number,
};
use crate::cascade::{
    is_nbd_device_path, is_ramshared_logical_path, is_ublk_device_path, is_zram_device_path,
    parse_proc_swaps,
};

const MAX_PROC_SWAPS_BYTES: u64 = 64 * 1024;
const MAX_MOUNTINFO_BYTES: u64 = 512 * 1024;
const MAX_SYSFS_TEXT_BYTES: u64 = 4096;

/// Typed fail-closed refusal classes for live foreign predecessor observation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PredecessorObservationError {
    /// Managed runtime artifacts exist under `/run/ramshared` (exit 4 / ActiveSession).
    RuntimeEvidencePresent(String),
    /// Managed, backed, priority>=200, or ghost swap exists (exit 4 / ActiveSession).
    ManagedOrGhostSwapPresent(String),
    /// Live swap set drifted from the pinned baseline (exit 4 / IdentityChanged).
    BaselineDrift(String),
    /// Required procfs/sysfs/device/mount identity could not be verified (exit 6 / Unknown).
    UnverifiableIdentity(String),
}

impl fmt::Display for PredecessorObservationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RuntimeEvidencePresent(detail) => {
                write!(f, "managed runtime evidence present: {detail}")
            }
            Self::ManagedOrGhostSwapPresent(detail) => {
                write!(f, "managed or ghost swap present: {detail}")
            }
            Self::BaselineDrift(detail) => write!(f, "foreign swap baseline drifted: {detail}"),
            Self::UnverifiableIdentity(detail) => {
                write!(f, "foreign swap identity unverifiable: {detail}")
            }
        }
    }
}

/// Injectable filesystem roots so live procfs/sysfs inspection can be tested deterministically.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ForeignSwapEnvironment {
    pub(crate) proc_swaps: PathBuf,
    pub(crate) dev_root: PathBuf,
    pub(crate) sys_class_block: PathBuf,
    pub(crate) boot_id_path: PathBuf,
    pub(crate) mountinfo_path: PathBuf,
}

impl ForeignSwapEnvironment {
    pub(crate) fn system() -> Self {
        Self {
            proc_swaps: PathBuf::from("/proc/swaps"),
            dev_root: PathBuf::from("/dev"),
            sys_class_block: PathBuf::from("/sys/class/block"),
            boot_id_path: PathBuf::from("/proc/sys/kernel/random/boot_id"),
            mountinfo_path: PathBuf::from("/proc/self/mountinfo"),
        }
    }
}

/// Observed kernel/filesystem identity of a swap device node or swap file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ObservedNodeKind {
    BlockDevice { dev_t: String },
    RegularFile { fs_dev: u64, inode: u64 },
}

/// Narrow OS inspection seam for block nodes and sysfs symlink canonicalization.
pub(crate) trait SwapNodeInspector {
    fn inspect_node(&self, path: &Path) -> Result<ObservedNodeKind, String>;
    fn canonical_sysfs(&self, path: &Path) -> Result<PathBuf, String>;
}

/// Production OS node inspector using `lstat` (`symlink_metadata`) with zero link following.
pub(crate) struct SystemSwapNodeInspector;

fn classify_swap_node(
    path: &Path,
    is_symlink: bool,
    is_block: bool,
    is_file: bool,
    rdev: u64,
    dev: u64,
    ino: u64,
) -> Result<ObservedNodeKind, String> {
    if is_symlink {
        return Err(format!("refusing symlink swap node {}", path.display()));
    }
    if is_block {
        return Ok(ObservedNodeKind::BlockDevice {
            dev_t: linux_device_number(rdev),
        });
    }
    if is_file {
        return Ok(ObservedNodeKind::RegularFile {
            fs_dev: dev,
            inode: ino,
        });
    }
    Err(format!(
        "unsupported swap node file type {}",
        path.display()
    ))
}

impl SwapNodeInspector for SystemSwapNodeInspector {
    fn inspect_node(&self, path: &Path) -> Result<ObservedNodeKind, String> {
        let meta =
            fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        let ftype = meta.file_type();
        classify_swap_node(
            path,
            ftype.is_symlink(),
            ftype.is_block_device(),
            ftype.is_file(),
            meta.rdev(),
            meta.dev(),
            meta.ino(),
        )
    }

    fn canonical_sysfs(&self, path: &Path) -> Result<PathBuf, String> {
        fs::canonicalize(path).map_err(|e| format!("canonicalize {}: {e}", path.display()))
    }
}

fn read_bounded_text(path: &Path, max_bytes: u64) -> Result<String, String> {
    let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "{} exceeds bounded read limit ({max_bytes} B)",
            path.display()
        ));
    }
    String::from_utf8(bytes).map_err(|_| format!("{} is not valid UTF-8", path.display()))
}

fn verify_runtime_absent(paths: &RuntimePaths) -> Result<(), PredecessorObservationError> {
    let candidates = [
        (&paths.lifecycle_binding_file, "lifecycle-binding.json"),
        (&paths.pid_file, "ramsharedd.pid"),
        (&paths.swap_dev_file, "swap-dev"),
        (&paths.zram_dev_file, "zram-dev"),
        (&paths.socket, "wsl2d.sock"),
    ];
    for (path, label) in candidates {
        match fs::symlink_metadata(path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => {
                return Err(PredecessorObservationError::RuntimeEvidencePresent(
                    label.to_owned(),
                ));
            }
            Err(err) => {
                return Err(PredecessorObservationError::UnverifiableIdentity(format!(
                    "stat runtime {label}: {err}"
                )));
            }
        }
    }
    Ok(())
}

fn unescape_mountinfo_field(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let oct =
                ((bytes[i + 1] - b'0') << 6) | ((bytes[i + 2] - b'0') << 3) | (bytes[i + 3] - b'0');
            out.push(oct);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn parse_mount_id_for_path(
    mountinfo: &str,
    swap_path: &str,
    fs_dev: u64,
) -> Option<u64> {
    let target_dev = linux_device_number(fs_dev);
    let mut best: Option<(usize, u64)> = None;
    for line in mountinfo.lines() {
        let mut fields = line.split_whitespace();
        let mount_id = fields.next()?.parse::<u64>().ok()?;
        let _parent_id = fields.next()?;
        let major_minor = fields.next()?;
        let _root = fields.next()?;
        let mount_point_raw = fields.next()?;
        if major_minor != target_dev {
            continue;
        }
        let mount_point = unescape_mountinfo_field(mount_point_raw);
        let matches_prefix = if mount_point == "/" {
            swap_path.starts_with('/')
        } else {
            swap_path == mount_point
                || swap_path
                    .strip_prefix(&mount_point)
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        if matches_prefix && best.is_none_or(|(len, _)| mount_point.len() > len) {
            best = Some((mount_point.len(), mount_id));
        }
    }
    best.map(|(_, id)| id)
}

fn resolve_node_path(dev_root: &Path, canonical_path: &str) -> PathBuf {
    if let Some(rest) = canonical_path.strip_prefix("/dev/") {
        dev_root.join(rest)
    } else {
        PathBuf::from(canonical_path)
    }
}

fn read_zram_backing_dev(
    sysfs_target: &Path,
) -> Result<Option<String>, PredecessorObservationError> {
    let path = sysfs_target.join("backing_dev");
    match File::open(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(PredecessorObservationError::UnverifiableIdentity(format!(
            "open {}: {err}",
            path.display()
        ))),
        Ok(_) => {
            let text = read_bounded_text(&path, MAX_SYSFS_TEXT_BYTES)
                .map_err(PredecessorObservationError::UnverifiableIdentity)?;
            let trimmed = text.trim();
            if trimmed == "none" {
                Ok(None)
            } else {
                Err(PredecessorObservationError::ManagedOrGhostSwapPresent(
                    format!("zram backing_dev attached ({trimmed})"),
                ))
            }
        }
    }
}

fn observe_zram_entry<I: SwapNodeInspector>(
    path: String,
    size_kib: u64,
    used_kib: u64,
    priority: i32,
    boot_id: &str,
    env: &ForeignSwapEnvironment,
    inspector: &I,
) -> Result<(ObservedSwapIdentity, PinnedPredecessorSwap), PredecessorObservationError> {
    if priority >= MANAGED_ZRAM_PRIORITY {
        return Err(PredecessorObservationError::ManagedOrGhostSwapPresent(
            format!("{path} has managed-tier priority {priority} >= {MANAGED_ZRAM_PRIORITY}"),
        ));
    }
    if size_kib == 0 {
        return Err(PredecessorObservationError::UnverifiableIdentity(format!(
            "{path} reported zero swap size"
        )));
    }
    let node_path = resolve_node_path(&env.dev_root, &path);
    let dev_t = match inspector
        .inspect_node(&node_path)
        .map_err(PredecessorObservationError::UnverifiableIdentity)?
    {
        ObservedNodeKind::BlockDevice { dev_t } => dev_t,
        ObservedNodeKind::RegularFile { .. } => {
            return Err(PredecessorObservationError::UnverifiableIdentity(format!(
                "{path} is not a block device"
            )));
        }
    };
    let basename = Path::new(&path)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            PredecessorObservationError::UnverifiableIdentity(format!(
                "invalid zram device name {path}"
            ))
        })?;
    let sysfs_target = inspector
        .canonical_sysfs(&env.sys_class_block.join(basename))
        .map_err(PredecessorObservationError::UnverifiableIdentity)?;
    let sysfs_dev_raw = read_bounded_text(&sysfs_target.join("dev"), MAX_SYSFS_TEXT_BYTES)
        .map_err(PredecessorObservationError::UnverifiableIdentity)?;
    let sysfs_dev_t = parse_sysfs_device_number(&sysfs_dev_raw)
        .map_err(|e| PredecessorObservationError::UnverifiableIdentity(e.to_string()))?;
    if sysfs_dev_t != dev_t {
        return Err(PredecessorObservationError::UnverifiableIdentity(format!(
            "{path} dev_t {dev_t} disagrees with sysfs {sysfs_dev_t}"
        )));
    }
    let diskseq_raw = read_bounded_text(&sysfs_target.join("diskseq"), MAX_SYSFS_TEXT_BYTES)
        .map_err(PredecessorObservationError::UnverifiableIdentity)?;
    let disk_generation = diskseq_raw.trim().parse::<u64>().map_err(|_| {
        PredecessorObservationError::UnverifiableIdentity(format!(
            "{path} sysfs diskseq is invalid"
        ))
    })?;
    let backing_dev = read_zram_backing_dev(&sysfs_target)?;
    let sysfs_str = sysfs_target.to_string_lossy().into_owned();
    let observed = ObservedSwapIdentity {
        path: path.clone(),
        is_zram: true,
        is_deleted: false,
        dev_t: Some(dev_t.clone()),
        sysfs_target: Some(sysfs_str.clone()),
        sysfs_dev_t: Some(sysfs_dev_t.clone()),
        boot_id: boot_id.to_owned(),
        disk_generation: Some(disk_generation),
        backing_dev,
        fs_dev: None,
        inode: None,
        mount_id: None,
        size_kib,
        used_kib,
        priority,
    };
    let pinned = PinnedPredecessorSwap {
        path,
        dev_t,
        sysfs_target: sysfs_str,
        sysfs_dev_t,
        boot_id: boot_id.to_owned(),
        disk_generation,
        size_kib,
        priority,
    };
    Ok((observed, pinned))
}

#[allow(clippy::too_many_arguments)]
fn observe_fallback_entry<I: SwapNodeInspector>(
    path: String,
    size_kib: u64,
    used_kib: u64,
    priority: i32,
    boot_id: &str,
    env: &ForeignSwapEnvironment,
    inspector: &I,
    mountinfo_cache: &mut Option<String>,
) -> Result<(ObservedSwapIdentity, PinnedFallbackSwap), PredecessorObservationError> {
    if size_kib == 0 {
        return Err(PredecessorObservationError::UnverifiableIdentity(format!(
            "{path} reported zero swap size"
        )));
    }
    let node_path = resolve_node_path(&env.dev_root, &path);
    match inspector
        .inspect_node(&node_path)
        .map_err(PredecessorObservationError::UnverifiableIdentity)?
    {
        ObservedNodeKind::BlockDevice { dev_t } => {
            let observed = ObservedSwapIdentity {
                path: path.clone(),
                is_zram: false,
                is_deleted: false,
                dev_t: Some(dev_t.clone()),
                sysfs_target: None,
                sysfs_dev_t: None,
                boot_id: boot_id.to_owned(),
                disk_generation: None,
                backing_dev: None,
                fs_dev: None,
                inode: None,
                mount_id: None,
                size_kib,
                used_kib,
                priority,
            };
            let pinned = PinnedFallbackSwap {
                path,
                dev_t: Some(dev_t),
                fs_dev: None,
                inode: None,
                mount_id: None,
                size_kib,
                priority,
            };
            Ok((observed, pinned))
        }
        ObservedNodeKind::RegularFile { fs_dev, inode } => {
            if mountinfo_cache.is_none() {
                let text = read_bounded_text(&env.mountinfo_path, MAX_MOUNTINFO_BYTES)
                    .map_err(PredecessorObservationError::UnverifiableIdentity)?;
                *mountinfo_cache = Some(text);
            }
            let mountinfo = mountinfo_cache.as_deref().unwrap_or_default();
            let mount_id = parse_mount_id_for_path(mountinfo, &path, fs_dev).ok_or_else(|| {
                PredecessorObservationError::UnverifiableIdentity(format!(
                    "cannot resolve mount_id for swap file {path}"
                ))
            })?;
            let observed = ObservedSwapIdentity {
                path: path.clone(),
                is_zram: false,
                is_deleted: false,
                dev_t: None,
                sysfs_target: None,
                sysfs_dev_t: None,
                boot_id: boot_id.to_owned(),
                disk_generation: None,
                backing_dev: None,
                fs_dev: Some(fs_dev),
                inode: Some(inode),
                mount_id: Some(mount_id),
                size_kib,
                used_kib,
                priority,
            };
            let pinned = PinnedFallbackSwap {
                path,
                dev_t: None,
                fs_dev: Some(fs_dev),
                inode: Some(inode),
                mount_id: Some(mount_id),
                size_kib,
                priority,
            };
            Ok((observed, pinned))
        }
    }
}

fn observe_live_entries<I: SwapNodeInspector>(
    paths: &RuntimePaths,
    env: &ForeignSwapEnvironment,
    inspector: &I,
) -> Result<(Vec<ObservedSwapIdentity>, PinnedBaseline), PredecessorObservationError> {
    verify_runtime_absent(paths)?;
    let boot_raw = read_bounded_text(&env.boot_id_path, MAX_SYSFS_TEXT_BYTES)
        .map_err(PredecessorObservationError::UnverifiableIdentity)?;
    let boot_id = boot_raw.trim().to_ascii_lowercase();
    if !canonical_boot_id(&boot_id) {
        return Err(PredecessorObservationError::UnverifiableIdentity(
            "kernel boot_id is not canonical".into(),
        ));
    }
    let swaps_raw = read_bounded_text(&env.proc_swaps, MAX_PROC_SWAPS_BYTES)
        .map_err(PredecessorObservationError::UnverifiableIdentity)?;
    let entries = parse_proc_swaps(&swaps_raw)
        .map_err(|e| PredecessorObservationError::UnverifiableIdentity(e.to_string()))?;
    if entries.len() > MAX_ROLE_ENTRIES {
        return Err(PredecessorObservationError::UnverifiableIdentity(
            "live swap table exceeds 64 entries".into(),
        ));
    }
    let mut observed = Vec::with_capacity(entries.len());
    let mut legacy_predecessor_swaps = Vec::new();
    let mut preserved_fallbacks = Vec::new();
    let mut mountinfo_cache = None;

    for entry in entries {
        if entry.is_ghost() {
            return Err(PredecessorObservationError::ManagedOrGhostSwapPresent(
                format!("ghost swap entry {}", entry.filename),
            ));
        }
        let bare = entry.bare_path();
        if is_nbd_device_path(&bare)
            || is_ublk_device_path(&bare)
            || is_ramshared_logical_path(&bare)
        {
            return Err(PredecessorObservationError::ManagedOrGhostSwapPresent(
                format!("managed block swap {}", entry.canonical_path()),
            ));
        }
        if is_zram_device_path(&bare) {
            let path = entry.canonical_path();
            let (obs, pin) = observe_zram_entry(
                path,
                entry.size_kb,
                entry.used_kb,
                entry.priority,
                &boot_id,
                env,
                inspector,
            )?;
            observed.push(obs);
            legacy_predecessor_swaps.push(pin);
        } else {
            let path = if bare.starts_with('/') {
                bare
            } else {
                entry.canonical_path()
            };
            let (obs, pin) = observe_fallback_entry(
                path,
                entry.size_kb,
                entry.used_kb,
                entry.priority,
                &boot_id,
                env,
                inspector,
                &mut mountinfo_cache,
            )?;
            observed.push(obs);
            preserved_fallbacks.push(pin);
        }
    }

    legacy_predecessor_swaps.sort_by(|a, b| a.path.cmp(&b.path));
    preserved_fallbacks.sort_by(|a, b| a.path.cmp(&b.path));
    let baseline = PinnedBaseline {
        boot_id,
        managed: Vec::new(),
        legacy_predecessor_swaps,
        preserved_fallbacks,
    };
    Ok((observed, baseline))
}

/// Pins a verified foreign standalone ZRAM predecessor baseline (`M = empty`, `L != empty`).
pub(in crate::cascade::cascade_io) fn observe_foreign_predecessor_baseline_with<
    I: SwapNodeInspector,
>(
    paths: &RuntimePaths,
    env: &ForeignSwapEnvironment,
    inspector: &I,
) -> Result<PinnedBaseline, PredecessorObservationError> {
    let (observed, baseline) = observe_live_entries(paths, env, inspector)?;
    if baseline.legacy_predecessor_swaps.is_empty() {
        return Err(PredecessorObservationError::UnverifiableIdentity(
            "no verified foreign ZRAM predecessor swap is active".into(),
        ));
    }
    let _roles = partition(&observed, &baseline, true)
        .map_err(|e| PredecessorObservationError::BaselineDrift(e.to_string()))?;
    Ok(baseline)
}

/// Production entry point pinning the live host's foreign ZRAM predecessor baseline.
pub(crate) fn observe_foreign_predecessor_baseline_system()
-> Result<PinnedBaseline, PredecessorObservationError> {
    observe_foreign_predecessor_baseline_with(
        &RuntimePaths::system(),
        &ForeignSwapEnvironment::system(),
        &SystemSwapNodeInspector,
    )
}

/// Revalidates live procfs/sysfs state against an already-pinned foreign baseline.
pub(in crate::cascade::cascade_io) fn revalidate_foreign_predecessor_baseline_with<
    I: SwapNodeInspector,
>(
    pinned: &PinnedBaseline,
    paths: &RuntimePaths,
    env: &ForeignSwapEnvironment,
    inspector: &I,
) -> Result<Roles, PredecessorObservationError> {
    let (observed, _) = observe_live_entries(paths, env, inspector)?;
    let roles = partition(&observed, pinned, true)
        .map_err(|e| PredecessorObservationError::BaselineDrift(e.to_string()))?;
    Ok(roles)
}

/// Production entry point revalidating the live host against `pinned` before publication.
pub(crate) fn revalidate_foreign_predecessor_baseline_system(
    pinned: &PinnedBaseline,
) -> Result<Roles, PredecessorObservationError> {
    revalidate_foreign_predecessor_baseline_with(
        pinned,
        &RuntimePaths::system(),
        &ForeignSwapEnvironment::system(),
        &SystemSwapNodeInspector,
    )
}

#[cfg(test)]
mod tests;
