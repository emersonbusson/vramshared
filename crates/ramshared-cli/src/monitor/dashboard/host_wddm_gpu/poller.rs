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
//! requests cancellation on drop. The worker owns reaping even when
//! Windows interop stalls beyond the dashboard shutdown budget.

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
const POLL_WAKE_STEP: Duration = Duration::from_millis(50);
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const DXGI_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_DXGI_RESOLVE_ATTEMPTS: u32 = 3;

#[cfg(target_os = "linux")]
const DXGI_ENUM_POWERSHELL_SCRIPT: &str = r#"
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
        #[cfg(not(target_os = "linux"))]
        {
            let _ = detected;
            None
        }
        #[cfg(target_os = "linux")]
        {
            Self::start_with_runner(
                detected,
                std::path::Path::new("/dev/dxg").exists(),
                |stop_bg, latest_bg, child_bg, target_bytes, target_name| {
                    poll_loop(stop_bg, latest_bg, child_bg, target_bytes, target_name);
                },
            )
        }
    }

    #[cfg(target_os = "linux")]
    fn start_with_runner(
        detected: Option<&DetectedGpuSummary>,
        dxg_present: bool,
        runner: impl FnOnce(
            &AtomicBool,
            &Mutex<Option<HostWddmGpuSample>>,
            &Mutex<Option<Child>>,
            u64,
            &str,
        ) + Send
        + 'static,
    ) -> Option<Self> {
        let detected = detected?;
        if detected.dedicated_bytes == 0 || !dxg_present {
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
                runner(&stop_bg, &latest_bg, &child_bg, target_bytes, &target_name);
            })
            .ok()?;
        Some(Self {
            latest,
            stop,
            active_child,
            worker: Some(worker),
        })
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
        // WSL may stall inside spawn while holding the slot. Never block the
        // terminal on that lock, a child wait, or a stalled worker.
        if let Ok(mut slot) = self.active_child.try_lock()
            && let Some(child) = slot.as_mut()
        {
            let _ = child.kill();
        }
        if let Some(handle) = self.worker.take() {
            let start = Instant::now();
            while !handle.is_finished() {
                if start.elapsed() >= Duration::from_millis(150) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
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
    poll_loop_with(
        stop,
        latest,
        POLL_CADENCE,
        POLL_WAKE_STEP,
        || resolve_dxgi_windows(stop, active_child, dedicated_bytes, adapter_name),
        |luid, hw_ids| query_wddm_once(stop, active_child, luid, hw_ids),
    );
}

#[cfg(target_os = "linux")]
fn poll_loop_with(
    stop: &AtomicBool,
    latest: &Mutex<Option<HostWddmGpuSample>>,
    cadence: Duration,
    sleep_step: Duration,
    mut resolve_dxgi: impl FnMut() -> Option<HostDxgiIdentity>,
    mut query_wddm: impl FnMut(&str, Option<HostGpuHardwareIds>) -> Option<HostWddmGpuSample>,
) {
    let mut identity = None;
    for attempt in 0..MAX_DXGI_RESOLVE_ATTEMPTS {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        if let Some(found) = resolve_dxgi() {
            identity = Some(found);
            break;
        }
        if attempt + 1 < MAX_DXGI_RESOLVE_ATTEMPTS {
            let wake = Instant::now() + cadence;
            while !stop.load(Ordering::SeqCst) && Instant::now() < wake {
                std::thread::sleep(sleep_step);
            }
        }
    }
    let Some(identity) = identity else {
        return;
    };
    while !stop.load(Ordering::SeqCst) {
        if let Some(mut sample) = query_wddm(&identity.luid_token, identity.hardware_ids)
            && let Ok(mut guard) = latest.lock()
        {
            if let Some(previous) = guard.as_ref() {
                sample.inherit_charts(previous);
            }
            *guard = Some(sample);
        }
        let wake = Instant::now() + cadence;
        while !stop.load(Ordering::SeqCst) && Instant::now() < wake {
            std::thread::sleep(sleep_step);
        }
    }
}

#[cfg(target_os = "linux")]
fn run_cancellable_powershell(
    stop: &AtomicBool,
    active_child: &Mutex<Option<Child>>,
    ps_cmd: &str,
    timeout: Duration,
) -> Option<Vec<u8>> {
    let mut command = Command::new(crate::runtime::host_memory::POWERSHELL_BIN);
    if !ramshared_dxg::interop::bind_session_relay(&mut command) {
        return None;
    }
    command.args(["-NoProfile", "-NonInteractive", "-Command", ps_cmd]);
    capture(stop, active_child, &mut command, timeout)
}

#[cfg(target_os = "linux")]
fn capture(
    stop: &AtomicBool,
    active_child: &Mutex<Option<Child>>,
    command: &mut Command,
    timeout: Duration,
) -> Option<Vec<u8>> {
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    let deadline = Instant::now().checked_add(timeout)?;
    let mut output = Vec::new();
    {
        let mut slot = active_child.lock().ok()?;
        if stop.load(Ordering::SeqCst) || slot.is_some() {
            return None;
        }
        *slot = Some(
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()?,
        );
    }
    // Drain while the child is running. A large response can exceed pipe capacity.
    let result = (|| {
        let mut pipe = active_child.lock().ok()?.as_mut()?.stdout.take()?;
        fcntl_setfl(&pipe, fcntl_getfl(&pipe).ok()? | OFlags::NONBLOCK).ok()?;
        let mut buf = [0u8; 8192];
        while !stop.load(Ordering::SeqCst) && Instant::now() < deadline {
            match pipe.read(&mut buf) {
                Ok(0) => {
                    if let Some(status) = active_child.lock().ok()?.as_mut()?.try_wait().ok()? {
                        return status.success().then_some(output);
                    }
                }
                Ok(n) => {
                    if output.len() + n > MAX_HOST_WDDM_BYTES {
                        return None;
                    }
                    output.extend_from_slice(&buf[..n]);
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        None
    })();
    if let Some(mut child) = active_child.lock().ok()?.take() {
        if result.is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
    }
    result
}

#[cfg(target_os = "linux")]
fn resolve_dxgi_windows(
    stop: &AtomicBool,
    active_child: &Mutex<Option<Child>>,
    dedicated_bytes: u64,
    adapter_name: &str,
) -> Option<HostDxgiIdentity> {
    let raw = run_cancellable_powershell(
        stop,
        active_child,
        DXGI_ENUM_POWERSHELL_SCRIPT,
        DXGI_TIMEOUT,
    )?;
    parse_host_dxgi_identity(&raw, dedicated_bytes, adapter_name)
}

#[cfg(target_os = "linux")]
fn format_wddm_counter_script(luid_token: &str) -> String {
    format!(
        "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); $s = (Get-Counter '\\GPU Adapter Memory(*{luid_token}*)\\Dedicated Usage','\\GPU Adapter Memory(*{luid_token}*)\\Shared Usage','\\GPU Engine(*{luid_token}*)\\Utilization Percentage' -ErrorAction Stop).CounterSamples; \
$vm = @(Get-Process -Name vmmemWSL -ErrorAction SilentlyContinue); if ($vm.Count -eq 1 -and $vm[0].WorkingSet64 -gt 0) {{ Write-Output ('VMMEM|' + $vm[0].WorkingSet64) }}; \
$pids = New-Object 'System.Collections.Generic.HashSet[int]'; \
foreach ($c in $s) {{ \
  if ($c.Status -gt 1) {{ continue }}; Write-Output ($c.Path + '|' + ([double]$c.CookedValue).ToString('R', [System.Globalization.CultureInfo]::InvariantCulture)); \
  if ($c.CookedValue -gt 0 -and $c.Path -match 'pid_(\\d+)_') {{ [void]$pids.Add([int]$Matches[1]) }} \
}}; \
if ($pids.Count -gt 0) {{ \
  try {{ \
    Get-Process -Id @($pids) -ErrorAction SilentlyContinue | ForEach-Object {{ \
      $n = ($_.ProcessName -replace '[\\|\\r\\n]', ' ').Trim(); \
      if ($n.Length -gt 0) {{ Write-Output ('PROC|' + $_.Id + '|' + $n) }} \
    }} \
  }} catch {{}} \
}}"
    )
}

#[cfg(target_os = "linux")]
fn query_wddm_once(
    stop: &AtomicBool,
    active_child: &Mutex<Option<Child>>,
    luid_token: &str,
    hardware_ids: Option<HostGpuHardwareIds>,
) -> Option<HostWddmGpuSample> {
    let ps_cmd = format_wddm_counter_script(luid_token);
    let raw = run_cancellable_powershell(stop, active_child, &ps_cmd, PROBE_TIMEOUT)?;
    let mut sample = parse_host_wddm_gpu_lines(&raw, luid_token, Instant::now())?;
    sample.hardware_ids = hardware_ids;
    Some(sample)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::readiness::d3d12_probe::ObservedAdapterKind;

    #[test]
    fn poller_lifecycle_retries_dxgi_inherits_charts_and_refuses_ineligible_adapters() {
        let zero_gpu = DetectedGpuSummary {
            name: "Zero VRAM".into(),
            raw_name: "Zero VRAM".into(),
            kind: ObservedAdapterKind::IntegratedUma,
            dedicated_bytes: 0,
            admitted_bytes: 0,
        };
        assert!(HostWddmGpuPoller::start_if_applicable(Some(&zero_gpu)).is_none());

        let valid_gpu = DetectedGpuSummary {
            name: "AMD Radeon".into(),
            raw_name: "AMD Radeon(TM) Graphics".into(),
            kind: ObservedAdapterKind::IntegratedUma,
            dedicated_bytes: 512 << 20,
            admitted_bytes: 256 << 20,
        };
        assert!(
            HostWddmGpuPoller::start_with_runner(Some(&valid_gpu), false, |_, _, _, _, _| {})
                .is_none()
        );

        let script = format_wddm_counter_script("luid_0x00000000_0x00011c86");
        assert!(script.contains("luid_0x00000000_0x00011c86"));
        assert!(script.contains("InvariantCulture"));
        assert!(DXGI_ENUM_POWERSHELL_SCRIPT.contains("CreateDXGIFactory1"));

        // Pre-stopped flag prevents any Windows child spawn inside wrapper helpers.
        let pre_stopped = AtomicBool::new(true);
        let empty_child = Mutex::new(None);
        assert!(
            resolve_dxgi_windows(&pre_stopped, &empty_child, 512 << 20, "AMD Radeon").is_none()
        );
        assert!(
            query_wddm_once(
                &pre_stopped,
                &empty_child,
                "luid_0x00000000_0x00011c86",
                None
            )
            .is_none()
        );
        poll_loop(
            &pre_stopped,
            &Mutex::new(None),
            &empty_child,
            512 << 20,
            "AMD",
        );

        // Exhausted DXGI resolution attempts leave `latest` empty and exit cleanly.
        let exhausted_latest = Mutex::new(None);
        let mut dxgi_tries = 0u32;
        poll_loop_with(
            &AtomicBool::new(false),
            &exhausted_latest,
            Duration::from_millis(2),
            Duration::from_millis(1),
            || {
                dxgi_tries += 1;
                None
            },
            |_, _| unreachable!("WDDM counters must not run without DXGI identity"),
        );
        assert_eq!(dxgi_tries, MAX_DXGI_RESOLVE_ATTEMPTS);
        assert!(exhausted_latest.lock().unwrap().is_none());

        // Legitimate background poller retries DXGI once, publishes two samples with chart
        // inheritance, serves `latest_fresh()`, and withholds stale observations.
        let poller = HostWddmGpuPoller::start_with_runner(
            Some(&valid_gpu),
            true,
            |stop, latest, _child, bytes, name| {
                assert_eq!(bytes, 512 << 20);
                assert_eq!(name, "AMD Radeon(TM) Graphics");
                let mut resolve_calls = 0u32;
                let mut sample_calls = 0u32;
                poll_loop_with(
                    stop,
                    latest,
                    Duration::from_millis(3),
                    Duration::from_millis(1),
                    || {
                        resolve_calls += 1;
                        (resolve_calls >= 2).then(|| {
                            parse_host_dxgi_identity(
                                b"AMD Radeon(TM) Graphics|0x00000000|0x00011c86|536870912|0x1002|0x1638|0x1e211043|0xc8\n",
                                bytes,
                                name,
                            )
                            .unwrap()
                        })
                    },
                    |luid, hw_ids| {
                        sample_calls += 1;
                        let raw = format!(
                            "\\\\HOST\\GPU Adapter Memory({luid})\\Dedicated Usage|67108864\n\
                             \\\\HOST\\GPU Adapter Memory({luid})\\Shared Usage|8388608\n\
                             \\\\HOST\\GPU Engine(pid_100_{luid}_eng_0_engtype_3D)\\Utilization Percentage|12.5\n"
                        );
                        let mut sample =
                            parse_host_wddm_gpu_lines(raw.as_bytes(), luid, Instant::now())?;
                        sample.hardware_ids = hw_ids;
                        if sample_calls >= 2 {
                            stop.store(true, Ordering::SeqCst);
                        }
                        Some(sample)
                    },
                );
            },
        )
        .unwrap();

        let wait_deadline = Instant::now() + Duration::from_secs(2);
        let fresh = loop {
            if let Some(sample) = poller.latest_fresh()
                && sample
                    .charts
                    .values()
                    .next()
                    .is_some_and(|history| history.len() >= 2)
            {
                break sample;
            }
            assert!(Instant::now() < wait_deadline);
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(fresh.luid_token, "luid_0x00000000_0x00011c86_phys_0");
        assert!(fresh.hardware_ids.is_some());

        // Aged sample beyond HOST_WDDM_MAX_AGE must be withheld by `latest_fresh()`.
        if let Some(stored) = poller.latest.lock().unwrap().as_mut() {
            stored.observed_at =
                Instant::now() - super::super::HOST_WDDM_MAX_AGE - Duration::from_secs(1);
        }
        assert!(poller.latest_fresh().is_none());
    }

    #[test]
    fn capture_drains_large_replies_and_reaps_on_every_exit() {
        let stop = AtomicBool::new(false);
        let slot = Mutex::new(None);
        let run = |cmd: &mut Command, deadline| {
            let result = capture(&stop, &slot, cmd, deadline);
            assert!(slot.lock().is_ok_and(|child| child.is_none()));
            result
        };
        let limit = Duration::from_secs(4);
        for n in [MAX_HOST_WDDM_BYTES, MAX_HOST_WDDM_BYTES + 1] {
            let data = run(
                Command::new("/usr/bin/head").args(["-c", &n.to_string(), "/dev/zero"]),
                limit,
            );
            assert_eq!(
                data.map(|v| v.len()),
                (n == MAX_HOST_WDDM_BYTES).then_some(n)
            );
        }
        assert!(run(&mut Command::new("/bin/false"), limit).is_none());
        assert!(
            run(
                Command::new("/bin/sleep").arg("3"),
                Duration::from_millis(30)
            )
            .is_none()
        );
        stop.store(true, Ordering::SeqCst);
        assert!(run(&mut Command::new("/bin/true"), limit).is_none());
        assert!(HostWddmGpuPoller::start_if_applicable(None).is_none());
    }

    #[test]
    fn exit_does_not_wait_for_a_stalled_spawn() {
        let slot = Arc::new(Mutex::new(None));
        let held = slot.lock().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (release, stalled) = std::sync::mpsc::channel::<()>();
        let poller = HostWddmGpuPoller {
            latest: Arc::new(Mutex::new(None)),
            stop: stop.clone(),
            active_child: slot.clone(),
            worker: Some(std::thread::spawn(move || {
                let _ = stalled.recv_timeout(Duration::from_secs(3));
            })),
        };
        let (done, finished) = std::sync::mpsc::channel();
        let dropping = std::thread::spawn(move || {
            drop(poller);
            let _ = done.send(());
        });
        let result = finished.recv_timeout(Duration::from_secs(1));
        drop(held);
        drop(release);
        dropping.join().unwrap();
        assert!(stop.load(Ordering::SeqCst));
        result.unwrap();
    }

    #[test]
    fn exit_cancels_and_reaps_a_running_probe() {
        let slot = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let (cancel, active) = (stop.clone(), slot.clone());
        let worker = std::thread::spawn(move || {
            let mut cmd = Command::new("/bin/sleep");
            assert!(capture(&cancel, &active, cmd.arg("5"), Duration::from_secs(6)).is_none());
        });
        let poller = HostWddmGpuPoller {
            latest: Arc::new(Mutex::new(None)),
            stop,
            active_child: slot.clone(),
            worker: Some(worker),
        };
        let start = Instant::now();
        while slot.lock().unwrap().is_none() {
            assert!(start.elapsed() < Duration::from_secs(2));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(poller.latest_fresh().is_none());
        drop(poller);
        assert!(slot.lock().unwrap().is_none());
    }

    #[test]
    #[ignore = "requires WSL2 and live Windows WDDM interop"]
    fn live_wddm_poller_publishes_a_bounded_adapter_sample() {
        let detection_deadline = Instant::now() + Duration::from_secs(6);
        let detected = loop {
            let gpu = super::super::super::gpu_status::observe_detected_gpu_once();
            if gpu.is_some() || Instant::now() >= detection_deadline {
                break gpu;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let Some(poller) = HostWddmGpuPoller::start_if_applicable(detected.as_ref()) else {
            panic!("missing WSL2 GPU")
        };
        let deadline = Instant::now() + Duration::from_secs(36);
        loop {
            if let Some(sample) = poller.latest_fresh() {
                assert!(!sample.charts.is_empty());
                assert!(!sample.luid_token.is_empty());
                break;
            }
            assert!(Instant::now() < deadline, "no fresh WDDM sample");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
