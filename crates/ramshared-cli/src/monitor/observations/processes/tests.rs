// SPDX-License-Identifier: MIT
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/observations/processes/tests.rs
#![allow(clippy::unwrap_used)]

use std::fs;
use std::os::unix::fs::symlink;

use super::*;

fn check_order(values: &[Option<u64>], k: usize) {
    let mut collector = Collector::new(k);
    let capacity = collector.top.capacity();
    let mut expected = Vec::new();
    let mut external = Vec::new();
    for (index, &value) in values.iter().enumerate() {
        let row = ProcessObservation {
            rss_kib: value,
            swap_kib: Some(0),
            cpu_ticks: Some(index as u64),
            managed: index % 3 == 0,
            ..ProcessObservation::default()
        };
        expected.push((value, row.cpu_ticks));
        if !row.managed {
            external.push(value);
        }
        if let Some(at) = collector.observe(&row, true) {
            collector.retain(at, row);
        }
        assert!(collector.top.len() <= k);
        assert_eq!(collector.top.capacity(), capacity);
    }
    expected.sort_by_key(|(key, _)| std::cmp::Reverse(*key));
    let result = collector.finish();
    let rows = result
        .top
        .iter()
        .map(|row| (row.footprint_kib(), row.cpu_ticks));
    assert!(rows.eq(expected.into_iter().take(k)));
    assert_eq!(result.totals.visible_processes, values.len() as u64);
    let eligible: Vec<_> = external
        .iter()
        .flatten()
        .copied()
        .filter(|n| *n >= 524288)
        .collect();
    let label = if !eligible.is_empty() {
        "UNMANAGED_MEMORY"
    } else if external.contains(&None) {
        "UNCLASSIFIED"
    } else {
        "NONE"
    };
    let sum = eligible.iter().copied().fold(0u64, u64::saturating_add);
    assert_eq!(result.usage, (label, sum, eligible.len() as u64));
}

#[test]
fn streaming_selection_matches_stable_sort_and_bounds_storage() {
    let alphabet = [
        None,
        Some(0),
        Some(1),
        Some(524287),
        Some(524288),
        Some(1048576),
    ];
    for n in 0..=5 {
        for mut code in 0..alphabet.len().pow(n) {
            let values: Vec<_> = (0..n)
                .map(|_| {
                    let v = alphabet[code % alphabet.len()];
                    code /= alphabet.len();
                    v
                })
                .collect();
            for k in 0..=values.len() + 1 {
                check_order(&values, k);
            }
        }
    }
    for k in [0, 1, 10] {
        check_order(&(0..4096).map(Some).collect::<Vec<_>>(), k);
        check_order(&(0..4096).rev().map(Some).collect::<Vec<_>>(), k);
        check_order(&vec![Some(0); 4096], k);
        check_order(
            &alphabet.into_iter().cycle().take(4096).collect::<Vec<_>>(),
            k,
        );
        check_order(&[Some(u64::MAX); 4], k);
    }
    let mut failed = Collector::new(usize::MAX);
    assert!(
        failed
            .observe(&ProcessObservation::default(), false)
            .is_none()
    );
    let scan = failed.finish();
    assert!(scan.incomplete && scan.top.is_empty());
    assert_eq!(scan.totals.visible_processes, 1);
}

#[test]
fn directory_identity_and_bounded_reads_survive_replacement() {
    // A Windows-backed WSL mount can resolve a renamed directory by its
    // old name. Exercise the Linux inode semantics of procfs on tmpfs.
    let fixture = if Path::new("/dev/shm").is_dir() {
        tempfile::tempdir_in("/dev/shm").unwrap()
    } else {
        tempfile::tempdir().unwrap()
    };
    let root = fixture.path();
    let path = root.join("1");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("comm"), "original").unwrap();
    let pid = open(&path, READ | OFlags::DIRECTORY, Mode::empty()).unwrap();
    fs::rename(&path, root.join("retired")).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("comm"), "replacement").unwrap();
    let mut scratch = [0; RECORD_CAP + 1];
    assert_eq!(read_text(&pid, "comm", &mut scratch), Ok("original"));
    fs::write(root.join("retired/status"), vec![b'a'; RECORD_CAP]).unwrap();
    assert_eq!(
        read_text(&pid, "status", &mut scratch).unwrap().len(),
        RECORD_CAP
    );
    fs::write(root.join("retired/status"), vec![b'a'; RECORD_CAP + 1]).unwrap();
    assert_eq!(
        read_text(&pid, "status", &mut scratch),
        Err(Errno::OVERFLOW)
    );
    symlink(path.join("comm"), root.join("retired/stat")).unwrap();
    assert!(read_text(&pid, "stat", &mut scratch).is_err());
    symlink(root.join("retired"), root.join("2")).unwrap();
    let scan = scan_processes(root, 10);
    assert_eq!(scan.top.len(), 1);
    assert_eq!(scan.top[0].comm, "replacement");
    assert!(scan.incomplete);
    assert_eq!(scan.totals.rss_kib, None);
    assert_eq!(scan.usage.0, "UNCLASSIFIED");
}

#[cfg(target_os = "linux")]
#[test]
fn reaped_process_cannot_supply_metadata_from_a_pinned_proc_directory() {
    use std::process::{Command, Stdio};

    let mut child = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let path = Path::new("/proc").join(child.id().to_string());
    let pid = open(path.as_path(), READ | OFlags::DIRECTORY, Mode::empty()).unwrap();
    let mut scratch = [0; 1025];
    let observed = read_text(&pid, "comm", &mut scratch).map(str::to_owned);
    // wait closes the child's input before reaping it.
    assert!(child.wait().unwrap().success());
    assert_eq!(observed.unwrap().trim(), "cat");
    assert!(matches!(
        read_text(&pid, "comm", &mut scratch),
        Err(Errno::NOENT | Errno::SRCH)
    ));
}

#[test]
fn broken_display_name_cannot_hide_a_readable_footprint() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("proc");
    let path = root.join("11");
    assert!(scan_processes(&root, 10).incomplete);
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("comm"), [0xff]).unwrap();
    fs::write(path.join("status"), "VmRSS: 524288 kB\nVmSwap: 1 kB\n").unwrap();
    fs::write(path.join("cgroup"), "0::/external.scope\n").unwrap();
    fs::write(path.join("io"), "read_bytes: 13\nwrite_bytes: 19\n").unwrap();
    let scan = scan_processes(&root, 1);
    assert!(scan.incomplete);
    assert_eq!(scan.usage, ("UNMANAGED_MEMORY", 524289, 1));
    assert_eq!(scan.totals.rss_kib, Some(524288));
    assert_eq!(scan.totals.swap_kib, Some(1));
    assert_eq!(scan.top[0].comm, "unknown");
    assert_eq!(scan.top[0].read_bytes, Some(13));
    assert_eq!(scan.top[0].write_bytes, Some(19));
    fs::remove_file(path.join("comm")).unwrap();
    let hidden = scan_processes(&root, 0);
    assert_eq!(hidden.usage, scan.usage);
    assert!(hidden.incomplete && hidden.top.is_empty());
    fs::remove_file(path.join("status")).unwrap();
    let gone = scan_processes(&root, 1);
    assert_eq!(gone.totals.visible_processes, 0);
    assert!(!gone.incomplete);
}

#[test]
fn process_fields_reject_ambiguous_or_overflowing_values() {
    assert_eq!(
        memory_fields("VmRSS: 0 kB\nVmSwap: 11 kB"),
        (Some(0), Some(11))
    );
    assert_eq!(
        memory_fields("VmRSS: 2 kB\nVmRSS: 7 kB\nVmSwap: 0 kB"),
        (None, Some(0))
    );
    assert_eq!(
        memory_fields("VmRSS: 7 B\nVmSwap: 11 kB extra"),
        (None, None)
    );
    assert_eq!(membership("0::/test.scope"), Some("/test.scope"));
    assert_eq!(membership("0::/"), Some("/"));
    let external = format!("/../..{WORKLOADS}/worker.scope");
    assert_eq!(
        membership(&format!("0::{external}")),
        Some(external.as_str())
    );
    assert!(!Path::new(&external).starts_with(WORKLOADS));
    for bad in [
        "",
        "0::a",
        "0::/a\n0::/b",
        "0::/a/../b",
        "0::/a\0",
        "0:bogus:/a\n0::/b",
    ] {
        assert!(membership(bad).is_none());
    }
    let stat = "1 (a ) b) S 0 0 0 0 0 0 0 0 0 0";
    assert_eq!(cpu_ticks(&format!("{stat} 3 4 9")), Some(7));
    assert_eq!(cpu_ticks(&format!("{stat} {} 1", u64::MAX)), None);
    assert_eq!(cpu_ticks("broken"), None);
}
