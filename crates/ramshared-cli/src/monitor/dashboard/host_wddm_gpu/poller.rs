// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/dashboard/host_wddm_gpu/poller.rs
//! Non-blocking read-only Windows WDDM background poller owned by interactive
//! `ramshared top` on WSL2.
//!
//! Strictly read-only: never opens D3D12, never allocates VRAM, detaches stdin
//! (`Stdio::null()`), bounds stdout (`256 KiB`), enforces finite timeouts, and
//! immediately terminates any in-flight child on `Drop` so `ramshared top`
//! exits cleanly without lag or orphaned processes.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::super::gpu_status::DetectedGpuSummary;
use super::{
    HostDxgiIdentity, HostGpuHardwareIds, HostWddmGpuSample, MAX_HOST_WDDM_BYTES,
    parse_host_dxgi_identity, parse_host_wddm_gpu_lines,
};

const POLL_CADENCE: Duration = Duration::from_secs(3);
const PROBE_TIMEOUT: Duration = Duration::from_secs(6);
const DXGI_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_DXGI_RESOLVE_ATTEMPTS: u32 = 3;

/// Non-blocking background host WDDM GPU observer owned by interactive `ramshared top`.
pub(in crate::monitor) struct HostWddmGpuPoller {
    latest: Arc<Mutex<Option<HostWddmGpuSample>>>,
    stop: Arc<AtomicBool>,
    active_child: Arc<Mutex<Option<Child>>>,
    worker: Option<JoinHandle<()>>,
}

impl HostWddmGpuPoller {
    /// Starts a read-only background poller on Linux/WSL2 when a hardware GPU is detected.
    pub(in crate::monitor) fn start_if_applicable(
        detected: Option<&DetectedGpuSummary>,
    ) -> Option<Self> {
        let detected = detected?;
        if detected.dedicated_bytes == 0 {
            return None;
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
        #[cfg(target_os = "linux")]
        {
            if !std::path::Path::new("/dev/dxg").exists() {
                return None;
            }
            let latest = Arc::new(Mutex::new(None));
            let stop = Arc::new(AtomicBool::new(false));
            let active_child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));

            let latest_bg = Arc::clone(&latest);
            let stop_bg = Arc::clone(&stop);
            let child_bg = Arc::clone(&active_child);
            let target_bytes = detected.dedicated_bytes;
            let target_name = detected.raw_name.clone();

            let worker = std::thread::Builder::new()
                .name("ramshared-top-wddm".into())
                .spawn(move || {
                    poll_loop(&stop_bg, &latest_bg, &child_bg, target_bytes, &target_name);
                })
                .ok()?;
            Some(Self {
                latest,
                stop,
                active_child,
                worker: Some(worker),
            })
        }
    }

    /// Instant non-blocking read of the most recent fresh host WDDM sample.
    pub(in crate::monitor) fn latest_fresh(&self) -> Option<HostWddmGpuSample> {
        let guard = self.latest.try_lock().ok()?;
        let sample = guard.as_ref()?;
        sample.is_fresh_at(Instant::now()).then(|| sample.clone())
    }
}

impl Drop for HostWddmGpuPoller {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(mut slot) = self.active_child.lock()
            && let Some(mut child) = slot.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(target_os = "linux")]
fn poll_loop(
    stop: &AtomicBool,
    latest: &Mutex<Option<HostWddmGpuSample>>,
    active_child: &Mutex<Option<Child>>,
    dedicated_bytes: u64,
    adapter_name: &str,
) {
    let mut identity = None;
    for attempt in 0..MAX_DXGI_RESOLVE_ATTEMPTS {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        if let Some(found) = resolve_dxgi_windows(stop, active_child, dedicated_bytes, adapter_name)
        {
            identity = Some(found);
            break;
        }
        if attempt + 1 < MAX_DXGI_RESOLVE_ATTEMPTS {
            let wake = Instant::now() + POLL_CADENCE;
            while !stop.load(Ordering::SeqCst) && Instant::now() < wake {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    let Some(identity) = identity else {
        return;
    };
    while !stop.load(Ordering::SeqCst) {
        if let Some(sample) = query_wddm_once(
            stop,
            active_child,
            &identity.luid_token,
            identity.hardware_ids,
        ) && let Ok(mut guard) = latest.lock()
        {
            *guard = Some(sample);
        }
        let wake = Instant::now() + POLL_CADENCE;
        while !stop.load(Ordering::SeqCst) && Instant::now() < wake {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[cfg(target_os = "linux")]
fn windows_powershell_program() -> &'static str {
    const ABS: &str = "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe";
    if std::path::Path::new(ABS).is_file() {
        ABS
    } else {
        "powershell.exe"
    }
}

#[cfg(target_os = "linux")]
fn run_cancellable_powershell(
    stop: &AtomicBool,
    active_child: &Mutex<Option<Child>>,
    ps_cmd: &str,
    timeout: Duration,
) -> Option<Vec<u8>> {
    if stop.load(Ordering::SeqCst) {
        return None;
    }
    let child = Command::new(windows_powershell_program())
        .args(["-NoProfile", "-NonInteractive", "-Command", ps_cmd])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    {
        let mut slot = active_child.lock().ok()?;
        if stop.load(Ordering::SeqCst) {
            let mut c = child;
            let _ = c.kill();
            let _ = c.wait();
            return None;
        }
        *slot = Some(child);
    }

    let deadline = Instant::now() + timeout;
    loop {
        if stop.load(Ordering::SeqCst) {
            if let Ok(mut slot) = active_child.lock()
                && let Some(mut c) = slot.take()
            {
                let _ = c.kill();
                let _ = c.wait();
            }
            return None;
        }
        let mut slot = active_child.lock().ok()?;
        let child = slot.as_mut()?;
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut done = slot.take()?;
                drop(slot);
                if !status.success() {
                    return None;
                }
                let mut buf = Vec::new();
                if let Some(stdout) = done.stdout.take() {
                    stdout
                        .take((MAX_HOST_WDDM_BYTES as u64) + 1)
                        .read_to_end(&mut buf)
                        .ok()?;
                }
                return Some(buf);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    if let Some(mut c) = slot.take() {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                    return None;
                }
                drop(slot);
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                if let Some(mut c) = slot.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                return None;
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn resolve_dxgi_windows(
    stop: &AtomicBool,
    active_child: &Mutex<Option<Child>>,
    dedicated_bytes: u64,
    adapter_name: &str,
) -> Option<HostDxgiIdentity> {
    let ps_cmd = r#"
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class RamSharedTopDxgi {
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
                        string clean = (d.Description ?? "").Replace("|", " ").Trim();
                        Console.WriteLine(string.Format("{0}|0x{1:x8}|0x{2:x8}|{3}|0x{4:x4}|0x{5:x4}|0x{6:x8}|0x{7:x2}",
                            clean, (uint)d.AdapterLuidHigh, d.AdapterLuidLow, d.DedicatedVideoMemory,
                            d.VendorId, d.DeviceId, d.SubSysId, d.Revision));
                    }
                } finally { ((RelDel)Marshal.GetDelegateForFunctionPointer(Fn(a, 2), typeof(RelDel)))(a); }
            }
        } finally { ((RelDel)Marshal.GetDelegateForFunctionPointer(Fn(f, 2), typeof(RelDel)))(f); }
    }
}
"@
[RamSharedTopDxgi]::Dump()
"#;
    let raw = run_cancellable_powershell(stop, active_child, ps_cmd, DXGI_TIMEOUT)?;
    parse_host_dxgi_identity(&raw, dedicated_bytes, adapter_name)
}

#[cfg(target_os = "linux")]
fn query_wddm_once(
    stop: &AtomicBool,
    active_child: &Mutex<Option<Child>>,
    luid_token: &str,
    hardware_ids: Option<HostGpuHardwareIds>,
) -> Option<HostWddmGpuSample> {
    let ps_cmd = format!(
        "(Get-Counter '\\GPU Adapter Memory(*{luid_token}*)\\Dedicated Usage','\\GPU Adapter Memory(*{luid_token}*)\\Shared Usage','\\GPU Engine(*{luid_token}*)\\Utilization Percentage' -ErrorAction Stop).CounterSamples | ForEach-Object {{ ($_.Path + '|' + ([double]$_.CookedValue).ToString('R', [System.Globalization.CultureInfo]::InvariantCulture)) }}"
    );
    let raw = run_cancellable_powershell(stop, active_child, &ps_cmd, PROBE_TIMEOUT)?;
    let mut sample = parse_host_wddm_gpu_lines(&raw, luid_token, Instant::now())?;
    sample.hardware_ids = hardware_ids;
    Some(sample)
}
