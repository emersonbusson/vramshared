// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/tty_format.rs
//! Pure, scannable ANSI TTY formatting for human CLI outputs.
//!
//! Activated strictly at production stdout boundaries when `stdout` is an
//! interactive terminal, `--json` is false, and `NO_COLOR` is absent or empty.
//! Non-TTY pipes, `NO_COLOR=1`, and unit-test `Vec<u8>` buffers never receive
//! ANSI escapes or altered plain-text contracts.

mod check_and_plans;

pub(crate) use check_and_plans::{
    DownPlanTtyView, RebalancePlanTtyView, RebalanceTierTtyRow, format_check_tty,
    format_down_plan_tty, format_rebalance_plan_tty,
};

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io::IsTerminal;

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const RED: &str = "\x1b[31m";
const CYAN: &str = "\x1b[36m";

const BYTES_PER_KIB: u64 = 1024;
const BYTES_PER_MIB: u64 = 1024 * BYTES_PER_KIB;
const BYTES_PER_GIB: u64 = 1024 * BYTES_PER_MIB;
const KV_LABEL_WIDTH: usize = 18;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tone {
    Ok,
    Warn,
    Err,
    Info,
    Muted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TtyStyle {
    pub(crate) color: bool,
}

impl TtyStyle {
    pub(crate) const fn new(color: bool) -> Self {
        Self { color }
    }

    fn paint(self, code: &str, text: &str) -> String {
        if self.color {
            format!("{code}{text}{RESET}")
        } else {
            text.to_string()
        }
    }

    pub(super) fn bold(self, text: &str) -> String {
        self.paint(BOLD, text)
    }

    pub(super) fn dim(self, text: &str) -> String {
        self.paint(DIM, text)
    }

    fn tone_code(tone: Tone) -> &'static str {
        match tone {
            Tone::Ok => GREEN,
            Tone::Warn => YELLOW,
            Tone::Err => RED,
            Tone::Info => CYAN,
            Tone::Muted => DIM,
        }
    }

    fn badge(self, label: &str, tone: Tone) -> String {
        let token = format!("[{label}]");
        if self.color {
            format!("{BOLD}{}{token}{RESET}", Self::tone_code(tone))
        } else {
            token
        }
    }

    pub(super) fn colored(self, label: &str, tone: Tone) -> String {
        self.paint(Self::tone_code(tone), label)
    }

    pub(super) fn header(self, title: &str, badge_label: &str, tone: Tone) -> String {
        format!("{} {}", self.bold(title), self.badge(badge_label, tone))
    }

    pub(super) fn section(self, title: &str) -> String {
        self.paint(CYAN, title)
    }

    pub(super) fn kv(self, label: &str, value: &str) -> String {
        format!(
            "  {} {value}",
            self.dim(&format!("{label:<KV_LABEL_WIDTH$}"))
        )
    }
}

pub(crate) fn should_use_tty_format() -> bool {
    should_use_tty_format_with(
        std::io::stdout().is_terminal(),
        std::env::var_os("NO_COLOR").as_deref(),
    )
}

pub(crate) fn should_use_tty_format_with(is_tty: bool, no_color: Option<&OsStr>) -> bool {
    is_tty && no_color.is_none_or(OsStr::is_empty)
}

pub(crate) fn format_bytes_human(bytes: u64) -> String {
    let value = bytes as f64;
    if bytes >= BYTES_PER_GIB {
        format!("{:.2} GiB", value / BYTES_PER_GIB as f64)
    } else if bytes >= BYTES_PER_MIB {
        format!("{:.1} MiB", value / BYTES_PER_MIB as f64)
    } else if bytes >= BYTES_PER_KIB {
        format!("{:.1} KiB", value / BYTES_PER_KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn format_kib_human(kib: u64) -> String {
    format_bytes_human(kib.saturating_mul(BYTES_PER_KIB))
}

pub(super) fn pct_label(used: u64, total: u64) -> String {
    if total == 0 {
        "0.0%".to_string()
    } else {
        format!("{:.1}%", (used as f64 / total as f64) * 100.0)
    }
}

pub(super) fn state_tone(state: &str) -> Tone {
    match state {
        "HEALTHY" | "ACTIVE" | "READY" | "READY_OK" | "safe" | "Safe" | "enabled" | "alive"
        | "true" | "ok" | "pass" | "optimal" => Tone::Ok,
        "DEGRADED" | "AT_RISK" | "GUARDED" | "RESTRICTED" | "OFF" | "mixed" | "warn"
        | "suboptimal" => Tone::Warn,
        "BLOCKED" | "CRITICAL" | "EMERGENCY" | "FAILED" | "STUCK" | "SAFE_MODE" | "dead"
        | "blocked" | "Blocked" | "fail" | "false" => Tone::Err,
        _ => Tone::Info,
    }
}

pub(crate) struct TierTtyRow<'a> {
    pub(crate) name: &'a str,
    pub(crate) present: bool,
    pub(crate) prio: Option<i32>,
    pub(crate) size_kib: u64,
    pub(crate) used_kib: u64,
}

pub(crate) struct StatusTtyView<'a> {
    pub(crate) overall: &'a str,
    pub(crate) ok: bool,
    pub(crate) topology_ok: bool,
    pub(crate) phase: &'a str,
    pub(crate) phase_reason: &'a str,
    pub(crate) protection: &'a str,
    pub(crate) protection_reason: &'a str,
    pub(crate) control: &'a str,
    pub(crate) origin: &'a str,
    pub(crate) guardian: &'a str,
    pub(crate) cache_state: &'a str,
    pub(crate) release: &'a str,
    pub(crate) vram_cached_kib: Option<u64>,
    pub(crate) gpu_headroom_kib: Option<u64>,
    pub(crate) zram: TierTtyRow<'a>,
    pub(crate) zram_compression_line: Option<&'a str>,
    pub(crate) tier2_writeback_line: Option<&'a str>,
    pub(crate) tier2_swap: Option<TierTtyRow<'a>>,
    pub(crate) disk: TierTtyRow<'a>,
    pub(crate) pump_line: Option<&'a str>,
    pub(crate) daemon_alive: bool,
    pub(crate) daemon_pid: Option<u32>,
    pub(crate) demote_total: Option<u64>,
    pub(crate) demote_reason: Option<&'a str>,
    pub(crate) demote_in_progress: Option<bool>,
    pub(crate) ghost: bool,
    pub(crate) order_ok: bool,
    pub(crate) active_kib: u64,
    pub(crate) measurement_errors: &'a [String],
    pub(crate) reasons: &'a [String],
    pub(crate) swap_table: Option<&'a str>,
}

fn format_tier_row(row: &TierTtyRow<'_>, style: TtyStyle) -> String {
    if !row.present {
        return style.kv(row.name, &style.dim("not present"));
    }
    let prio = row
        .prio
        .map_or_else(|| "n/a".to_string(), |p| format!("prio {p}"));
    let summary = format!(
        "{} / {} ({})  {}",
        format_kib_human(row.used_kib),
        format_kib_human(row.size_kib),
        pct_label(row.used_kib, row.size_kib),
        style.dim(&prio)
    );
    style.kv(row.name, &summary)
}

fn write_status_overview(out: &mut String, view: &StatusTtyView<'_>, style: TtyStyle) {
    let _ = writeln!(
        out,
        "{}",
        style.header("RamShared Status", view.overall, state_tone(view.overall))
    );
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Phase",
            &format!(
                "{} {}",
                style.bold(view.phase),
                style.dim(&format!("({})", view.phase_reason))
            )
        )
    );
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Protection",
            &format!(
                "{} {}",
                style.colored(view.protection, state_tone(view.protection)),
                style.dim(&format!("({})", view.protection_reason))
            )
        )
    );
    let cached = view
        .vram_cached_kib
        .map_or_else(|| "n/a".to_string(), format_kib_human);
    let headroom = view
        .gpu_headroom_kib
        .map_or_else(|| "n/a".to_string(), format_kib_human);
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "GPU Cache",
            &format!(
                "{}  cached={cached}  headroom={headroom}",
                style.colored(view.cache_state, state_tone(view.cache_state))
            )
        )
    );
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Planes",
            &format!(
                "control={}  origin={}  guardian={}  release={}",
                style.colored(view.control, state_tone(view.control)),
                style.colored(view.origin, state_tone(view.origin)),
                style.colored(view.guardian, state_tone(view.guardian)),
                style.colored(view.release, state_tone(view.release)),
            )
        )
    );
    let ok_text = if view.ok { "true" } else { "false" };
    let topo_text = if view.topology_ok { "true" } else { "false" };
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Verdict",
            &format!(
                "ok={}  topology_ok={}",
                style.colored(ok_text, state_tone(ok_text)),
                style.colored(topo_text, state_tone(topo_text)),
            )
        )
    );
}

fn write_status_tiers_and_runtime(out: &mut String, view: &StatusTtyView<'_>, style: TtyStyle) {
    let _ = writeln!(out, "\n{}", style.section("Tiers"));
    let _ = writeln!(out, "{}", format_tier_row(&view.zram, style));
    if let Some(comp) = view.zram_compression_line {
        let _ = writeln!(out, "{}", style.kv("zram compression", comp));
    }
    if let Some(wb) = view.tier2_writeback_line {
        let _ = writeln!(out, "{}", style.kv("tier2 writeback", wb));
    } else if let Some(tier2) = &view.tier2_swap {
        let _ = writeln!(out, "{}", format_tier_row(tier2, style));
    }
    let _ = writeln!(out, "{}", format_tier_row(&view.disk, style));

    let _ = writeln!(out, "\n{}", style.section("Runtime"));
    let daemon_state = if view.daemon_alive { "alive" } else { "dead" };
    let pid = view
        .daemon_pid
        .map_or_else(|| "none".to_string(), |p| p.to_string());
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Daemon",
            &format!(
                "{} {}",
                style.colored(daemon_state, state_tone(daemon_state)),
                style.dim(&format!("(pid={pid})"))
            )
        )
    );
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Demote",
            &format!(
                "total={}  last_reason={}  in_progress={}",
                view.demote_total
                    .map_or_else(|| "?".to_string(), |n| n.to_string()),
                view.demote_reason.unwrap_or("?"),
                view.demote_in_progress
                    .map_or("?", |b| if b { "true" } else { "false" })
            )
        )
    );
    if let Some(pump) = view.pump_line {
        let _ = writeln!(out, "{}", style.kv("Spill Pump", pump));
    }
    let ghost_text = if view.ghost { "true" } else { "false" };
    let ghost_tone = if view.ghost { Tone::Err } else { Tone::Ok };
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Integrity",
            &format!(
                "ghost={}  order_ok={}  active={}",
                style.colored(ghost_text, ghost_tone),
                view.order_ok,
                format_kib_human(view.active_kib),
            )
        )
    );
}

fn write_status_notices(out: &mut String, view: &StatusTtyView<'_>, style: TtyStyle) {
    if !view.measurement_errors.is_empty() {
        let _ = writeln!(out, "\n{}", style.colored("Measurement Errors", Tone::Warn));
        for err in view.measurement_errors {
            let _ = writeln!(out, "  - {err}");
        }
    }
    if !view.reasons.is_empty() {
        let _ = writeln!(out, "\n{}", style.colored("Reasons", Tone::Warn));
        for reason in view.reasons {
            let _ = writeln!(out, "  - {reason}");
        }
    }
    if let Some(table) = view.swap_table
        && !table.trim().is_empty()
    {
        let _ = writeln!(out, "\n{}", style.section("Kernel Swap Table"));
        for line in table.lines() {
            let _ = writeln!(out, "  {line}");
        }
    }
}

pub(crate) fn format_status_tty(view: &StatusTtyView<'_>, style: TtyStyle) -> String {
    let mut out = String::new();
    write_status_overview(&mut out, view, style);
    write_status_tiers_and_runtime(&mut out, view, style);
    write_status_notices(&mut out, view, style);
    out.trim_end().to_string()
}

pub(crate) fn format_service_status_tty(
    boot_set: &str,
    cascade_enabled: bool,
    supervisor_enabled: bool,
    host_gate_enabled: bool,
    style: TtyStyle,
) -> String {
    let mut out = String::new();
    let unit_state = |enabled: bool| -> String {
        if enabled {
            style.colored("enabled", Tone::Ok)
        } else {
            style.dim("disabled")
        }
    };
    let _ = writeln!(
        out,
        "{}",
        style.header(
            "RamShared Boot Service Policy",
            &boot_set.to_uppercase(),
            state_tone(boot_set)
        )
    );
    let _ = writeln!(out, "{}", style.kv("cascade", &unit_state(cascade_enabled)));
    let _ = writeln!(
        out,
        "{}",
        style.kv("supervisor", &unit_state(supervisor_enabled))
    );
    let _ = writeln!(
        out,
        "{}",
        style.kv("host-gate", &unit_state(host_gate_enabled))
    );
    let _ = writeln!(
        out,
        "  {}",
        style.dim("Live tiers are never touched by a boot policy change.")
    );
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::readiness::CheckReport;
    use crate::readiness::capacity::{CapacityObservation, CapacitySource};
    use crate::readiness::model::{SurfaceSelection, TransportKind};
    use crate::readiness::probes::{
        BackendProbe, GpuInfo, GpuProviderKind, GpuProviderProbe, KernelConfig, KernelFeatures,
        Observation, PlatformKind, PlatformProbe, Status, SwapEntry, SysctlTuning,
    };
    use crate::readiness::published_members::PublishedGpuCapacities;

    #[test]
    fn tty_style_respects_no_color_and_pipe_refusal() {
        assert!(!should_use_tty_format_with(false, None));
        assert!(!should_use_tty_format_with(true, Some(OsStr::new("1"))));
        assert!(should_use_tty_format_with(true, None));
        assert!(should_use_tty_format_with(true, Some(OsStr::new(""))));

        let plain = format_service_status_tty("enabled", true, true, true, TtyStyle::new(false));
        assert!(!plain.contains('\x1b'));
        assert!(plain.contains("[ENABLED]"));

        let colored = format_service_status_tty("mixed", true, false, true, TtyStyle::new(true));
        assert!(colored.contains('\x1b'));
        assert!(colored.contains("[MIXED]"));
        assert!(colored.contains("disabled"));
    }

    #[test]
    fn human_byte_formatting_and_plan_renderers_cover_safe_and_blocked_states() {
        assert_eq!(format_bytes_human(512), "512 B");
        assert_eq!(format_bytes_human(2048), "2.0 KiB");
        assert_eq!(format_bytes_human(64 * 1024 * 1024), "64.0 MiB");
        assert_eq!(format_bytes_human(4 * 1024 * 1024 * 1024), "4.00 GiB");
        assert_eq!(format_kib_human(1024), "1.0 MiB");

        let safe_down = format_down_plan_tty(
            &DownPlanTtyView {
                safe: true,
                reason: "headroom_ok",
                managed_bytes: 512 * 1024 * 1024,
                available_bytes: 6 * 1024 * 1024 * 1024,
                remaining_free_bytes: 2 * 1024 * 1024 * 1024,
                reserve_bytes: 1024 * 1024 * 1024,
                margin_bytes: 256 * 1024 * 1024,
                required_bytes: 1792 * 1024 * 1024,
                deficit_bytes: 0,
                absorber_required_bytes: None,
            },
            TtyStyle::new(false),
        );
        assert!(safe_down.contains("[SAFE]"));
        assert!(safe_down.contains("512.0 MiB"));
        assert!(safe_down.contains("6.00 GiB"));

        let blocked_down = format_down_plan_tty(
            &DownPlanTtyView {
                safe: false,
                reason: "insufficient_headroom",
                managed_bytes: 3 * 1024 * 1024 * 1024,
                available_bytes: 1024 * 1024 * 1024,
                remaining_free_bytes: 0,
                reserve_bytes: 1024 * 1024 * 1024,
                margin_bytes: 256 * 1024 * 1024,
                required_bytes: 4 * 1024 * 1024 * 1024,
                deficit_bytes: 3 * 1024 * 1024 * 1024,
                absorber_required_bytes: Some(3 * 1024 * 1024 * 1024),
            },
            TtyStyle::new(true),
        );
        assert!(blocked_down.contains("[BLOCKED]"));
        assert!(blocked_down.contains("SSD Absorber"));

        let tiers = [RebalanceTierTtyRow {
            path: "/dev/zram7",
            role: "zram",
            priority: 200,
            size_bytes: 4 * 1024 * 1024 * 1024,
            used_bytes: 512 * 1024 * 1024,
        }];
        let rebalance = format_rebalance_plan_tty(
            &RebalancePlanTtyView {
                safe: true,
                reason: "already_balanced",
                would_change: false,
                target_path: "/dev/sdc",
                target_swap_fs_id: "11111111-2222-3333-4444-555555555555",
                target_dev: "8:32",
                target_priority: -2,
                target_size_bytes: 8 * 1024 * 1024 * 1024,
                target_used_bytes: 0,
                higher_tiers: &tiers,
                available_bytes: 6 * 1024 * 1024 * 1024,
                remaining_swap_free_bytes: 0,
                reserve_bytes: 1024 * 1024 * 1024,
                margin_bytes: 256 * 1024 * 1024,
                required_bytes: 1280 * 1024 * 1024,
                deficit_bytes: 0,
            },
            TtyStyle::new(false),
        );
        assert!(rebalance.contains("[SAFE]"));
        assert!(rebalance.contains("/dev/sdc"));
        assert!(rebalance.contains("/dev/zram7"));
    }

    #[test]
    fn status_and_service_tty_renderers_include_verdict_and_tiers() {
        let errs = vec!["probe_timeout".to_string()];
        let reasons = vec!["cache_warming".to_string()];
        let status = format_status_tty(
            &StatusTtyView {
                overall: "HEALTHY",
                ok: true,
                topology_ok: true,
                phase: "UsingZram",
                phase_reason: "zram active",
                protection: "ACTIVE",
                protection_reason: "tiers armed",
                control: "HEALTHY",
                origin: "READY",
                guardian: "READY",
                cache_state: "ACTIVE",
                release: "COHERENT",
                vram_cached_kib: Some(256 * 1024),
                gpu_headroom_kib: Some(2048 * 1024),
                zram: TierTtyRow {
                    name: "zram",
                    present: true,
                    prio: Some(200),
                    size_kib: 4 * 1024 * 1024,
                    used_kib: 1024 * 1024,
                },
                zram_compression_line: Some(
                    "zstd 3.40:1  (1.00 GiB -> 301.2 MiB RAM, +722.8 MiB saved)",
                ),
                tier2_writeback_line: Some("bound=true dev=/dev/ramshared0"),
                tier2_swap: None,
                disk: TierTtyRow {
                    name: "disk",
                    present: true,
                    prio: Some(-2),
                    size_kib: 8 * 1024 * 1024,
                    used_kib: 0,
                },
                pump_line: Some("state=idle"),
                daemon_alive: true,
                daemon_pid: Some(4242),
                demote_total: Some(0),
                demote_reason: Some("none"),
                demote_in_progress: Some(false),
                ghost: false,
                order_ok: true,
                active_kib: 1024 * 1024,
                measurement_errors: &errs,
                reasons: &reasons,
                swap_table: Some("NAME TYPE SIZE USED PRIO\n/dev/zram7 partition 4G 1G 200"),
            },
            TtyStyle::new(true),
        );
        assert!(status.contains("HEALTHY"));
        assert!(status.contains("UsingZram"));
        assert!(status.contains("4.00 GiB"));
        assert!(status.contains("zram compression"));
        assert!(status.contains("zstd 3.40:1"));
        assert!(status.contains("probe_timeout"));
        assert!(status.contains("Kernel Swap Table"));

        let report = CheckReport {
            surface: SurfaceSelection {
                platform: Observation::Measured(PlatformKind::Wsl2),
                transport: TransportKind::Nbd,
                gpu_backend: Observation::Measured(GpuProviderKind::Cuda),
            },
            platform: PlatformProbe {
                platform: Observation::Measured(PlatformKind::Wsl2),
                release: "6.6.87-WSL2".to_string(),
                version: "#1 SMP".to_string(),
            },
            kernel: KernelFeatures {
                config_source: Some("/proc/config.gz".to_string()),
                swap: Some(KernelConfig::BuiltIn),
                io_uring: Some(KernelConfig::BuiltIn),
                io_uring_runtime: None,
                nbd: Some(KernelConfig::Module),
                ublk: Some(KernelConfig::Disabled),
                zram: Some(KernelConfig::Module),
            },
            backends: BackendProbe {
                nbd_status: Status::Ok,
                nbd_detail: "ok".to_string(),
                ublk_status: Status::Fail,
                ublk_detail: "disabled".to_string(),
            },
            gpu: GpuProviderProbe {
                kind: Observation::Measured(GpuProviderKind::Cuda),
                status: Status::Ok,
                detail: "cuda ok".to_string(),
                dxg_present: true,
                libcuda_path: Some("/usr/lib/wsl/lib/libcuda.so.1".to_string()),
                nvidia_smi_path: Some("/usr/lib/wsl/lib/nvidia-smi".to_string()),
                nvidia_smi_status: Some(0),
                nvidia_smi_output: None,
                gpu: Some(GpuInfo {
                    name: "RTX 3050".to_string(),
                    total_bytes: 8 * 1024 * 1024 * 1024,
                    free_bytes: 4 * 1024 * 1024 * 1024,
                }),
            },
            swaps: Observation::Measured(vec![SwapEntry {
                filename: "/dev/zram7".to_string(),
                kind: "partition".to_string(),
                size_kib: 4 * 1024 * 1024,
                used_kib: 512 * 1024,
                priority: 200,
            }]),
            sysctl: SysctlTuning {
                min_free_kbytes: Some(524_288),
                swappiness: Some(100),
                vfs_cache_pressure: Some(50),
                ..SysctlTuning::default()
            },
            capacity: CapacityObservation {
                source: CapacitySource::DriverReported,
                effective_bytes: Some(2 * 1024 * 1024 * 1024),
                age_ms: Some(150),
                provider: Some(GpuProviderKind::Cuda),
                driver_budget: None,
            },
            gpu_capacities: PublishedGpuCapacities::Legacy,
            blockers: vec![],
            warnings: vec!["demo warning".to_string()],
        };
        let recs = ["Keep monitoring active"];
        let doctor = format_check_tty(&report, Some(&recs), TtyStyle::new(false));
        assert!(doctor.contains("RamShared Doctor [READY]"));
        assert!(doctor.contains("RTX 3050"));
        assert!(doctor.contains("demo warning"));
        assert!(doctor.contains("Keep monitoring active"));
    }

    #[test]
    fn status_tty_shows_zram_compression_savings_and_check_avoids_contradictory_gpu_ready() {
        use crate::cascade::status_view::format_zram_compression_tty_line;
        use crate::zram_compression::ZramCompression;

        let mut zram_sample = ZramCompression {
            orig_data_bytes: 10 * 1024 * 1024 * 1024,
            backed_data_bytes: Some(1024 * 1024 * 1024),
            compr_data_bytes: 3 * 1024 * 1024 * 1024,
            mem_used_bytes: 3 * 1024 * 1024 * 1024,
            huge_pages: Some(42),
            same_pages: Some(10),
            compressor: Some("zstd".to_string()),
        };
        let line = format_zram_compression_tty_line(&zram_sample).unwrap_or_default();
        assert!(line.contains("zstd 3.00:1"), "{line}");
        assert!(line.contains("+6.00 GiB saved"), "{line}");
        assert!(line.contains("42 huge"), "{line}");
        zram_sample.backed_data_bytes = None;
        assert_eq!(format_zram_compression_tty_line(&zram_sample), None);
        zram_sample.backed_data_bytes = Some(zram_sample.orig_data_bytes + 1);
        assert_eq!(format_zram_compression_tty_line(&zram_sample), None);
        assert_eq!(
            format_zram_compression_tty_line(&ZramCompression::default()),
            None
        );

        let vulkan_ready_report = CheckReport {
            surface: SurfaceSelection {
                platform: Observation::Measured(PlatformKind::NativeLinux),
                transport: TransportKind::Nbd,
                gpu_backend: Observation::Measured(GpuProviderKind::Vulkan),
            },
            platform: PlatformProbe {
                platform: Observation::Measured(PlatformKind::NativeLinux),
                release: "6.18.0-generic".to_string(),
                version: "#1 SMP".to_string(),
            },
            kernel: KernelFeatures {
                config_source: Some("/proc/config.gz".to_string()),
                swap: Some(KernelConfig::BuiltIn),
                io_uring: Some(KernelConfig::BuiltIn),
                io_uring_runtime: None,
                nbd: Some(KernelConfig::Module),
                ublk: Some(KernelConfig::Disabled),
                zram: Some(KernelConfig::Module),
            },
            backends: BackendProbe {
                nbd_status: Status::Ok,
                nbd_detail: "ok".to_string(),
                ublk_status: Status::Fail,
                ublk_detail: "disabled".to_string(),
            },
            gpu: GpuProviderProbe {
                kind: Observation::Measured(GpuProviderKind::Vulkan),
                status: Status::Ok,
                detail: "ready".to_string(),
                dxg_present: false,
                libcuda_path: None,
                nvidia_smi_path: None,
                nvidia_smi_status: None,
                nvidia_smi_output: None,
                gpu: None,
            },
            swaps: Observation::Measured(Vec::new()),
            sysctl: SysctlTuning {
                min_free_kbytes: Some(524_288),
                swappiness: Some(100),
                vfs_cache_pressure: Some(50),
                page_cluster: Some(0),
                ..SysctlTuning::default()
            },
            capacity: CapacityObservation {
                source: CapacitySource::Absent,
                effective_bytes: None,
                age_ms: None,
                provider: Some(GpuProviderKind::Vulkan),
                driver_budget: None,
            },
            gpu_capacities: PublishedGpuCapacities::Legacy,
            blockers: vec![],
            warnings: vec![],
        };
        let rendered_ok = format_check_tty(&vulkan_ready_report, None, TtyStyle::new(false));
        assert!(rendered_ok.contains("vulkan (ready)"), "{rendered_ok}");
        assert!(
            !rendered_ok.contains("unavailable (ready)"),
            "{rendered_ok}"
        );
        assert!(rendered_ok.contains("page_cluster=0"), "{rendered_ok}");

        // Refusal: non-Ok status still renders `unavailable (<detail>)`.
        let mut software_report = vulkan_ready_report;
        software_report.gpu.status = Status::Fail;
        software_report.gpu.kind = Observation::Measured(GpuProviderKind::SoftwareAdapter);
        software_report.gpu.detail = "software Vulkan adapter only; not physical VRAM".to_string();
        let rendered_fail = format_check_tty(&software_report, None, TtyStyle::new(false));
        assert!(
            rendered_fail.contains("unavailable (software Vulkan adapter only; not physical VRAM)"),
            "{rendered_fail}"
        );
    }
}
