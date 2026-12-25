// SPDX-License-Identifier: MIT
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/runtime/host_memory.rs
//! Bounded read-only pre-start Windows host memory observation (`contract requirement`).
//!
//! Extracted from `customer/install_fs.rs` so both installer admission and
//! cascade setup share one custody-checked observation owner. Supplies no GPU
//! placement or lifetime reservation.

use std::fmt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ramshared_block::platform::{PlatformKind, probe_platform};
use ramshared_tier::memory_headroom::{HostSample, MemorySample};

use crate::bounded_process::run_capture_command;

pub(crate) const WSL_HOST_MEM_REFRESH_MS: u64 = 2_000;
pub(crate) const WSL_HOST_MEM_FRESH_CAP_MS: u64 = 4_000;
pub(crate) const WSL_HOST_MEM_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const WSL_HOST_MEM_MAX_STDOUT: usize = 4096;

pub(crate) const POWERSHELL_BIN: &str =
    "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe";
const WSL_HOST_MEM_PS_CMD: &str = "$os=Get-CimInstance Win32_OperatingSystem;\
$p=Get-CimInstance Win32_PerfRawData_PerfOS_Memory;\
[pscustomobject]@{total_bytes=[uint64]$os.TotalVisibleMemorySize*1024;\
available_bytes=[uint64]$os.FreePhysicalMemory*1024;\
commit_total_bytes=[uint64]$p.CommittedBytes;\
commit_limit_bytes=[uint64]$p.CommitLimit}|ConvertTo-Json -Compress";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HostObservationError {
    UnsupportedPlatform,
    UnverifiableExecutable,
    DeadlineExceeded,
    ProbeFailed,
    MalformedSample,
}

impl fmt::Display for HostObservationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => {
                write!(f, "host memory observation unsupported on platform")
            }
            Self::UnverifiableExecutable => {
                write!(f, "host observation binary failed custody check")
            }
            Self::DeadlineExceeded => write!(f, "host memory observation deadline exceeded"),
            Self::ProbeFailed => write!(f, "host memory observation command failed"),
            Self::MalformedSample => write!(f, "host memory observation payload malformed"),
        }
    }
}

impl std::error::Error for HostObservationError {}

pub(crate) fn unix_time_ms() -> Option<u64> {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
}

/// Validates pinned Windows PowerShell executable ancestry (absolute, no `..`, regular non-symlink).
#[cfg(test)]
pub(crate) fn validate_executable_path(path: &Path) -> Result<(), HostObservationError> {
    validate_executable_path_against(path, Path::new(POWERSHELL_BIN))
}

pub(crate) fn validate_executable_path_against(
    path: &Path,
    expected: &Path,
) -> Result<(), HostObservationError> {
    if !path.is_absolute() || path != expected {
        return Err(HostObservationError::UnverifiableExecutable);
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|_| HostObservationError::UnverifiableExecutable)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(HostObservationError::UnverifiableExecutable);
    }
    Ok(())
}

/// Strictly parses bounded Windows host physical + commit memory JSON (`contract requirement`).
pub(crate) fn parse_windows_host_memory_json(
    bytes: &[u8],
    sampled_at_unix_ms: u64,
    now_unix_ms: u64,
) -> Option<HostSample> {
    if bytes.len() > WSL_HOST_MEM_MAX_STDOUT
        || sampled_at_unix_ms == 0
        || sampled_at_unix_ms > now_unix_ms
    {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let total_bytes = val.get("total_bytes")?.as_u64()?;
    let available_bytes = val.get("available_bytes")?.as_u64()?;
    let commit_total_bytes = val.get("commit_total_bytes")?.as_u64()?;
    let commit_limit_bytes = val.get("commit_limit_bytes")?.as_u64()?;
    if total_bytes == 0
        || available_bytes > total_bytes
        || commit_limit_bytes == 0
        || commit_total_bytes > commit_limit_bytes
    {
        return None;
    }
    Some(HostSample {
        physical: MemorySample {
            total_bytes,
            available_bytes,
            sampled_at_unix_ms,
        },
        commit_total_bytes,
        commit_limit_bytes,
    })
}

/// Runs at most one warm retry for a slow first probe inside one monotonic `deadline` (`contract requirement`).
#[cfg(test)]
pub(crate) fn observe_host_with(
    deadline: Instant,
    mut single_probe: impl FnMut(Duration) -> Result<(HostSample, Duration), HostObservationError>,
) -> Result<HostSample, HostObservationError> {
    observe_host_with_dyn(deadline, &mut single_probe)
}

fn observe_host_with_dyn(
    deadline: Instant,
    single_probe: &mut dyn FnMut(Duration) -> Result<(HostSample, Duration), HostObservationError>,
) -> Result<HostSample, HostObservationError> {
    let fresh_cap = Duration::from_millis(WSL_HOST_MEM_FRESH_CAP_MS);
    let mut attempt = 0u8;
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|rem| !rem.is_zero())
            .ok_or(HostObservationError::DeadlineExceeded)?;
        let (sample, elapsed) = single_probe(remaining)?;
        if elapsed < fresh_cap {
            return Ok(sample);
        }
        if attempt >= 1 {
            return Err(HostObservationError::DeadlineExceeded);
        }
        attempt += 1;
    }
}

fn run_single_windows_probe(
    timeout: Duration,
) -> Result<(HostSample, Duration), HostObservationError> {
    run_probe_at(
        Path::new(POWERSHELL_BIN),
        Path::new(POWERSHELL_BIN),
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            WSL_HOST_MEM_PS_CMD,
        ],
        timeout,
    )
}

pub(crate) fn run_probe_at(
    executable: &Path,
    expected: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<(HostSample, Duration), HostObservationError> {
    validate_executable_path_against(executable, expected)?;
    let started_wall = unix_time_ms().ok_or(HostObservationError::ProbeFailed)?;
    let started_mono = Instant::now();
    let mut cmd = Command::new(executable);
    #[cfg(target_os = "linux")]
    if executable == Path::new(POWERSHELL_BIN)
        && !ramshared_dxg::interop::bind_session_relay(&mut cmd)
    {
        return Err(HostObservationError::ProbeFailed);
    }
    cmd.args(args).stdin(std::process::Stdio::null());
    let out = run_capture_command(
        &mut cmd,
        "wsl2 pre-start host memory probe",
        timeout,
        WSL_HOST_MEM_MAX_STDOUT,
        |_| {},
    )
    .map_err(|_| HostObservationError::ProbeFailed)?;
    let now_wall = unix_time_ms().ok_or(HostObservationError::ProbeFailed)?;
    let sample = parse_windows_host_memory_json(&out.stdout, started_wall, now_wall)
        .ok_or(HostObservationError::MalformedSample)?;
    Ok((sample, started_mono.elapsed()))
}

pub(crate) fn observe_host_for_platform(
    platform: Option<PlatformKind>,
    deadline: Instant,
    single_probe: fn(Duration) -> Result<(HostSample, Duration), HostObservationError>,
) -> Result<HostSample, HostObservationError> {
    if platform != Some(PlatformKind::Wsl2) {
        return Err(HostObservationError::UnsupportedPlatform);
    }
    observe_host_with_dyn(deadline, &mut |rem| single_probe(rem))
}

/// Bounded pre-start host observation for WSL2 (`contract requirement`). Refuses unsupported platforms.
pub(crate) fn observe_host(deadline: Instant) -> Result<HostSample, HostObservationError> {
    observe_host_for_platform(
        probe_platform().platform,
        deadline,
        run_single_windows_probe,
    )
}
