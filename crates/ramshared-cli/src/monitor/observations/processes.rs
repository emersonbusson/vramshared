// SPDX-License-Identifier: MIT
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/observations/processes.rs
//! One population for totals and classification, with a bounded display list.

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::fs::{Dir, Mode, OFlags, open, openat};
use rustix::io::{Errno, read};

use super::super::classify::UnmanagedUsage;
use super::super::model::{ProcessMemoryTotals, ProcessObservation};
use super::{WORKLOADS, sanitize_cgroup, sanitize_label};

const RECORD_CAP: usize = 16 * 1024;
const RETRY_LIMIT: Duration = Duration::from_millis(10);
const READ: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);

pub(in crate::monitor) struct ProcessScan {
    pub(in crate::monitor) top: Vec<ProcessObservation>,
    pub(in crate::monitor) totals: ProcessMemoryTotals,
    pub(in crate::monitor) usage: (&'static str, u64, u64),
    pub(in crate::monitor) incomplete: bool,
}

struct Collector {
    top: VecDeque<ProcessObservation>,
    limit: usize,
    totals: ProcessMemoryTotals,
    usage: UnmanagedUsage,
    population_incomplete: bool,
    evidence_incomplete: bool,
}

impl Collector {
    fn new(limit: usize) -> Self {
        let mut top = VecDeque::new();
        let failed = top.try_reserve_exact(limit).is_err();
        Self {
            top,
            limit: if failed { 0 } else { limit },
            totals: ProcessMemoryTotals {
                visible_processes: 0,
                rss_kib: Some(0),
                swap_kib: Some(0),
            },
            usage: UnmanagedUsage::default(),
            population_incomplete: false,
            evidence_incomplete: failed,
        }
    }

    fn observe(&mut self, row: &ProcessObservation, membership_known: bool) -> Option<usize> {
        let totals = &mut self.totals;
        totals.visible_processes = totals.visible_processes.saturating_add(1);
        totals.rss_kib = totals
            .rss_kib
            .zip(row.rss_kib)
            .map(|(a, b)| a.saturating_add(b));
        totals.swap_kib = totals
            .swap_kib
            .zip(row.swap_kib)
            .map(|(a, b)| a.saturating_add(b));
        self.usage.observe(row, membership_known);
        self.evidence_incomplete |= !membership_known;

        let key = row.footprint_kib();
        if self.limit == 0
            || (self.top.len() == self.limit
                && self
                    .top
                    .back()
                    .is_some_and(|last| last.footprint_kib() >= key))
        {
            return None;
        }
        // Ascending input repeatedly displaces the tail. A deque lets each
        // new maximum replace it without shifting K large process records.
        if self
            .top
            .front()
            .is_some_and(|first| key > first.footprint_kib())
        {
            return Some(0);
        }
        // Insert after all ties, exactly as a stable descending sort would.
        Some(
            self.top
                .partition_point(|existing| existing.footprint_kib() >= key),
        )
    }

    fn retain(&mut self, index: usize, row: ProcessObservation) {
        if self.top.len() == self.limit {
            self.top.pop_back();
        }
        self.top.insert(index, row);
    }

    fn finish(mut self) -> ProcessScan {
        if self.population_incomplete {
            self.totals.rss_kib = None;
            self.totals.swap_kib = None;
        }
        ProcessScan {
            top: self.top.into(),
            totals: self.totals,
            usage: self.usage.finish(!self.population_incomplete),
            incomplete: self.population_incomplete || self.evidence_incomplete,
        }
    }
}

pub(in crate::monitor) fn scan_processes(root: &Path, limit: usize) -> ProcessScan {
    let mut collector = Collector::new(limit);
    if visit_processes(root, &mut collector).is_err() {
        collector.population_incomplete = true;
    }
    collector.finish()
}

fn visit_processes(root: &Path, collector: &mut Collector) -> Result<(), Errno> {
    let directory = open(root, READ | OFlags::DIRECTORY, Mode::empty())?;
    let entries = Dir::read_from(&directory)?;
    let mut buf = [0u8; RECORD_CAP + 1];
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_bytes().iter().all(u8::is_ascii_digit) {
            continue;
        }
        match openat(&directory, name, READ | OFlags::DIRECTORY, Mode::empty()) {
            Ok(pid) => visit_pid(&pid, collector, &mut buf),
            Err(Errno::NOENT | Errno::SRCH) => continue,
            Err(_) => collector.population_incomplete = true,
        }
    }
    Ok(())
}

fn visit_pid(pid: &OwnedFd, collector: &mut Collector, scratch: &mut [u8]) {
    // Keep the directory pinned even if this PID exits and its number is reused.
    let mut name = [0u8; 1025];
    let comm = read_text(pid, "comm", &mut name);
    let status = read_text(pid, "status", scratch);
    // A name may contain arbitrary bytes. Only treat a vanished entry as
    // absent when the pinned directory also has no remaining status record.
    if matches!(comm, Err(Errno::NOENT | Errno::SRCH))
        && matches!(status, Err(Errno::NOENT | Errno::SRCH))
    {
        return;
    }
    collector.evidence_incomplete |= comm.is_err() || status.is_err();
    let (rss_kib, swap_kib) = status.map(memory_fields).unwrap_or_default();
    let group = read_text(pid, "cgroup", scratch).ok().and_then(membership);
    let mut row = ProcessObservation {
        managed: group.is_some_and(|path| Path::new(path).starts_with(WORKLOADS)),
        rss_kib,
        swap_kib,
        ..ProcessObservation::default()
    };
    let Some(index) = collector.observe(&row, group.is_some()) else {
        return;
    };

    row.comm = sanitize_label(comm.unwrap_or("unknown").trim(), 64);
    row.cgroup = group
        .map(|value| sanitize_cgroup(value, 256))
        .unwrap_or_default();
    row.unit = row
        .cgroup
        .rsplit('/')
        .find(|part| {
            part.ends_with(".scope") || part.ends_with(".service") || part.ends_with(".slice")
        })
        .map_or_else(|| "unknown".into(), |part| sanitize_label(part, 128));
    row.cpu_ticks = read_text(pid, "stat", scratch).ok().and_then(cpu_ticks);
    if let Ok(io) = read_text(pid, "io", scratch) {
        row.read_bytes = field(io, "read_bytes", None);
        row.write_bytes = field(io, "write_bytes", None);
    }
    collector.retain(index, row);
}

fn read_text<'a>(pid: &OwnedFd, name: &str, buf: &'a mut [u8]) -> Result<&'a str, Errno> {
    let deadline = Instant::now() + RETRY_LIMIT;
    let fd = loop {
        match openat(pid, name, READ, Mode::empty()) {
            Err(Errno::INTR) if Instant::now() < deadline => continue,
            result => break result?,
        }
    };
    let mut used = 0;
    while used < buf.len() {
        match read(&fd, &mut buf[used..]) {
            Ok(0) => return std::str::from_utf8(&buf[..used]).map_err(|_| Errno::ILSEQ),
            Ok(size) => used += size,
            Err(Errno::INTR) if Instant::now() < deadline => continue,
            Err(error) => return Err(error),
        }
    }
    Err(Errno::OVERFLOW)
}

fn membership(text: &str) -> Option<&str> {
    let mut rows = text.lines().filter(|line| line.starts_with("0:"));
    let path = rows.next()?.strip_prefix("0::")?;
    if rows.next().is_some() || path.contains('\0') {
        return None;
    }
    // A process outside the caller's cgroup namespace has a leading
    // sequence of parent components. Keep the prefix as display data,
    // never resolve it or remove it when checking the managed hierarchy.
    let relative = path.strip_prefix('/')?;
    if !relative.is_empty()
        && relative
            .split('/')
            .skip_while(|part| *part == "..")
            .any(|part| matches!(part, "" | "." | ".."))
    {
        return None;
    }
    Some(path)
}

fn memory_fields(text: &str) -> (Option<u64>, Option<u64>) {
    (
        field(text, "VmRSS", Some("kB")),
        field(text, "VmSwap", Some("kB")),
    )
}

fn field(text: &str, key: &str, unit: Option<&str>) -> Option<u64> {
    let mut rows = text
        .lines()
        .filter_map(|line| line.strip_prefix(key)?.strip_prefix(':'));
    let mut fields = rows.next()?.split_whitespace();
    let value = fields.next()?.parse().ok()?;
    (fields.next() == unit && fields.next().is_none() && rows.next().is_none()).then_some(value)
}

fn cpu_ticks(stat: &str) -> Option<u64> {
    let mut fields = stat.rsplit_once(") ")?.1.split_whitespace();
    let user = fields.nth(11)?.parse::<u64>().ok()?;
    user.checked_add(fields.next()?.parse().ok()?)
}

#[cfg(test)]
mod tests;
