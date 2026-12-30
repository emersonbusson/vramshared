// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/d3d12/host_placement/win_probe.rs
//! Bounded read-only Windows host WDDM and DXGI interop probes (WSL2).
//!
//! Always detaches stdin (`Stdio::null()`), enforces wall timeouts, bounds
//! stdout to [`MAX_WDDM_PROBE_BYTES`], and formats `[uint64]` values invariant
//! to Windows locale.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{
    MAX_WDDM_PROBE_BYTES, WddmSegmentSample, parse_wddm_counter_lines,
    resolve_host_luid_from_dxgi_lines,
};
use crate::AdapterLuid;
use crate::d3d12::DeviceError;
use crate::d3d12::com_abi::DxcoreHardwareId;

const POWERSHELL: &str = "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe";

static WINDOWS_OWNER: std::sync::Mutex<()> = std::sync::Mutex::new(());
type Query = fn(&str, &[&str], Duration, &'static str) -> Result<Vec<u8>, DeviceError>;

/// Bounded read-only Windows DXGI query mapping a WSL2 guest `DxcoreHardwareId`
/// + `dedicated_total_bytes` 5-tuple to the exact unique Windows host WDDM LUID.
pub fn resolve_windows_host_luid(
    hw_id: DxcoreHardwareId,
    dedicated_total_bytes: u64,
    timeout: Duration,
) -> Result<AdapterLuid, DeviceError> {
    resolve_with(hw_id, dedicated_total_bytes, timeout, run_bounded_command)
}

fn resolve_with(
    hw_id: DxcoreHardwareId,
    dedicated_total_bytes: u64,
    timeout: Duration,
    query: Query,
) -> Result<AdapterLuid, DeviceError> {
    if (hw_id.vendor_id == 0 && hw_id.device_id == 0) || dedicated_total_bytes == 0 {
        return Err(DeviceError::InvalidRange);
    }
    let ps_cmd = r#"
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class RamSharedDxgiMap {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct DXGI_ADAPTER_DESC1 {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Description;
        public uint VendorId; public uint DeviceId; public uint SubSysId; public uint Revision;
        public UIntPtr DedicatedVideoMemory; public UIntPtr DedicatedSystemMemory; public UIntPtr SharedSystemMemory;
        public uint AdapterLuidLow; public int AdapterLuidHigh; public uint Flags;
    }
    [DllImport("dxgi.dll")] private static extern int CreateDXGIFactory1(ref Guid riid, out IntPtr ppFactory);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int EnumDel(IntPtr f, uint i, out IntPtr a);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate uint RelDel(IntPtr o);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] private delegate int DescDel(IntPtr a, out DXGI_ADAPTER_DESC1 d);
    private static IntPtr Fn(IntPtr p, int idx) { return Marshal.ReadIntPtr(Marshal.ReadIntPtr(p), idx * IntPtr.Size); }
    public static void Dump() {
        Guid g = new Guid("770aae78-f26f-4dba-a829-253c83d1b387");
        IntPtr f; if (CreateDXGIFactory1(ref g, out f) != 0) return;
        try {
            var en = (EnumDel)Marshal.GetDelegateForFunctionPointer(Fn(f, 12), typeof(EnumDel));
            for (uint i = 0; i < 8; i++) {
                IntPtr a; if (en(f, i, out a) != 0) break;
                try {
                    var gd = (DescDel)Marshal.GetDelegateForFunctionPointer(Fn(a, 10), typeof(DescDel));
                    DXGI_ADAPTER_DESC1 d;
                    if (gd(a, out d) == 0) {
                        Console.WriteLine(string.Format("0x{0:x4}|0x{1:x4}|0x{2:x8}|0x{3:x2}|0x{4:x8}|0x{5:x8}|{6}",
                            d.VendorId, d.DeviceId, d.SubSysId, d.Revision, (uint)d.AdapterLuidHigh, d.AdapterLuidLow, d.DedicatedVideoMemory));
                    }
                } finally { ((RelDel)Marshal.GetDelegateForFunctionPointer(Fn(a, 2), typeof(RelDel)))(a); }
            }
        } finally { ((RelDel)Marshal.GetDelegateForFunctionPointer(Fn(f, 2), typeof(RelDel)))(f); }
    }
}
"@
[RamSharedDxgiMap]::Dump()
"#;
    let buf = query(
        POWERSHELL,
        &["-NoProfile", "-NonInteractive", "-Command", ps_cmd],
        timeout,
        "dxgi_map",
    )?;
    resolve_host_luid_from_dxgi_lines(&buf, hw_id, dedicated_total_bytes)
}

/// Bounded read-only Windows WDDM host segment observer (WSL2 interop).
pub fn observe_wddm_segment_windows(
    luid: AdapterLuid,
    timeout: Duration,
) -> Result<WddmSegmentSample, DeviceError> {
    observe_with(luid, timeout, run_bounded_command)
}

fn observe_with(
    luid: AdapterLuid,
    timeout: Duration,
    query: Query,
) -> Result<WddmSegmentSample, DeviceError> {
    if luid.high == 0 && luid.low == 0 {
        return Err(DeviceError::InvalidRange);
    }
    let started = Instant::now();
    let ps_cmd = "(Get-Counter '\\GPU Adapter Memory(*)\\Dedicated Usage','\\GPU Adapter Memory(*)\\Shared Usage' -ErrorAction Stop).CounterSamples | ForEach-Object { ($_.Path + '|' + ([uint64][Math]::Round($_.CookedValue)).ToString([System.Globalization.CultureInfo]::InvariantCulture)) }";
    let buf = query(
        POWERSHELL,
        &["-NoProfile", "-NonInteractive", "-Command", ps_cmd],
        timeout,
        "wddm_counter_query_failed",
    )?;
    parse_wddm_counter_lines(&buf, luid, started)
}

pub(crate) fn run_bounded_command(
    program: &str,
    args: &[&str],
    timeout: Duration,
    tag: &'static str,
) -> Result<Vec<u8>, DeviceError> {
    let expired = DeviceError::Unavailable(match tag {
        "dxgi_map" => "dxgi_map_timeout",
        _ => "wddm_counter_query_timeout",
    });
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or(DeviceError::InvalidRange)?;
    let windows = program == POWERSHELL;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    // A stalled interop syscall must not hold up the GPU worker. Keep
    // ownership in this thread through cleanup, even after caller timeout.
    std::thread::Builder::new()
        .name("wddm-query".into())
        .spawn(move || {
            let result = capture(command, windows, deadline, tag);
            let _ = tx.send(result);
        })
        .map_err(|_| DeviceError::Unavailable(tag))?;
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Some(result)) if Instant::now() < deadline => result,
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(DeviceError::Unavailable(tag)),
        _ => Err(expired),
    }
}

fn capture(
    mut command: Command,
    windows: bool,
    deadline: Instant,
    tag: &'static str,
) -> Option<Result<Vec<u8>, DeviceError>> {
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    let _owner = if windows {
        let Ok(owner) = WINDOWS_OWNER.try_lock() else {
            return Some(Err(DeviceError::Unavailable("wddm_probe_busy")));
        };
        #[cfg(target_os = "linux")]
        if !crate::interop::bind_session_relay(&mut command) {
            return Some(Err(DeviceError::Unavailable(
                "wsl_session_relay_unavailable",
            )));
        }
        Some(owner)
    } else {
        None
    };
    if Instant::now() >= deadline {
        return None;
    }
    let Ok(mut child) = command.spawn() else {
        return Some(Err(DeviceError::Unavailable("powershell_unavailable")));
    };
    let result = (|| {
        let mut pipe = child.stdout.take()?;
        let flags = fcntl_getfl(&pipe).ok()?;
        fcntl_setfl(&pipe, flags | OFlags::NONBLOCK).ok()?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        while Instant::now() < deadline {
            match pipe.read(&mut chunk) {
                Ok(0) => {
                    if let Some(status) = child.try_wait().ok()? {
                        return Some(if status.success() {
                            Ok(buf)
                        } else {
                            Err(DeviceError::Unavailable(tag))
                        });
                    }
                }
                Ok(n) => {
                    if buf.len() + n > MAX_WDDM_PROBE_BYTES {
                        return Some(Err(DeviceError::Unavailable("wddm_output_too_large")));
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return Some(Err(DeviceError::Unavailable(tag))),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    })();
    if !matches!(result, Some(Ok(_))) {
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn manufactured_mapping_and_counters_share_one_exact_adapter() {
        fn fixture(
            program: &str,
            args: &[&str],
            timeout: Duration,
            tag: &'static str,
        ) -> Result<Vec<u8>, DeviceError> {
            assert_eq!(program, POWERSHELL);
            assert_eq!(&args[..3], &["-NoProfile", "-NonInteractive", "-Command"]);
            assert_eq!(timeout, Duration::from_secs(2));
            if tag == "dxgi_map" {
                assert!(args[3].contains("CreateDXGIFactory1"));
                Ok(b"0x1002|0x1638|0x0|0xc9|0x0|0x110a0|2130460672\n".to_vec())
            } else {
                assert_eq!(tag, "wddm_counter_query_failed");
                assert!(args[3].contains("Dedicated Usage") && args[3].contains("Shared Usage"));
                Ok(b"\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\dedicated usage|456\n\\gpu adapter memory(luid_0x00000000_0x000110a0_phys_0)\\shared usage|123\n".to_vec())
            }
        }
        let timeout = Duration::from_secs(2);
        let hw = DxcoreHardwareId {
            vendor_id: 0x1002,
            device_id: 0x1638,
            sub_sys_id: 0,
            revision: 0xc9,
        };
        let luid = resolve_with(hw, 2_130_460_672, timeout, fixture).unwrap();
        let sample = observe_with(luid, timeout, fixture).unwrap();
        assert_eq!(sample.dedicated_usage_bytes, 456);
        assert_eq!(sample.shared_usage_bytes, 123);
        let owner = WINDOWS_OWNER.lock().unwrap();
        assert_eq!(
            capture(
                Command::new("/bin/false"),
                true,
                Instant::now() + timeout,
                "busy"
            ),
            Some(Err(DeviceError::Unavailable("wddm_probe_busy")))
        );
        drop(owner);
        // Check relay metadata only. The expired deadline forbids spawning.
        assert!(matches!(
            capture(Command::new("/bin/false"), true, Instant::now(), "expired"),
            None | Some(Err(DeviceError::Unavailable(
                "wsl_session_relay_unavailable"
            )))
        ));
        assert_eq!(
            capture(Command::new("/bin/false"), false, Instant::now(), "expired"),
            None
        );
    }

    #[test]
    fn capture_drains_to_the_exact_limit_and_bounds_inherited_stdout() {
        let run = |n: usize| {
            run_bounded_command(
                "/usr/bin/head",
                &["-c", &n.to_string(), "/dev/zero"],
                Duration::from_secs(3),
                "head",
            )
        };
        assert_eq!(
            run(MAX_WDDM_PROBE_BYTES).unwrap().len(),
            MAX_WDDM_PROBE_BYTES
        );
        assert_eq!(
            run(MAX_WDDM_PROBE_BYTES + 1),
            Err(DeviceError::Unavailable("wddm_output_too_large"))
        );
        let start = Instant::now();
        assert_eq!(
            run_bounded_command(
                "/bin/sh",
                &["-c", "/bin/sleep 1 & exit 0"],
                Duration::from_millis(100),
                "dxgi_map"
            ),
            Err(DeviceError::Unavailable("dxgi_map_timeout"))
        );
        assert!(start.elapsed() < Duration::from_millis(800));
        assert_eq!(
            run_bounded_command("/bin/true", &[], Duration::MAX, "overflow"),
            Err(DeviceError::InvalidRange)
        );
    }

    #[test]
    fn bounded_command_handles_success_failure_timeout_and_missing_binary() {
        let out = run_bounded_command("/bin/echo", &["ok"], Duration::from_secs(2), "echo")
            .expect("echo succeeds");
        assert_eq!(out, b"ok\n");
        assert_eq!(
            run_bounded_command("/bin/false", &[], Duration::from_secs(2), "fail_tag"),
            Err(DeviceError::Unavailable("fail_tag"))
        );
        assert_eq!(
            run_bounded_command(
                "/nonexistent/ramshared_probe_bin",
                &[],
                Duration::from_secs(1),
                "missing"
            ),
            Err(DeviceError::Unavailable("powershell_unavailable"))
        );
        assert_eq!(
            run_bounded_command("/bin/sleep", &["2"], Duration::from_millis(30), "dxgi_map"),
            Err(DeviceError::Unavailable("dxgi_map_timeout"))
        );
        assert_eq!(
            run_bounded_command(
                "/bin/sleep",
                &["2"],
                Duration::from_millis(30),
                "wddm_counter_query_failed"
            ),
            Err(DeviceError::Unavailable("wddm_counter_query_timeout"))
        );
        assert_eq!(
            observe_wddm_segment_windows(AdapterLuid { low: 0, high: 0 }, Duration::from_secs(1)),
            Err(DeviceError::InvalidRange)
        );
        assert_eq!(
            resolve_windows_host_luid(DxcoreHardwareId::default(), 1024, Duration::from_secs(1)),
            Err(DeviceError::InvalidRange)
        );
    }
}
