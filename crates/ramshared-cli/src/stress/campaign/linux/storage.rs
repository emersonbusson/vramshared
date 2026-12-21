// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/stress/campaign/linux/storage.rs
//! Exact campaign lock and private, durable receipt publication.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{
    AtFlags, FileType, FlockOperation, Mode, OFlags, RenameFlags, fstat, fsync, open, openat,
    renameat_with, unlinkat,
};
use rustix::process::{Uid, geteuid};

use super::Receipt;

const RECEIPT_LIMIT: usize = 256 * 1024;
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const PRIVATE: Mode = Mode::RUSR.union(Mode::WUSR);
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn owned_directory(directory: &OwnedFd, owner: Uid) -> io::Result<()> {
    let stat = fstat(directory)?;
    if stat.st_uid != owner.as_raw() || stat.st_mode & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "benchmark directory ownership unavailable",
        ));
    }
    Ok(())
}

pub(super) fn lock(root: &Path) -> Result<OwnedFd, String> {
    if !geteuid().is_root() {
        return Err("administrator rights are required to start the benchmark".into());
    }
    lock_owned(root, geteuid())
}

fn lock_owned(root: &Path, owner: Uid) -> Result<OwnedFd, String> {
    let directory = open(root, DIRECTORY, Mode::empty())
        .map_err(|error| format!("benchmark runtime directory unavailable: {error}"))?;
    owned_directory(&directory, owner).map_err(|error| error.to_string())?;
    let lock = openat(
        &directory,
        "benchmark.lock",
        OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        PRIVATE,
    )
    .map_err(|error| format!("benchmark lock unavailable: {error}"))?;
    let stat = fstat(&lock).map_err(|error| error.to_string())?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || stat.st_uid != owner.as_raw()
        || stat.st_nlink != 1
        || stat.st_mode & 0o077 != 0
    {
        return Err("benchmark lock identity is invalid".into());
    }
    rustix::fs::flock(&lock, FlockOperation::NonBlockingLockExclusive).map_err(|error| {
        if error == rustix::io::Errno::WOULDBLOCK {
            "another Top benchmark is active".into()
        } else {
            format!("benchmark lock unavailable: {error}")
        }
    })?;
    Ok(lock)
}

pub(super) fn archive(receipt: &Receipt, root: &Path) -> Result<PathBuf, String> {
    let mut body = serde_json::to_vec(receipt).map_err(|error| error.to_string())?;
    body.push(b'\n');
    if body.len() > RECEIPT_LIMIT {
        return Err("benchmark receipt exceeded the storage limit".into());
    }
    let directory = open(root, DIRECTORY, Mode::empty()).map_err(|error| error.to_string())?;
    owned_directory(&directory, geteuid()).map_err(|error| error.to_string())?;
    let name = "benchmark-runs";
    match rustix::fs::mkdirat(&directory, name, PRIVATE | Mode::XUSR) {
        Ok(()) => fsync(&directory).map_err(|error| error.to_string())?,
        Err(rustix::io::Errno::EXIST) => {}
        Err(error) => return Err(error.to_string()),
    }
    let target =
        openat(&directory, name, DIRECTORY, Mode::empty()).map_err(|error| error.to_string())?;
    owned_directory(&target, geteuid()).map_err(|error| error.to_string())?;
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?;
    let id = format!(
        "{}-{}-{}",
        epoch.as_nanos(),
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    let temporary = format!(".{id}.tmp");
    let file = openat(
        &target,
        temporary.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        PRIVATE,
    )
    .map_err(|error| error.to_string())?;
    let entry = format!("run-{id}.json");
    let published: io::Result<()> = (|| {
        let mut file = File::from(file);
        file.write_all(&body)?;
        file.sync_all()?;
        renameat_with(
            &target,
            temporary.as_str(),
            &target,
            entry.as_str(),
            RenameFlags::NOREPLACE,
        )?;
        fsync(&target)?;
        Ok(())
    })();
    if let Err(error) = published {
        let _ = unlinkat(&target, temporary.as_str(), AtFlags::empty());
        return Err(error.to_string());
    }
    Ok(root.join(name).join(entry))
}

pub(super) fn load_reference(path: &Path) -> Result<Receipt, &'static str> {
    let file = open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| "reference receipt is unavailable")?;
    let stat = fstat(&file).map_err(|_| "reference receipt is unavailable")?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err("reference receipt must be a regular file");
    }
    let mut bytes = Vec::new();
    File::from(file)
        .take(RECEIPT_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "reference receipt could not be read")?;
    if bytes.len() > RECEIPT_LIMIT {
        return Err("reference receipt exceeded the size limit");
    }
    serde_json::from_slice(&bytes).map_err(|_| "reference receipt schema is invalid")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};

    use crate::stress::campaign::{Mode, tests::comparison_receipt};

    use super::*;

    #[test]
    fn campaign_custody_and_receipt_are_exclusive_and_private() {
        let path = std::env::temp_dir().join(format!(
            "ramshared-benchmark-storage-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        let first = lock_owned(&path, geteuid()).unwrap();
        assert_eq!(
            lock_owned(&path, geteuid()).unwrap_err(),
            "another Top benchmark is active"
        );
        drop(first);
        assert!(lock_owned(&path, geteuid()).is_ok());
        if !geteuid().is_root() {
            assert!(lock(&path).unwrap_err().contains("administrator"));
        }

        let receipt = comparison_receipt(Mode::Tiers, 8.0);
        let saved = archive(&receipt, &path).unwrap();
        assert_eq!(
            std::fs::metadata(&saved).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let decoded = load_reference(&saved).unwrap();
        assert!(receipt.compare(&decoded).is_ok());
        assert!(archive(&receipt, &path).unwrap() != saved);
        let link = path.join("foreign.json");
        symlink(&saved, &link).unwrap();
        assert!(load_reference(&link).is_err());
        assert!(load_reference(&path).is_err());
        let bad = path.join("invalid.json");
        std::fs::write(&bad, b"{").unwrap();
        assert!(load_reference(&bad).is_err());
        std::fs::write(&bad, vec![b' '; RECEIPT_LIMIT + 1]).unwrap();
        assert!(load_reference(&bad).unwrap_err().contains("size limit"));
        let lock_path = path.join("benchmark.lock");
        let linked_lock = path.join("other-lock");
        std::fs::hard_link(&lock_path, &linked_lock).unwrap();
        assert!(
            lock_owned(&path, geteuid())
                .unwrap_err()
                .contains("identity")
        );
        std::fs::remove_file(linked_lock).unwrap();

        let target = path.join("benchmark-runs");
        let count = std::fs::read_dir(&target).unwrap().count();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(archive(&receipt, &path).unwrap_err().contains("ownership"));
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), count);

        std::fs::remove_dir_all(path).unwrap();
    }
}
