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

fn windows_powershell_program() -> &'static str {
    const ABS: &str = "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe";
    if std::path::Path::new(ABS).is_file() {
        ABS
    } else {
        "powershell.exe"
    }
}

/// Bounded read-only Windows DXGI query mapping a WSL2 guest `DxcoreHardwareId`
/// + `dedicated_total_bytes` 5-tuple to the exact unique Windows host WDDM LUID.
pub fn resolve_windows_host_luid(
    hw_id: DxcoreHardwareId,
    dedicated_total_bytes: u64,
    timeout: Duration,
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
    let buf = run_bounded_command(
        windows_powershell_program(),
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
    if luid.high == 0 && luid.low == 0 {
        return Err(DeviceError::InvalidRange);
    }
    let ps_cmd = "(Get-Counter '\\GPU Adapter Memory(*)\\Dedicated Usage','\\GPU Adapter Memory(*)\\Shared Usage' -ErrorAction Stop).CounterSamples | ForEach-Object { ($_.Path + '|' + ([uint64][Math]::Round($_.CookedValue)).ToString([System.Globalization.CultureInfo]::InvariantCulture)) }";
    let buf = run_bounded_command(
        windows_powershell_program(),
        &["-NoProfile", "-NonInteractive", "-Command", ps_cmd],
        timeout,
        "wddm_counter_query_failed",
    )?;
    parse_wddm_counter_lines(&buf, luid, Instant::now())
}

pub(crate) fn run_bounded_command(
    program: &str,
    args: &[&str],
    timeout: Duration,
    tag: &'static str,
) -> Result<Vec<u8>, DeviceError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| DeviceError::Unavailable("powershell_unavailable"))?;

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(DeviceError::Unavailable(tag));
                }
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(DeviceError::DeadlineExceeded);
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(DeviceError::Unavailable(tag));
            }
        }
    }

    let mut buf = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        stdout
            .take((MAX_WDDM_PROBE_BYTES as u64) + 1)
            .read_to_end(&mut buf)
            .map_err(|_| DeviceError::Unavailable(tag))?;
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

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
            run_bounded_command("/bin/sleep", &["2"], Duration::from_millis(30), "slow"),
            Err(DeviceError::DeadlineExceeded)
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
