// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/tty_format/check_and_plans.rs
//! Modular ANSI TTY human formatters for `check`/`doctor`, `down --plan`, and `swap-rebalance --plan`.

use std::fmt::Write as _;

use crate::readiness::probes::{GpuProviderKind, KernelConfig, Observation, PlatformKind, Status};
use crate::readiness::{CheckReport, Decision};

use super::{Tone, TtyStyle, format_bytes_human, format_kib_human, pct_label, state_tone};

const OPTIMAL_MIN_FREE_KBYTES: u64 = 262_144;

struct HeadroomBudgetLines {
    available_bytes: u64,
    required_bytes: u64,
    reserve_bytes: u64,
    margin_bytes: u64,
    deficit_bytes: u64,
    remaining_free_bytes: u64,
}

fn kernel_cfg_label(cfg: Option<KernelConfig>) -> &'static str {
    match cfg {
        Some(KernelConfig::BuiltIn) => "y",
        Some(KernelConfig::Module) => "m",
        Some(KernelConfig::Disabled) => "n",
        None => "unknown",
    }
}

fn presence_label(present: bool) -> &'static str {
    if present { "present" } else { "missing" }
}

fn write_headroom_budget(
    out: &mut String,
    section_title: &str,
    budget: &HeadroomBudgetLines,
    style: TtyStyle,
) {
    let _ = writeln!(out, "\n{}", style.section(section_title));
    let _ = writeln!(
        out,
        "{}",
        style.kv("Available RAM", &format_bytes_human(budget.available_bytes))
    );
    let _ = writeln!(
        out,
        "{}",
        style.kv("Required RAM", &format_bytes_human(budget.required_bytes))
    );
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Reserve + Margin",
            &format!(
                "{} + {}",
                format_bytes_human(budget.reserve_bytes),
                format_bytes_human(budget.margin_bytes)
            )
        )
    );
    let deficit_tone = if budget.deficit_bytes == 0 {
        Tone::Ok
    } else {
        Tone::Err
    };
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Deficit",
            &style.colored(&format_bytes_human(budget.deficit_bytes), deficit_tone)
        )
    );
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Fallback Free",
            &format!(
                "{} {}",
                format_bytes_human(budget.remaining_free_bytes),
                style.dim("(reported, not credited)")
            )
        )
    );
}

fn write_check_environment(out: &mut String, report: &CheckReport, style: TtyStyle) {
    let _ = writeln!(out, "\n{}", style.section("Environment"));
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Platform",
            &format!(
                "{} {}",
                report.platform.platform.as_str(PlatformKind::as_str),
                style.dim(&format!("({})", report.platform.release))
            )
        )
    );
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Surface",
            &format!(
                "transport={}  gpu_backend={}",
                report.surface.transport.as_str(),
                report.surface.gpu_backend.as_str(GpuProviderKind::as_str)
            )
        )
    );
    let gpu_value = match &report.gpu.gpu {
        Some(gpu) => format!(
            "{}  (total {}, free {})",
            gpu.name,
            format_bytes_human(gpu.total_bytes),
            format_bytes_human(gpu.free_bytes)
        ),
        None if report.gpu.status == Status::Ok => format!(
            "{} {}",
            report.surface.gpu_backend.as_str(GpuProviderKind::as_str),
            style.dim(&format!("({})", report.gpu.detail))
        ),
        None => format!(
            "unavailable {}",
            style.dim(&format!("({})", report.gpu.detail))
        ),
    };
    let _ = writeln!(out, "{}", style.kv("GPU", &gpu_value));
}

fn write_check_cascade(out: &mut String, report: &CheckReport, style: TtyStyle) {
    let _ = writeln!(out, "\n{}", style.section("Cascade & Admission"));
    let zram_label = if report.kernel.zram.is_some_and(KernelConfig::enabled) {
        "ok"
    } else {
        "fail"
    };
    let swap_label = match &report.swaps {
        Observation::Unknown => "unknown".to_string(),
        Observation::Measured(swaps) => match swaps.first() {
            Some(swap) => format!(
                "{} ({} / {}, prio {})",
                swap.filename,
                format_kib_human(swap.used_kib),
                format_kib_human(swap.size_kib),
                swap.priority
            ),
            None => "none".to_string(),
        },
    };
    let ublk_tone = if report.backends.ublk_status == Status::Fail {
        Tone::Muted
    } else {
        state_tone(report.backends.ublk_status.as_str())
    };
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Backends",
            &format!(
                "nbd={}  ublk={}  zram={}",
                style.colored(
                    report.backends.nbd_status.as_str(),
                    state_tone(report.backends.nbd_status.as_str())
                ),
                style.colored(report.backends.ublk_status.as_str(), ublk_tone),
                style.colored(zram_label, state_tone(zram_label))
            )
        )
    );
    let _ = writeln!(out, "{}", style.kv("Primary Swap", &swap_label));
    let headroom = report
        .capacity
        .effective_bytes
        .map_or_else(|| "unknown".to_string(), format_bytes_human);
    let age = report
        .capacity
        .age_ms
        .map_or_else(|| "unknown".to_string(), |ms| format!("{ms} ms"));
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Admission Budget",
            &format!(
                "headroom={headroom}  source={}  age={age}",
                report.capacity.source.as_str()
            )
        )
    );
}

fn write_check_kernel(out: &mut String, report: &CheckReport, style: TtyStyle) {
    let _ = writeln!(out, "\n{}", style.section("Kernel & Host Probes"));
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Kernel Config",
            &format!(
                "SWAP={}  IO_URING={}  NBD={}  UBLK={}  ZRAM={}",
                kernel_cfg_label(report.kernel.swap),
                kernel_cfg_label(report.kernel.io_uring),
                kernel_cfg_label(report.kernel.nbd),
                kernel_cfg_label(report.kernel.ublk),
                kernel_cfg_label(report.kernel.zram),
            )
        )
    );
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "GPU Stack",
            &format!(
                "/dev/dxg={}  libcuda={}  nvidia-smi={}",
                presence_label(report.gpu.dxg_present),
                presence_label(report.gpu.libcuda_path.is_some()),
                presence_label(report.gpu.nvidia_smi_path.is_some()),
            )
        )
    );
    if let Some(mfk) = report.sysctl.min_free_kbytes {
        let quality = if mfk >= OPTIMAL_MIN_FREE_KBYTES {
            "optimal"
        } else {
            "suboptimal"
        };
        let page_cluster_suffix = report
            .sysctl
            .page_cluster
            .map_or_else(String::new, |pc| format!("  page_cluster={pc}"));
        let _ = writeln!(
            out,
            "{}",
            style.kv(
                "Sysctl",
                &format!(
                    "min_free_kbytes={mfk} ({})  swappiness={}  vfs_cache_pressure={}{page_cluster_suffix}",
                    style.colored(quality, state_tone(quality)),
                    report
                        .sysctl
                        .swappiness
                        .map_or_else(|| "?".to_string(), |v| v.to_string()),
                    report
                        .sysctl
                        .vfs_cache_pressure
                        .map_or_else(|| "?".to_string(), |v| v.to_string()),
                )
            )
        );
    }
}

fn write_check_findings(
    out: &mut String,
    report: &CheckReport,
    recommendations: Option<&[&str]>,
    style: TtyStyle,
) {
    if !report.blockers.is_empty() {
        let _ = writeln!(out, "\n{}", style.colored("Blockers", Tone::Err));
        for blocker in &report.blockers {
            let _ = writeln!(out, "  - {blocker}");
        }
    }
    if !report.warnings.is_empty() {
        let _ = writeln!(out, "\n{}", style.colored("Warnings", Tone::Warn));
        for warning in &report.warnings {
            let _ = writeln!(out, "  - {warning}");
        }
    }
    if let Some(recs) = recommendations
        && !recs.is_empty()
    {
        let _ = writeln!(out, "\n{}", style.section("Recommendations"));
        for rec in recs {
            let _ = writeln!(out, "  - {rec}");
        }
    }
}

pub(crate) fn format_check_tty(
    report: &CheckReport,
    recommendations: Option<&[&str]>,
    style: TtyStyle,
) -> String {
    let mut out = String::new();
    let title = if recommendations.is_some() {
        "RamShared Doctor"
    } else {
        "RamShared Preflight Check"
    };
    let decision = report.decision();
    let tone = match decision {
        Decision::Ready => Tone::Ok,
        Decision::Blocked => Tone::Err,
    };
    let _ = writeln!(
        out,
        "{}",
        style.header(title, &decision.as_str().to_uppercase(), tone)
    );
    write_check_environment(&mut out, report, style);
    write_check_cascade(&mut out, report, style);
    write_check_kernel(&mut out, report, style);
    write_check_findings(&mut out, report, recommendations, style);
    out.trim_end().to_string()
}

pub(crate) struct DownPlanTtyView<'a> {
    pub(crate) safe: bool,
    pub(crate) reason: &'a str,
    pub(crate) managed_bytes: u64,
    pub(crate) available_bytes: u64,
    pub(crate) remaining_free_bytes: u64,
    pub(crate) reserve_bytes: u64,
    pub(crate) margin_bytes: u64,
    pub(crate) required_bytes: u64,
    pub(crate) deficit_bytes: u64,
    pub(crate) absorber_required_bytes: Option<u64>,
}

pub(crate) fn format_down_plan_tty(view: &DownPlanTtyView<'_>, style: TtyStyle) -> String {
    let mut out = String::new();
    let (badge, tone) = if view.safe {
        ("SAFE", Tone::Ok)
    } else {
        ("BLOCKED", Tone::Err)
    };
    let _ = writeln!(
        out,
        "{}",
        style.header("RamShared Down Plan (Read-Only)", badge, tone)
    );
    let _ = writeln!(out, "{}", style.kv("Reason", view.reason));
    let _ = writeln!(
        out,
        "{}",
        style.kv("Managed Swap", &format_bytes_human(view.managed_bytes))
    );
    write_headroom_budget(
        &mut out,
        "Swapoff Headroom Budget",
        &HeadroomBudgetLines {
            available_bytes: view.available_bytes,
            required_bytes: view.required_bytes,
            reserve_bytes: view.reserve_bytes,
            margin_bytes: view.margin_bytes,
            deficit_bytes: view.deficit_bytes,
            remaining_free_bytes: view.remaining_free_bytes,
        },
        style,
    );
    if let Some(absorber) = view.absorber_required_bytes {
        let _ = writeln!(
            out,
            "{}",
            style.kv(
                "SSD Absorber",
                &style.colored(&format_bytes_human(absorber), Tone::Warn)
            )
        );
    }
    out.trim_end().to_string()
}

pub(crate) struct RebalanceTierTtyRow<'a> {
    pub(crate) path: &'a str,
    pub(crate) role: &'a str,
    pub(crate) priority: i32,
    pub(crate) size_bytes: u64,
    pub(crate) used_bytes: u64,
}

pub(crate) struct RebalancePlanTtyView<'a> {
    pub(crate) safe: bool,
    pub(crate) reason: &'a str,
    pub(crate) would_change: bool,
    pub(crate) target_path: &'a str,
    pub(crate) target_swap_fs_id: &'a str,
    pub(crate) target_dev: &'a str,
    pub(crate) target_priority: i32,
    pub(crate) target_size_bytes: u64,
    pub(crate) target_used_bytes: u64,
    pub(crate) higher_tiers: &'a [RebalanceTierTtyRow<'a>],
    pub(crate) available_bytes: u64,
    pub(crate) remaining_swap_free_bytes: u64,
    pub(crate) reserve_bytes: u64,
    pub(crate) margin_bytes: u64,
    pub(crate) required_bytes: u64,
    pub(crate) deficit_bytes: u64,
}

pub(crate) fn format_rebalance_plan_tty(
    view: &RebalancePlanTtyView<'_>,
    style: TtyStyle,
) -> String {
    let mut out = String::new();
    let (badge, tone) = if view.safe {
        ("SAFE", Tone::Ok)
    } else {
        ("BLOCKED", Tone::Err)
    };
    let _ = writeln!(
        out,
        "{}",
        style.header("RamShared Swap Rebalance Plan (Read-Only)", badge, tone)
    );
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Verdict",
            &format!("{}  would_change={}", view.reason, view.would_change)
        )
    );
    let _ = writeln!(out, "\n{}", style.section("Fallback Target"));
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Device",
            &format!(
                "{}  {}  {}",
                style.bold(view.target_path),
                style.dim(&format!("dev={}", view.target_dev)),
                style.dim(&format!("prio={}", view.target_priority))
            )
        )
    );
    let _ = writeln!(out, "{}", style.kv("UUID", view.target_swap_fs_id));
    let _ = writeln!(
        out,
        "{}",
        style.kv(
            "Usage",
            &format!(
                "{} / {} ({})",
                format_bytes_human(view.target_used_bytes),
                format_bytes_human(view.target_size_bytes),
                pct_label(view.target_used_bytes, view.target_size_bytes)
            )
        )
    );
    if !view.higher_tiers.is_empty() {
        let _ = writeln!(out, "\n{}", style.section("Higher Tiers"));
        for tier in view.higher_tiers {
            let _ = writeln!(
                out,
                "{}",
                style.kv(
                    tier.role,
                    &format!(
                        "{}  {} / {}  {}",
                        tier.path,
                        format_bytes_human(tier.used_bytes),
                        format_bytes_human(tier.size_bytes),
                        style.dim(&format!("prio={}", tier.priority))
                    )
                )
            );
        }
    }
    write_headroom_budget(
        &mut out,
        "Headroom Budget",
        &HeadroomBudgetLines {
            available_bytes: view.available_bytes,
            required_bytes: view.required_bytes,
            reserve_bytes: view.reserve_bytes,
            margin_bytes: view.margin_bytes,
            deficit_bytes: view.deficit_bytes,
            remaining_free_bytes: view.remaining_swap_free_bytes,
        },
        style,
    );
    out.trim_end().to_string()
}
