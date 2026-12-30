// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-wsl2d/src/memory_lock/vma_policy.rs
//! Pure `/proc/self/maps` parsing, VMA classification, and priority-capped lock
//! planning for isolated GPU cache workers.

const MIB: usize = 1024 * 1024;

/// Maximum bytes read from `/proc/self/maps` before failing closed (`2 MiB`).
pub(crate) const MAX_PROC_MAPS_BYTES: u64 = 2 * 1024 * 1024;

/// Upper canonical user-space address bound excluding upper-half kernel space
/// and `[vsyscall]` (`0xffff_ffff_ff60_0000`) while admitting Linux x86_64
/// 4-level/LA57 and ARM64 48/52-bit user addresses.
#[cfg(target_pointer_width = "64")]
pub(crate) const MAX_USER_VMA_END: usize = 0x8000_0000_0000_0000;
#[cfg(not(target_pointer_width = "64"))]
pub(crate) const MAX_USER_VMA_END: usize = usize::MAX;

pub(crate) const MAX_WORKER_HEAP_VMA_LOCK_BYTES: usize = 64 * MIB;
pub(crate) const MAX_WORKER_STACK_VMA_LOCK_BYTES: usize = 16 * MIB;
pub(crate) const MAX_WORKER_ANON_VMA_LOCK_BYTES: usize = 32 * MIB;
pub(crate) const MAX_WORKER_SELF_EXE_VMA_LOCK_BYTES: usize = 64 * MIB;
pub(crate) const MAX_WORKER_LIB_DATA_VMA_LOCK_BYTES: usize = 64 * MIB;
pub(crate) const MAX_WORKER_LIB_TEXT_VMA_LOCK_BYTES: usize = 64 * MIB;
pub(crate) const MAX_WORKER_TOTAL_LOCK_SPAN_BYTES: usize = 256 * MIB;
pub(crate) const MAX_WORKER_EAGER_FALLBACK_BYTES: usize = 96 * MIB;

/// Per-category and global virtual-span caps for targeted worker VMA locking.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WorkerVmaLockPolicy {
    pub(crate) max_heap_vma_bytes: usize,
    pub(crate) max_stack_vma_bytes: usize,
    pub(crate) max_anon_vma_bytes: usize,
    pub(crate) max_self_exe_vma_bytes: usize,
    pub(crate) max_lib_data_vma_bytes: usize,
    pub(crate) max_lib_text_vma_bytes: usize,
    pub(crate) max_total_span_bytes: usize,
}

impl Default for WorkerVmaLockPolicy {
    fn default() -> Self {
        Self {
            max_heap_vma_bytes: MAX_WORKER_HEAP_VMA_LOCK_BYTES,
            max_stack_vma_bytes: MAX_WORKER_STACK_VMA_LOCK_BYTES,
            max_anon_vma_bytes: MAX_WORKER_ANON_VMA_LOCK_BYTES,
            max_self_exe_vma_bytes: MAX_WORKER_SELF_EXE_VMA_LOCK_BYTES,
            max_lib_data_vma_bytes: MAX_WORKER_LIB_DATA_VMA_LOCK_BYTES,
            max_lib_text_vma_bytes: MAX_WORKER_LIB_TEXT_VMA_LOCK_BYTES,
            max_total_span_bytes: MAX_WORKER_TOTAL_LOCK_SPAN_BYTES,
        }
    }
}

/// Validated, page-aligned user-space VMA entry parsed from `/proc/self/maps`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProcMapsVma {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) read: bool,
    pub(crate) write: bool,
    pub(crate) exec: bool,
    pub(crate) private: bool,
    pub(crate) pathname: String,
}

impl ProcMapsVma {
    pub(crate) const fn len(&self) -> usize {
        self.end - self.start
    }
}

/// Priority tier assigned to an eligible worker VMA.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum VmaLockTier {
    CriticalHeapStack = 0,
    CriticalSelfExe = 1,
    CriticalAnonArena = 2,
    SecondaryLibData = 3,
    SecondaryLibText = 4,
}

impl VmaLockTier {
    pub(crate) const fn priority(self) -> u8 {
        self as u8
    }

    pub(crate) const fn is_critical(self) -> bool {
        matches!(
            self,
            Self::CriticalHeapStack | Self::CriticalSelfExe | Self::CriticalAnonArena
        )
    }
}

/// One VMA selected for `mlock2(MLOCK_ONFAULT)` (or critical-only `mlock` fallback).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PlannedVmaLock {
    pub(crate) start: usize,
    pub(crate) len: usize,
    pub(crate) tier: VmaLockTier,
}

/// Deterministic, budget-bounded lock plan computed from `/proc/self/maps`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WorkerVmaLockPlan {
    pub(crate) entries: Vec<PlannedVmaLock>,
    pub(crate) planned_span_bytes: usize,
    pub(crate) excluded_vmas: usize,
    pub(crate) budget_skipped_vmas: usize,
    pub(crate) budget_skipped_critical_vmas: usize,
}

fn next_ascii_ws_token(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find(|c: char| c.is_ascii_whitespace()) {
        Some(idx) => Some((&trimmed[..idx], &trimmed[idx..])),
        None => Some((trimmed, "")),
    }
}

/// Parses one `/proc/self/maps` line with strict address, alignment, and
/// permission validation while preserving spaces inside pathnames.
pub(crate) fn parse_proc_maps_line(line: &str, page_size: usize) -> Option<ProcMapsVma> {
    if page_size == 0 || !page_size.is_power_of_two() {
        return None;
    }
    let (range, rest) = next_ascii_ws_token(line)?;
    let (perms, rest) = next_ascii_ws_token(rest)?;
    let (_offset, rest) = next_ascii_ws_token(rest)?;
    let (_dev, rest) = next_ascii_ws_token(rest)?;
    let (_inode, rest) = next_ascii_ws_token(rest)?;
    let pathname = rest.trim().to_string();

    let (start_hex, end_hex) = range.split_once('-')?;
    let start = usize::from_str_radix(start_hex, 16).ok()?;
    let end = usize::from_str_radix(end_hex, 16).ok()?;
    let len = end.checked_sub(start)?;
    if start == 0 || len == 0 || end > MAX_USER_VMA_END {
        return None;
    }
    if start % page_size != 0 || len % page_size != 0 {
        return None;
    }

    let perm_bytes = perms.as_bytes();
    if perm_bytes.len() != 4 {
        return None;
    }
    let read = match perm_bytes[0] {
        b'r' => true,
        b'-' => false,
        _ => return None,
    };
    let write = match perm_bytes[1] {
        b'w' => true,
        b'-' => false,
        _ => return None,
    };
    let exec = match perm_bytes[2] {
        b'x' => true,
        b'-' => false,
        _ => return None,
    };
    let private = match perm_bytes[3] {
        b'p' => true,
        b's' => false,
        _ => return None,
    };

    Some(ProcMapsVma {
        start,
        end,
        read,
        write,
        exec,
        private,
        pathname,
    })
}

/// Parses all valid user-space VMA lines from a `/proc/self/maps` snapshot.
pub(crate) fn parse_proc_maps(contents: &str, page_size: usize) -> Vec<ProcMapsVma> {
    contents
        .lines()
        .filter_map(|line| parse_proc_maps_line(line, page_size))
        .collect()
}

fn strip_deleted_suffix(path: &str) -> &str {
    path.strip_suffix(" (deleted)").unwrap_or(path)
}

fn is_thread_stack_name(path: &str) -> bool {
    if path == "[stack]" {
        return true;
    }
    path.strip_prefix("[stack:")
        .and_then(|rest| rest.strip_suffix(']'))
        .is_some_and(|tid| !tid.is_empty() && tid.bytes().all(|b| b.is_ascii_digit()))
}

fn is_shared_object_path(normalized_path: &str) -> bool {
    if !normalized_path.starts_with('/') {
        return false;
    }
    normalized_path
        .rsplit('/')
        .next()
        .is_some_and(|base| base.ends_with(".so") || base.contains(".so."))
}

fn is_excluded_special_path(path: &str) -> bool {
    matches!(path, "[vvar]" | "[vdso]" | "[vsyscall]" | "[vvar_vclock]")
        || path.starts_with("/dev/")
        || path.starts_with("anon_inode:")
        || path.starts_with("/memfd:")
        || path.starts_with("memfd:")
}

/// Classifies one VMA according to the worker targeted-lock policy.
pub(crate) fn classify_vma(
    vma: &ProcMapsVma,
    self_exe: Option<&str>,
    policy: &WorkerVmaLockPolicy,
) -> Option<VmaLockTier> {
    if !vma.private || !(vma.read || vma.write || vma.exec) {
        return None;
    }
    let path = vma.pathname.as_str();
    if is_excluded_special_path(path) {
        return None;
    }
    let len = vma.len();
    if (path == "[heap]" && len <= policy.max_heap_vma_bytes)
        || (is_thread_stack_name(path) && len <= policy.max_stack_vma_bytes)
    {
        return Some(VmaLockTier::CriticalHeapStack);
    }

    let normalized_path = strip_deleted_suffix(path);
    let normalized_exe = self_exe
        .map(strip_deleted_suffix)
        .filter(|exe| !exe.is_empty());
    if normalized_exe.is_some_and(|exe| exe == normalized_path)
        && len <= policy.max_self_exe_vma_bytes
    {
        return Some(VmaLockTier::CriticalSelfExe);
    }

    if vma.write
        && (path.is_empty() || path.starts_with("[anon:"))
        && len <= policy.max_anon_vma_bytes
    {
        return Some(VmaLockTier::CriticalAnonArena);
    }

    if is_shared_object_path(normalized_path) {
        if (vma.write || (vma.read && !vma.exec)) && len <= policy.max_lib_data_vma_bytes {
            return Some(VmaLockTier::SecondaryLibData);
        }
        if vma.exec && len <= policy.max_lib_text_vma_bytes {
            return Some(VmaLockTier::SecondaryLibText);
        }
    }

    None
}

/// Builds a deterministic, priority-ordered, budget-capped lock plan.
pub(crate) fn plan_worker_vma_locks(
    vmas: &[ProcMapsVma],
    self_exe: Option<&str>,
    policy: &WorkerVmaLockPolicy,
) -> WorkerVmaLockPlan {
    let mut eligible = Vec::new();
    let mut excluded_vmas = 0usize;
    for vma in vmas {
        match classify_vma(vma, self_exe, policy) {
            Some(tier) => eligible.push(PlannedVmaLock {
                start: vma.start,
                len: vma.len(),
                tier,
            }),
            None => excluded_vmas += 1,
        }
    }

    eligible.sort_by_key(|entry| (entry.tier.priority(), entry.len, entry.start));

    let mut entries = Vec::with_capacity(eligible.len());
    let mut planned_span_bytes = 0usize;
    let mut budget_skipped_vmas = 0usize;
    let mut budget_skipped_critical_vmas = 0usize;

    for entry in eligible {
        match planned_span_bytes.checked_add(entry.len) {
            Some(next_total) if next_total <= policy.max_total_span_bytes => {
                planned_span_bytes = next_total;
                entries.push(entry);
            }
            _ => {
                budget_skipped_vmas += 1;
                if entry.tier.is_critical() {
                    budget_skipped_critical_vmas += 1;
                }
            }
        }
    }

    WorkerVmaLockPlan {
        entries,
        planned_span_bytes,
        excluded_vmas,
        budget_skipped_vmas,
        budget_skipped_critical_vmas,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    const PAGE: usize = 4096;

    #[test]
    fn parse_proc_maps_accepts_x86_arm64_la57_and_rejects_malformed_or_kernel_ranges() {
        let sample = "\
00400000-00402000 r-xp 00000000 08:01 100                                /usr/bin/ramsharedd
0000fffff0000000-0000fffff0020000 rw-p 00000000 00:00 0                  [stack]
00fe000000000000-00fe000000100000 rw-p 00000000 00:00 0
7f0000000000-7f0000004000 r--p 00000000 08:01 200                        /mnt/c/Program Files/amdxc64.so (deleted)
00000000-00001000 rw-p 00000000 00:00 0                                  [null-start]
00401000-00401000 rw-p 00000000 00:00 0
00400001-00402000 rw-p 00000000 00:00 0
00400000-00402001 rw-p 00000000 00:00 0
00400000-00402000 rwx? 00000000 00:00 0
00400000-00402000 rw- 00000000 00:00 0
00400000-00402000 z--p 00000000 00:00 0
00400000-00402000 r?xp 00000000 00:00 0
00400000-00402000 rw?p 00000000 00:00 0
00400000-00402000 rw-s 00000000 00:00 0                                  /dev/shm/x
bad-line
00400000-00402000
";
        let vmas = parse_proc_maps(sample, PAGE);
        assert_eq!(vmas.len(), 5);
        assert_eq!(vmas[0].pathname, "/usr/bin/ramsharedd");
        assert!(vmas[0].read && !vmas[0].write && vmas[0].exec && vmas[0].private);
        assert_eq!(vmas[1].start, 0x0000_ffff_f000_0000);
        assert_eq!(vmas[1].pathname, "[stack]");
        assert_eq!(vmas[2].start, 0x00fe_0000_0000_0000);
        assert_eq!(vmas[2].pathname, "");
        assert_eq!(
            vmas[3].pathname,
            "/mnt/c/Program Files/amdxc64.so (deleted)"
        );
        assert!(!vmas[4].private);

        let high_line = format!(
            "{:016x}-{:016x} --xp 00000000 00:00 0 [vsyscall]",
            MAX_USER_VMA_END,
            MAX_USER_VMA_END + PAGE
        );
        assert!(parse_proc_maps_line(&high_line, PAGE).is_none());
        assert!(parse_proc_maps_line("00400000-00402000 rw-p 00000000 00:00 0", 0).is_none());
        assert!(parse_proc_maps_line("00400000-00402000 rw-p 00000000 00:00 0", 3000).is_none());
    }

    #[test]
    fn classify_vma_separates_critical_secondary_deleted_and_excluded_mappings() {
        let policy = WorkerVmaLockPolicy::default();
        let exe = Some("/usr/local/bin/ramsharedd (deleted)");
        let mk = |len: usize, r: bool, w: bool, x: bool, p: bool, name: &str| ProcMapsVma {
            start: 0x1000_0000,
            end: 0x1000_0000 + len,
            read: r,
            write: w,
            exec: x,
            private: p,
            pathname: name.to_string(),
        };

        assert_eq!(
            classify_vma(
                &mk(5 * MIB, true, true, false, true, "[heap]"),
                exe,
                &policy
            ),
            Some(VmaLockTier::CriticalHeapStack)
        );
        assert_eq!(
            classify_vma(
                &mk(2 * MIB, true, true, false, true, "[stack:4321]"),
                exe,
                &policy
            ),
            Some(VmaLockTier::CriticalHeapStack)
        );
        assert_eq!(
            classify_vma(
                &mk(
                    6 * MIB,
                    true,
                    false,
                    true,
                    true,
                    "/usr/local/bin/ramsharedd (deleted)"
                ),
                exe,
                &policy
            ),
            Some(VmaLockTier::CriticalSelfExe)
        );
        assert_eq!(
            classify_vma(&mk(12 * MIB, true, true, false, true, ""), exe, &policy),
            Some(VmaLockTier::CriticalAnonArena)
        );
        assert_eq!(
            classify_vma(
                &mk(4 * MIB, true, true, false, true, "[anon:glibc_arena]"),
                exe,
                &policy
            ),
            Some(VmaLockTier::CriticalAnonArena)
        );
        // amdxc64.so 34.2 MiB r--p and 46.9 MiB r-xp covered under 64 MiB cap
        assert_eq!(
            classify_vma(
                &mk(
                    35 * MIB,
                    true,
                    false,
                    false,
                    true,
                    "/usr/lib/wsl/drivers/amdxc64.so"
                ),
                exe,
                &policy
            ),
            Some(VmaLockTier::SecondaryLibData)
        );
        assert_eq!(
            classify_vma(
                &mk(
                    47 * MIB,
                    true,
                    false,
                    true,
                    true,
                    "/usr/lib/wsl/drivers/amdxc64.so.1"
                ),
                exe,
                &policy
            ),
            Some(VmaLockTier::SecondaryLibText)
        );

        // Excluded cases: PROT_NONE, shared, /dev/*, special pseudo, oversized, non-.so in .so.dir, bad stack, empty exe
        assert_eq!(
            classify_vma(&mk(126 * MIB, false, false, false, true, ""), exe, &policy),
            None
        );
        assert_eq!(
            classify_vma(&mk(MIB, true, true, false, false, ""), exe, &policy),
            None
        );
        assert_eq!(
            classify_vma(&mk(MIB, true, true, false, true, "/dev/dxg"), exe, &policy),
            None
        );
        assert_eq!(
            classify_vma(&mk(PAGE, true, false, true, true, "[vdso]"), exe, &policy),
            None
        );
        assert_eq!(
            classify_vma(
                &mk(PAGE, true, true, false, true, "anon_inode:dmabuf"),
                exe,
                &policy
            ),
            None
        );
        assert_eq!(
            classify_vma(
                &mk(PAGE, true, true, false, true, "/memfd:gpu"),
                exe,
                &policy
            ),
            None
        );
        assert_eq!(
            classify_vma(&mk(64 * MIB, true, true, false, true, ""), exe, &policy),
            None
        );
        assert_eq!(
            classify_vma(&mk(4 * MIB, true, false, false, true, ""), exe, &policy),
            None
        );
        assert_eq!(
            classify_vma(
                &mk(MIB, true, true, false, true, "[stack:abc]"),
                exe,
                &policy
            ),
            None
        );
        assert_eq!(
            classify_vma(
                &mk(MIB, true, false, false, true, "/tmp/foo.so.dir/blob"),
                exe,
                &policy
            ),
            None
        );
        assert_eq!(
            classify_vma(
                &mk(MIB, true, false, true, true, "relative.so"),
                exe,
                &policy
            ),
            None
        );
        assert_eq!(
            classify_vma(
                &mk(MIB, true, false, true, true, ""),
                Some(" (deleted)"),
                &policy
            ),
            None
        );
    }

    #[test]
    fn plan_prioritizes_critical_vmas_and_tracks_budget_skipped_critical() {
        let mk = |start: usize, len: usize, r: bool, w: bool, x: bool, name: &str| ProcMapsVma {
            start,
            end: start + len,
            read: r,
            write: w,
            exec: x,
            private: true,
            pathname: name.to_string(),
        };
        let vmas = vec![
            mk(
                0x1000_0000,
                10 * MIB,
                true,
                false,
                true,
                "/usr/lib/amdxc64.so",
            ),
            mk(0x2000_0000, 8 * MIB, true, true, false, ""),
            mk(0x3000_0000, 2 * MIB, true, true, false, ""),
            mk(
                0x4000_0000,
                4 * MIB,
                true,
                false,
                true,
                "/opt/bin/ramsharedd",
            ),
            mk(0x5000_0000, 3 * MIB, true, true, false, "[heap]"),
            mk(0x6000_0000, 126 * MIB, false, false, false, ""),
        ];
        let policy = WorkerVmaLockPolicy {
            max_total_span_bytes: 12 * MIB,
            ..WorkerVmaLockPolicy::default()
        };
        let plan = plan_worker_vma_locks(&vmas, Some("/opt/bin/ramsharedd"), &policy);
        assert_eq!(plan.excluded_vmas, 1);
        // Priority order: [heap] (3M) -> self_exe (4M) -> small anon (2M) = 9M;
        // large anon (8M, critical!) and amdxc64.so (10M, secondary) exceed 12M budget.
        assert_eq!(plan.entries.len(), 3);
        assert_eq!(plan.entries[0].tier, VmaLockTier::CriticalHeapStack);
        assert_eq!(plan.entries[1].tier, VmaLockTier::CriticalSelfExe);
        assert_eq!(plan.entries[2].tier, VmaLockTier::CriticalAnonArena);
        assert_eq!(plan.entries[2].len, 2 * MIB);
        assert_eq!(plan.planned_span_bytes, 9 * MIB);
        assert_eq!(plan.budget_skipped_vmas, 2);
        assert_eq!(plan.budget_skipped_critical_vmas, 1);
        assert!(VmaLockTier::CriticalAnonArena.is_critical());
        assert!(!VmaLockTier::SecondaryLibText.is_critical());
    }
}
