// SPDX-License-Identifier: MIT
// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/cascade/cascade_io/predecessor_swap/observe/tests.rs

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use super::*;

struct FakeInspector {
    nodes: BTreeMap<PathBuf, Result<ObservedNodeKind, String>>,
    sysfs: BTreeMap<PathBuf, Result<PathBuf, String>>,
}

impl SwapNodeInspector for FakeInspector {
    fn inspect_node(&self, path: &Path) -> Result<ObservedNodeKind, String> {
        self.nodes
            .get(path)
            .cloned()
            .unwrap_or_else(|| Err(format!("missing node {}", path.display())))
    }

    fn canonical_sysfs(&self, path: &Path) -> Result<PathBuf, String> {
        self.sysfs
            .get(path)
            .cloned()
            .unwrap_or_else(|| Err(format!("missing sysfs {}", path.display())))
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    paths: RuntimePaths,
    env: ForeignSwapEnvironment,
    zram_sysfs: PathBuf,
    inspector: FakeInspector,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = RuntimePaths::under(root);
        fs::create_dir_all(&paths.runtime_dir).unwrap();
        let proc_swaps = root.join("proc_swaps");
        let dev_root = root.join("dev");
        let sys_class_block = root.join("sys_class_block");
        let zram_sysfs = root.join("sys_devices_virtual_block_zram0");
        let boot_id_path = root.join("boot_id");
        let mountinfo_path = root.join("mountinfo");
        fs::create_dir_all(&dev_root).unwrap();
        fs::create_dir_all(&sys_class_block).unwrap();
        fs::create_dir_all(&zram_sysfs).unwrap();

        fs::write(&boot_id_path, "11111111-2222-4333-8444-555555555555\n").unwrap();
        fs::write(
            &proc_swaps,
            "Filename\tType\tSize\tUsed\tPriority\n\
             /dev/sdc\tpartition\t8388608\t254412\t-2\n\
             /dev/zram0\tpartition\t10485756\t6699136\t100\n",
        )
        .unwrap();
        fs::write(zram_sysfs.join("dev"), "252:0\n").unwrap();
        fs::write(zram_sysfs.join("diskseq"), "31\n").unwrap();
        fs::write(zram_sysfs.join("backing_dev"), "none\n").unwrap();
        fs::write(
            &mountinfo_path,
            "27 1 8:48 / / rw,relatime - ext4 /dev/sdd rw\n\
             42 27 8:48 /swap\\040dir /mnt/swap\\040dir rw,relatime - ext4 /dev/sdd rw\n",
        )
        .unwrap();

        let mut nodes = BTreeMap::new();
        nodes.insert(
            dev_root.join("zram0"),
            Ok(ObservedNodeKind::BlockDevice {
                dev_t: "252:0".into(),
            }),
        );
        nodes.insert(
            dev_root.join("sdc"),
            Ok(ObservedNodeKind::BlockDevice {
                dev_t: "8:32".into(),
            }),
        );
        let mut sysfs = BTreeMap::new();
        sysfs.insert(sys_class_block.join("zram0"), Ok(zram_sysfs.clone()));

        Self {
            _dir: dir,
            paths,
            env: ForeignSwapEnvironment {
                proc_swaps,
                dev_root,
                sys_class_block,
                boot_id_path,
                mountinfo_path,
            },
            zram_sysfs,
            inspector: FakeInspector { nodes, sysfs },
        }
    }
}

#[test]
fn observes_and_revalidates_verified_foreign_zram_and_refuses_all_adverse_cases() {
    let mut fx = Fixture::new();

    // 1. Legitimate foreign standalone ZRAM (prio 100 < 200, backing_dev=none) + block fallback.
    let baseline =
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector).unwrap();
    assert!(baseline.managed.is_empty());
    assert_eq!(baseline.legacy_predecessor_swaps.len(), 1);
    assert_eq!(baseline.legacy_predecessor_swaps[0].path, "/dev/zram0");
    assert_eq!(baseline.legacy_predecessor_swaps[0].disk_generation, 31);
    assert_eq!(baseline.preserved_fallbacks.len(), 1);
    assert_eq!(baseline.preserved_fallbacks[0].path, "/dev/sdc");

    // Revalidation passes when used_kib shifts while exact identities remain unchanged.
    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n\
         /dev/sdc\tpartition\t8388608\t500000\t-2\n\
         /dev/zram0\tpartition\t10485756\t7200000\t100\n",
    )
    .unwrap();
    let roles =
        revalidate_foreign_predecessor_baseline_with(&baseline, &fx.paths, &fx.env, &fx.inspector)
            .unwrap();
    assert!(roles.managed.is_empty());
    assert_eq!(roles.legacy_predecessors[0].used_kib, 7_200_000);

    // 2. Drift detection: diskseq change between pin and revalidation fails as BaselineDrift.
    fs::write(fx.zram_sysfs.join("diskseq"), "32\n").unwrap();
    let err =
        revalidate_foreign_predecessor_baseline_with(&baseline, &fx.paths, &fx.env, &fx.inspector)
            .unwrap_err();
    assert!(matches!(err, PredecessorObservationError::BaselineDrift(_)));
    assert!(err.to_string().contains("drifted"));
    fs::write(fx.zram_sysfs.join("diskseq"), "31\n").unwrap();

    // 3. Regular-file fallback swap pins fs_dev + inode + escaped mount_id cleanly.
    let swapfile = PathBuf::from("/mnt/swap dir/swapfile");
    fx.inspector.nodes.insert(
        swapfile.clone(),
        Ok(ObservedNodeKind::RegularFile {
            fs_dev: (8u64 << 8) | 48u64,
            inode: 7777,
        }),
    );
    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n\
         /mnt/swap\\040dir/swapfile\tfile\t2097152\t0\t-2\n\
         /dev/zram0\tpartition\t10485756\t1000\t100\n",
    )
    .unwrap();
    // Note: parse_proc_swaps splits on whitespace, so test non-space path for swapfile + separate
    // mountinfo prefix/unescape coverage directly.
    assert_eq!(
        parse_mount_id_for_path(
            &fs::read_to_string(&fx.env.mountinfo_path).unwrap(),
            "/mnt/swap dir/swapfile",
            (8u64 << 8) | 48u64
        ),
        Some(42)
    );
    assert_eq!(
        parse_mount_id_for_path(
            &fs::read_to_string(&fx.env.mountinfo_path).unwrap(),
            "/other/file",
            (8u64 << 8) | 48u64
        ),
        Some(27)
    );
    assert_eq!(
        parse_mount_id_for_path(
            &fs::read_to_string(&fx.env.mountinfo_path).unwrap(),
            "/other/file",
            (99u64 << 8) | 1u64
        ),
        None
    );

    let root_swap = PathBuf::from("/swapfile");
    fx.inspector.nodes.insert(
        root_swap,
        Ok(ObservedNodeKind::RegularFile {
            fs_dev: (8u64 << 8) | 48u64,
            inode: 8888,
        }),
    );
    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n\
         /swapfile\tfile\t2097152\t0\t-2\n\
         /dev/zram0\tpartition\t10485756\t1000\t100\n",
    )
    .unwrap();
    let file_base =
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector).unwrap();
    assert_eq!(file_base.preserved_fallbacks[0].mount_id, Some(27));
    assert_eq!(file_base.preserved_fallbacks[0].inode, Some(8888));

    // Missing mount_id for regular swap file fails closed.
    fx.inspector.nodes.insert(
        PathBuf::from("/swapfile"),
        Ok(ObservedNodeKind::RegularFile {
            fs_dev: (99u64 << 8) | 9u64,
            inode: 8888,
        }),
    );
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::UnverifiableIdentity(_))
    ));

    // Restore standard block fallback swaps.
    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n\
         /dev/sdc\tpartition\t8388608\t254412\t-2\n\
         /dev/zram0\tpartition\t10485756\t6699136\t100\n",
    )
    .unwrap();

    // 4. Kernel without CONFIG_ZRAM_WRITEBACK (backing_dev missing) still passes.
    fs::remove_file(fx.zram_sysfs.join("backing_dev")).unwrap();
    assert!(observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector).is_ok());

    // 5. ZRAM with backing_dev attached MUST fail as ManagedOrGhostSwapPresent!
    fs::write(fx.zram_sysfs.join("backing_dev"), "/dev/nbd0\n").unwrap();
    let err =
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector).unwrap_err();
    assert!(matches!(
        err,
        PredecessorObservationError::ManagedOrGhostSwapPresent(_)
    ));
    assert!(err.to_string().contains("managed or ghost"));
    fs::write(fx.zram_sysfs.join("backing_dev"), "none\n").unwrap();

    // 6. Managed runtime artifact under /run/ramshared MUST fail as RuntimeEvidencePresent!
    fs::write(&fx.paths.pid_file, "1234\n").unwrap();
    let err =
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector).unwrap_err();
    assert!(matches!(
        err,
        PredecessorObservationError::RuntimeEvidencePresent(_)
    ));
    assert!(err.to_string().contains("runtime evidence"));
    fs::remove_file(&fx.paths.pid_file).unwrap();

    // 7. ZRAM at priority >= 200 (RamShared managed priority) MUST fail!
    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n\
         /dev/sdc\tpartition\t8388608\t0\t-2\n\
         /dev/zram0\tpartition\t10485756\t0\t200\n",
    )
    .unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::ManagedOrGhostSwapPresent(_))
    ));

    // 8. NBD swap or ghost (deleted) swap MUST fail!
    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n\
         /dev/nbd0\tpartition\t4194304\t0\t100\n\
         /dev/zram0\tpartition\t10485756\t0\t100\n",
    )
    .unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::ManagedOrGhostSwapPresent(_))
    ));

    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n\
         /dev/zram0\\040(deleted)\tpartition\t10485756\t0\t100\n",
    )
    .unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::ManagedOrGhostSwapPresent(_))
    ));

    // 9. No legacy ZRAM active (only fallback) fails closed for predecessor opt-in!
    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n/dev/sdc\tpartition\t8388608\t0\t-2\n",
    )
    .unwrap();
    let err =
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector).unwrap_err();
    assert!(matches!(
        err,
        PredecessorObservationError::UnverifiableIdentity(_)
    ));
    assert!(err.to_string().contains("unverifiable"));

    // 10. Priority tie or inversion (legacy prio <= fallback prio) fails via partition!
    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n\
         /dev/sdc\tpartition\t8388608\t0\t100\n\
         /dev/zram0\tpartition\t10485756\t0\t100\n",
    )
    .unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::BaselineDrift(_))
    ));

    // 11. Zero swap size, bad boot_id, mismatched sysfs dev_t, bad diskseq, >64 entries, non-block zram.
    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n\
         /dev/sdc\tpartition\t8388608\t0\t-2\n\
         /dev/zram0\tpartition\t0\t0\t100\n",
    )
    .unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::UnverifiableIdentity(_))
    ));

    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n\
         /dev/sdc\tpartition\t0\t0\t-2\n\
         /dev/zram0\tpartition\t10485756\t0\t100\n",
    )
    .unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::UnverifiableIdentity(_))
    ));

    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n\
         /dev/sdc\tpartition\t8388608\t0\t-2\n\
         /dev/zram0\tpartition\t10485756\t0\t100\n",
    )
    .unwrap();
    fs::write(fx.zram_sysfs.join("dev"), "252:99\n").unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::UnverifiableIdentity(_))
    ));
    fs::write(fx.zram_sysfs.join("dev"), "252:0\n").unwrap();

    fs::write(fx.zram_sysfs.join("diskseq"), "not-a-number\n").unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::UnverifiableIdentity(_))
    ));
    fs::write(fx.zram_sysfs.join("diskseq"), "31\n").unwrap();

    fs::write(&fx.env.boot_id_path, "bad-uuid\n").unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::UnverifiableIdentity(_))
    ));
    fs::write(
        &fx.env.boot_id_path,
        "11111111-2222-4333-8444-555555555555\n",
    )
    .unwrap();

    // Non-block zram node fails closed.
    fx.inspector.nodes.insert(
        fx.env.dev_root.join("zram0"),
        Ok(ObservedNodeKind::RegularFile {
            fs_dev: 1,
            inode: 2,
        }),
    );
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::UnverifiableIdentity(_))
    ));

    // > 64 swaps fails closed.
    let mut many = String::from("Filename\tType\tSize\tUsed\tPriority\n");
    for i in 0..65 {
        many.push_str(&format!("/swap{i}\tfile\t1024\t0\t-2\n"));
    }
    fs::write(&fx.env.proc_swaps, many).unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::UnverifiableIdentity(_))
    ));
}

#[test]
fn system_node_inspector_and_bounded_reader_enforce_link_and_size_guards() {
    let dir = tempfile::tempdir().unwrap();
    let reg = dir.path().join("swapfile");
    fs::write(&reg, b"data").unwrap();
    let link = dir.path().join("link");
    symlink(&reg, &link).unwrap();

    let inspector = SystemSwapNodeInspector;
    assert!(matches!(
        inspector.inspect_node(&reg),
        Ok(ObservedNodeKind::RegularFile { .. })
    ));
    assert!(inspector.inspect_node(&link).is_err());
    assert!(inspector.inspect_node(dir.path()).is_err());
    assert!(inspector.canonical_sysfs(&link).is_ok());
    assert!(
        inspector
            .canonical_sysfs(&dir.path().join("absent"))
            .is_err()
    );

    // Bounded reader rejects oversize and non-UTF8 files.
    let big = dir.path().join("big");
    fs::write(&big, vec![b'a'; 32]).unwrap();
    assert!(read_bounded_text(&big, 16).is_err());
    let non_utf8 = dir.path().join("bin");
    fs::write(&non_utf8, [0xff, 0xfe]).unwrap();
    assert!(read_bounded_text(&non_utf8, 16).is_err());

    // ForeignSwapEnvironment::system points to canonical Linux paths.
    let sys = ForeignSwapEnvironment::system();
    assert_eq!(sys.proc_swaps, Path::new("/proc/swaps"));
    assert_eq!(
        sys.boot_id_path,
        Path::new("/proc/sys/kernel/random/boot_id")
    );

    // classify_swap_node handles block device, regular file, symlink, and unsupported type.
    assert_eq!(
        classify_swap_node(Path::new("/dev/zram0"), false, true, false, 0xfc00, 0, 0).unwrap(),
        ObservedNodeKind::BlockDevice {
            dev_t: "252:0".into()
        }
    );
    assert!(classify_swap_node(Path::new("/dev/link"), true, false, true, 0, 1, 2).is_err());

    // Runtime stat error (ENOTDIR via file-as-directory parent), unreadable backing_dev (ENOTDIR),
    // invalid sysfs dev, missing mountinfo, malformed /proc/swaps, and relative fallback path.
    let mut fx = Fixture::new();
    let blocker = dir.path().join("not-a-dir");
    fs::write(&blocker, b"file").unwrap();
    let mut bad_paths = RuntimePaths::under(&blocker);
    bad_paths.pid_file = blocker.join("ramsharedd.pid");
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&bad_paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::UnverifiableIdentity(_))
    ));

    // Directory at backing_dev causes read error -> UnverifiableIdentity.
    fs::remove_file(fx.zram_sysfs.join("backing_dev")).unwrap();
    fs::create_dir(fx.zram_sysfs.join("backing_dev")).unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::UnverifiableIdentity(_))
    ));
    fs::remove_dir(fx.zram_sysfs.join("backing_dev")).unwrap();
    fs::write(fx.zram_sysfs.join("backing_dev"), "none\n").unwrap();

    // Malformed sysfs dev format -> UnverifiableIdentity.
    fs::write(fx.zram_sysfs.join("dev"), "not-major-minor\n").unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::UnverifiableIdentity(_))
    ));
    fs::write(fx.zram_sysfs.join("dev"), "252:0\n").unwrap();

    // Missing mountinfo when regular swapfile is present -> UnverifiableIdentity.
    fs::remove_file(&fx.env.mountinfo_path).unwrap();
    fx.inspector.nodes.insert(
        PathBuf::from("/swapfile"),
        Ok(ObservedNodeKind::RegularFile {
            fs_dev: (8u64 << 8) | 48u64,
            inode: 77,
        }),
    );
    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n\
         /swapfile\tfile\t2097152\t0\t-2\n\
         /dev/zram0\tpartition\t10485756\t1000\t100\n",
    )
    .unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::UnverifiableIdentity(_))
    ));

    // Relative swap path (no leading '/') canonicalizes through /dev.
    fs::write(
        &fx.env.proc_swaps,
        "Filename\tType\tSize\tUsed\tPriority\n\
         sdc\tpartition\t8388608\t0\t-2\n\
         /dev/zram0\tpartition\t10485756\t1000\t100\n",
    )
    .unwrap();
    assert!(observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector).is_ok());

    // Malformed /proc/swaps header -> UnverifiableIdentity.
    fs::write(&fx.env.proc_swaps, "not a swaps header\nbad\n").unwrap();
    assert!(matches!(
        observe_foreign_predecessor_baseline_with(&fx.paths, &fx.env, &fx.inspector),
        Err(PredecessorObservationError::UnverifiableIdentity(_))
    ));

    // Read-only production entrypoints: execute without mutating host; bogus boot_id must refuse.
    let _ = observe_foreign_predecessor_baseline_system();
    let bogus = PinnedBaseline {
        boot_id: "00000000-0000-4000-8000-000000000000".into(),
        managed: Vec::new(),
        legacy_predecessor_swaps: Vec::new(),
        preserved_fallbacks: Vec::new(),
    };
    assert!(revalidate_foreign_predecessor_baseline_system(&bogus).is_err());
}
