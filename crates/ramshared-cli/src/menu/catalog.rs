// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/menu/catalog.rs
//! Static, closed catalog of commands exposed by `ramshared menu`.
//!
//! Every entry binds to a typed [`MenuAction`] variant with a unique,
//! non-reserved letter hotkey and explicit safety posture. No arbitrary shell
//! command strings exist anywhere in this table.

use crate::monitor::Language;

/// Navigation and control keys reserved in `Browse` mode; never used as item hotkeys.
#[cfg(test)]
const RESERVED_KEYS: &[char] = &['j', 'k', 'q', 'l', '/', 'r', 'y', 'n'];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MenuCategory {
    Observe,
    Diagnostics,
    Operations,
    Maintenance,
}

impl MenuCategory {
    pub(crate) fn label(self, lang: Language) -> &'static str {
        match (self, lang) {
            (Self::Observe, Language::En) => "Observe",
            (Self::Observe, Language::PtBr) => "Monitorar",
            (Self::Diagnostics, Language::En) => "Diagnose",
            (Self::Diagnostics, Language::PtBr) => "Diagnosticar",
            (Self::Operations, Language::En) => "Operate",
            (Self::Operations, Language::PtBr) => "Operar",
            (Self::Maintenance, Language::En) => "System",
            (Self::Maintenance, Language::PtBr) => "Sistema",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MenuSafety {
    ReadOnly,
    Interactive,
    MutatingConfirm,
}

impl MenuSafety {
    pub(crate) fn badge(self, lang: Language) -> &'static str {
        match (self, lang) {
            (Self::ReadOnly, Language::En) => "READ",
            (Self::ReadOnly, Language::PtBr) => "LEITURA",
            (Self::Interactive, _) => "TUI",
            (Self::MutatingConfirm, Language::En) => "CONFIRM",
            (Self::MutatingConfirm, Language::PtBr) => "CONFIRMAR",
        }
    }

    pub(crate) fn needs_pause(self) -> bool {
        !matches!(self, Self::Interactive)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MenuAction {
    Top,
    Status,
    MonitorCompact,
    Check,
    Doctor,
    ServiceStatus,
    RecoverStatus,
    ConfigShow,
    ConfigPlan,
    DownPlan,
    AutoUpdateStatus,
    BuildInfo,
    Help,
    StressDemo,
    Down,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MenuItem {
    pub(crate) hotkey: char,
    pub(crate) action: MenuAction,
    pub(crate) category: MenuCategory,
    pub(crate) safety: MenuSafety,
    pub(crate) requires_root: bool,
    pub(crate) title_en: &'static str,
    pub(crate) title_pt: &'static str,
    pub(crate) summary_en: &'static str,
    pub(crate) summary_pt: &'static str,
    pub(crate) detail_en: &'static str,
    pub(crate) detail_pt: &'static str,
    pub(crate) when_en: &'static str,
    pub(crate) when_pt: &'static str,
    pub(crate) command_preview: &'static str,
}

impl MenuItem {
    pub(crate) fn title(&self, lang: Language) -> &'static str {
        match lang {
            Language::En => self.title_en,
            Language::PtBr => self.title_pt,
        }
    }

    pub(crate) fn summary(&self, lang: Language) -> &'static str {
        match lang {
            Language::En => self.summary_en,
            Language::PtBr => self.summary_pt,
        }
    }

    pub(crate) fn detail(&self, lang: Language) -> &'static str {
        match lang {
            Language::En => self.detail_en,
            Language::PtBr => self.detail_pt,
        }
    }

    pub(crate) fn when(&self, lang: Language) -> &'static str {
        match lang {
            Language::En => self.when_en,
            Language::PtBr => self.when_pt,
        }
    }
}

pub(crate) const MENU_ITEMS: &[MenuItem] = &[
    MenuItem {
        hotkey: 't',
        action: MenuAction::Top,
        category: MenuCategory::Observe,
        safety: MenuSafety::Interactive,
        requires_root: false,
        title_en: "Live Dashboard (top)",
        title_pt: crate::monitor::pt_br::TOP_TITLE,
        summary_en: "Real-time RAM, ZRAM, GPU VRAM cache and SSD tiers",
        summary_pt: crate::monitor::pt_br::TOP_SUMMARY,
        detail_en: "Opens the live RamShared telemetry TUI in the active language. Watch Tier 1 ZRAM compression, Tier 2 GPU VRAM cache residency, Tier 3 SSD spill and PSI stalls in real time. Keys inside: [p] pressure, [d] details, [?] glossary, [l] language, [q] return here.",
        detail_pt: crate::monitor::pt_br::TOP_DETAIL,
        when_en: "Keep open during heavy workloads, installation, or stress runs to monitor live RAM/VRAM/SSD behavior.",
        when_pt: crate::monitor::pt_br::TOP_WHEN,
        command_preview: "ramshared top",
    },
    MenuItem {
        hotkey: 's',
        action: MenuAction::Status,
        category: MenuCategory::Observe,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Cascade Status",
        title_pt: crate::monitor::pt_br::STATUS_TITLE,
        summary_en: "Health verdict, active tiers, daemon PID and swap table",
        summary_pt: crate::monitor::pt_br::STATUS_SUMMARY,
        detail_en: "Prints a clean, human-readable health summary: overall verdict, protection phase, GPU VRAM cache state and headroom, all 3 active tiers (ZRAM, VRAM/origin, disk fallback), spill pump counters and the live kernel swap table. Read-only; makes zero changes.",
        detail_pt: crate::monitor::pt_br::STATUS_DETAIL,
        when_en: "Run anytime for a quick one-screen health verification after boot, install, or upgrades.",
        when_pt: crate::monitor::pt_br::STATUS_WHEN,
        command_preview: "ramshared status",
    },
    MenuItem {
        hotkey: 'm',
        action: MenuAction::MonitorCompact,
        category: MenuCategory::Observe,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Compact Snapshot",
        title_pt: crate::monitor::pt_br::MONITOR_COMPACT_TITLE,
        summary_en: "Single one-shot telemetry frame without entering TUI",
        summary_pt: crate::monitor::pt_br::MONITOR_COMPACT_SUMMARY,
        detail_en: "Samples one compact plain-text telemetry line with host RAM, swap usage, GPU cache residency and latency, then returns immediately. Ideal for quick spot-checks or pasting into an issue report.",
        detail_pt: crate::monitor::pt_br::MONITOR_COMPACT_DETAIL,
        when_en: "Use for instant single-line checks or sharing live telemetry in logs and bug reports.",
        when_pt: crate::monitor::pt_br::MONITOR_COMPACT_WHEN,
        command_preview: "ramshared monitor --compact --once",
    },
    MenuItem {
        hotkey: 'c',
        action: MenuAction::Check,
        category: MenuCategory::Diagnostics,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Preflight Check",
        title_pt: crate::monitor::pt_br::CHECK_TITLE,
        summary_en: "Verify kernel modules, GPU CUDA/dxg, sysctl and budget",
        summary_pt: crate::monitor::pt_br::CHECK_SUMMARY,
        detail_en: "Audits Linux/WSL2 readiness across SWAP, IO_URING, NBD, ZRAM, /dev/dxg, libcuda, nvidia-smi, VM sysctl parameters and published GPU VRAM admission headroom. Use before installation or after a kernel/driver update.",
        detail_pt: crate::monitor::pt_br::CHECK_DETAIL,
        when_en: "Run before first-time install or after updating WSL2 kernel, NVIDIA drivers, or Windows.",
        when_pt: crate::monitor::pt_br::CHECK_WHEN,
        command_preview: "ramshared check",
    },
    MenuItem {
        hotkey: 'o',
        action: MenuAction::Doctor,
        category: MenuCategory::Diagnostics,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "System Doctor",
        title_pt: crate::monitor::pt_br::DOCTOR_TITLE,
        summary_en: "Preflight report plus actionable remediation guidance",
        summary_pt: crate::monitor::pt_br::DOCTOR_SUMMARY,
        detail_en: "Runs the full preflight audit and appends prioritized, actionable next steps tailored to your detected Linux/WSL2 platform, GPU transport and active cascade posture. Read-only.",
        detail_pt: crate::monitor::pt_br::DOCTOR_DETAIL,
        when_en: "Run when `status` or `check` shows a warning and you want exact remediation steps.",
        when_pt: crate::monitor::pt_br::DOCTOR_WHEN,
        command_preview: "ramshared doctor",
    },
    MenuItem {
        hotkey: 'v',
        action: MenuAction::ServiceStatus,
        category: MenuCategory::Diagnostics,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Boot Service Policy",
        title_pt: crate::monitor::pt_br::SERVICE_STATUS_TITLE,
        summary_en: "Inspect systemd boot-policy state for cascade units",
        summary_pt: crate::monitor::pt_br::SERVICE_STATUS_SUMMARY,
        detail_en: "Queries whether ramshared-cascade, ramshared-supervisor and ramshared-host-gate are enabled to start automatically at boot. Pure read-only check; never starts, stops or edits units.",
        detail_pt: crate::monitor::pt_br::SERVICE_STATUS_DETAIL,
        when_en: "Confirm whether the 3-tier cascade is enrolled to start automatically on WSL2/Linux boot.",
        when_pt: crate::monitor::pt_br::SERVICE_STATUS_WHEN,
        command_preview: "ramshared service status",
    },
    MenuItem {
        hotkey: 'e',
        action: MenuAction::RecoverStatus,
        category: MenuCategory::Diagnostics,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Recovery Ledger",
        title_pt: crate::monitor::pt_br::RECOVER_STATUS_TITLE,
        summary_en: "Check paused workloads and recovery ledger state",
        summary_pt: crate::monitor::pt_br::RECOVER_STATUS_SUMMARY,
        detail_en: "Reads the workload supervisor recovery ledger to report whether any managed process group was paused under severe pressure or is awaiting operator resume. Read-only.",
        detail_pt: crate::monitor::pt_br::RECOVER_STATUS_DETAIL,
        when_en: "Inspect after a severe memory-pressure event to see if the supervisor paused any workload.",
        when_pt: crate::monitor::pt_br::RECOVER_STATUS_WHEN,
        command_preview: "ramshared recover --status",
    },
    MenuItem {
        hotkey: 'g',
        action: MenuAction::ConfigShow,
        category: MenuCategory::Operations,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Show Resource Config",
        title_pt: crate::monitor::pt_br::CONFIG_SHOW_TITLE,
        summary_en: "Display active RAM, ZRAM and VRAM resource profile",
        summary_pt: crate::monitor::pt_br::CONFIG_SHOW_SUMMARY,
        detail_en: "Displays the active RamShared resource configuration profile, configured ZRAM and VRAM lease limits, safety cushions and detected hardware sizing boundaries. Read-only.",
        detail_pt: crate::monitor::pt_br::CONFIG_SHOW_DETAIL,
        when_en: "Review active ZRAM size, VRAM safety floor, and discovered SSD origin paths.",
        when_pt: crate::monitor::pt_br::CONFIG_SHOW_WHEN,
        command_preview: "ramshared config show",
    },
    MenuItem {
        hotkey: 'f',
        action: MenuAction::ConfigPlan,
        category: MenuCategory::Operations,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Resource Config Plan",
        title_pt: crate::monitor::pt_br::CONFIG_PLAN_TITLE,
        summary_en: "Dry-run resource sizing plan without applying changes",
        summary_pt: crate::monitor::pt_br::CONFIG_PLAN_SUMMARY,
        detail_en: "Computes a dry-run hardware sizing recommendation for ZRAM capacity, GPU VRAM cache lease and safety headroom based on current host memory and GPU inventory. Writes nothing to disk.",
        detail_pt: crate::monitor::pt_br::CONFIG_PLAN_DETAIL,
        when_en: "Preview recommended tier sizes before changing RAM allocation, GPU hardware, or SSD sink.",
        when_pt: crate::monitor::pt_br::CONFIG_PLAN_WHEN,
        command_preview: "ramshared config plan",
    },
    MenuItem {
        hotkey: 'p',
        action: MenuAction::DownPlan,
        category: MenuCategory::Operations,
        safety: MenuSafety::ReadOnly,
        requires_root: true,
        title_en: "Teardown Plan (down --plan)",
        title_pt: crate::monitor::pt_br::DOWN_PLAN_TITLE,
        summary_en: "Read-only swapoff headroom check before stopping tiers",
        summary_pt: crate::monitor::pt_br::DOWN_PLAN_SUMMARY,
        detail_en: "Computes exact available RAM, safety reserve, margin and any deficit to prove whether `ramshared down` can drain swap cleanly without risking OOM or hang. Requires root to inspect the lifecycle binding.",
        detail_pt: crate::monitor::pt_br::DOWN_PLAN_DETAIL,
        when_en: "Always check before running [x] Ordered Teardown on a busy host with active swap pages.",
        when_pt: crate::monitor::pt_br::DOWN_PLAN_WHEN,
        command_preview: "ramshared down --plan",
    },
    MenuItem {
        hotkey: 'b',
        action: MenuAction::StressDemo,
        category: MenuCategory::Operations,
        safety: MenuSafety::MutatingConfirm,
        requires_root: false,
        title_en: "Bounded Stress Demo",
        title_pt: crate::monitor::pt_br::STRESS_DEMO_TITLE,
        summary_en: "Short bounded memory ramp (20%->35%, 512 MiB floor)",
        summary_pt: crate::monitor::pt_br::STRESS_DEMO_SUMMARY,
        detail_en: "Runs a short, bounded memory allocation ramp (20% to 35% in 5% steps, 5s hold, 3s drain) with a strict 512 MiB free-RAM safety floor to exercise compression and telemetry safely. Requires [y] confirmation.",
        detail_pt: crate::monitor::pt_br::STRESS_DEMO_DETAIL,
        when_en: "Validate live ZRAM compression, GPU VRAM cache hits, and zero-corruption SHA-256 readback.",
        when_pt: crate::monitor::pt_br::STRESS_DEMO_WHEN,
        command_preview: "ramshared stress --start 20 --target 35 --step 5 --hold-sec 5 --drain-sec 3 --min-ram-mb 512",
    },
    MenuItem {
        hotkey: 'x',
        action: MenuAction::Down,
        category: MenuCategory::Operations,
        safety: MenuSafety::MutatingConfirm,
        requires_root: true,
        title_en: "Ordered Teardown (down)",
        title_pt: crate::monitor::pt_br::DOWN_TITLE,
        summary_en: "Swapoff-first ordered stop of all managed cascade tiers",
        summary_pt: crate::monitor::pt_br::DOWN_SUMMARY,
        detail_en: "Performs safe swapoff-first drain of all managed swap devices before stopping ramsharedd to prevent ghost swap hangs. Always inspect [p] Teardown Plan first. Requires root and [y] confirmation.",
        detail_pt: crate::monitor::pt_br::DOWN_DETAIL,
        when_en: "Stop the cascade cleanly before maintenance, manual uninstall, or SSD reconfiguration.",
        when_pt: crate::monitor::pt_br::DOWN_WHEN,
        command_preview: "ramshared down",
    },
    MenuItem {
        hotkey: 'u',
        action: MenuAction::AutoUpdateStatus,
        category: MenuCategory::Maintenance,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Auto-Update Status",
        title_pt: crate::monitor::pt_br::AUTO_UPDATE_STATUS_TITLE,
        summary_en: "Show signed bundle updater policy and active release",
        summary_pt: crate::monitor::pt_br::AUTO_UPDATE_STATUS_SUMMARY,
        detail_en: "Reports the installed release identity, OpenPGP-signed bundle updater timer posture and any pending staged update state without downloading packages or restarting services.",
        detail_pt: crate::monitor::pt_br::AUTO_UPDATE_STATUS_DETAIL,
        when_en: "Verify OpenPGP release signing policy and check whether a newer signed release is staged.",
        when_pt: crate::monitor::pt_br::AUTO_UPDATE_STATUS_WHEN,
        command_preview: "ramshared install --auto-update --status",
    },
    MenuItem {
        hotkey: 'i',
        action: MenuAction::BuildInfo,
        category: MenuCategory::Maintenance,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Version & Build Info",
        title_pt: crate::monitor::pt_br::BUILD_INFO_TITLE,
        summary_en: "Print binary version, git commit and provenance metadata",
        summary_pt: crate::monitor::pt_br::BUILD_INFO_SUMMARY,
        detail_en: "Prints exact semantic release version, target triple, git commit and build provenance metadata. Use to verify BINARY_MATCH between installed CLI and running daemon.",
        detail_pt: crate::monitor::pt_br::BUILD_INFO_DETAIL,
        when_en: "Audit exact installed version, commit hash, and binary provenance after an upgrade.",
        when_pt: crate::monitor::pt_br::BUILD_INFO_WHEN,
        command_preview: "ramshared --build-info",
    },
    MenuItem {
        hotkey: 'h',
        action: MenuAction::Help,
        category: MenuCategory::Maintenance,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Full CLI Reference",
        title_pt: crate::monitor::pt_br::HELP_TITLE,
        summary_en: "Print the static `ramshared --help` synopsis",
        summary_pt: crate::monitor::pt_br::HELP_SUMMARY,
        detail_en: "Prints the complete, parser-verified reference of all RamShared subcommands, flags and lifecycle workflows for scripting, systemd units and non-interactive automation.",
        detail_pt: crate::monitor::pt_br::HELP_DETAIL,
        when_en: "Look up exact CLI flags for shell scripts, CI pipelines, or systemd unit files.",
        when_pt: crate::monitor::pt_br::HELP_WHEN,
        command_preview: "ramshared --help",
    },
];

pub(crate) fn filter_indices(query: &str) -> Vec<usize> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return (0..MENU_ITEMS.len()).collect();
    }
    MENU_ITEMS
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.hotkey.to_string() == needle
                || item.title_en.to_ascii_lowercase().contains(&needle)
                || item.title_pt.to_ascii_lowercase().contains(&needle)
                || item.summary_en.to_ascii_lowercase().contains(&needle)
                || item.summary_pt.to_ascii_lowercase().contains(&needle)
                || item.command_preview.to_ascii_lowercase().contains(&needle)
                || item
                    .category
                    .label(Language::En)
                    .to_ascii_lowercase()
                    .contains(&needle)
                || item
                    .category
                    .label(Language::PtBr)
                    .to_ascii_lowercase()
                    .contains(&needle)
        })
        .map(|(index, _)| index)
        .collect()
}

pub(crate) fn find_by_hotkey(hotkey: char) -> Option<usize> {
    let key = hotkey.to_ascii_lowercase();
    MENU_ITEMS.iter().position(|item| item.hotkey == key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn catalog_hotkeys_are_unique_and_non_reserved() {
        let mut seen = HashSet::new();
        for item in MENU_ITEMS {
            assert!(
                item.hotkey.is_ascii_lowercase(),
                "hotkey {} must be lowercase ASCII",
                item.hotkey
            );
            assert!(
                !RESERVED_KEYS.contains(&item.hotkey),
                "hotkey {} collides with RESERVED_KEYS",
                item.hotkey
            );
            assert!(
                seen.insert(item.hotkey),
                "duplicate menu hotkey: {}",
                item.hotkey
            );
            assert!(!item.title(Language::En).is_empty());
            assert!(!item.title(Language::PtBr).is_empty());
            assert!(!item.summary(Language::En).is_empty());
            assert!(!item.summary(Language::PtBr).is_empty());
            assert!(!item.detail(Language::En).is_empty());
            assert!(!item.detail(Language::PtBr).is_empty());
            assert!(!item.when(Language::En).is_empty());
            assert!(!item.when(Language::PtBr).is_empty());
            assert!(!item.safety.badge(Language::En).is_empty());
            assert!(!item.safety.badge(Language::PtBr).is_empty());
        }
        assert_eq!(find_by_hotkey('T'), Some(0));
        assert_eq!(find_by_hotkey('z'), None);
        assert!(!MenuSafety::Interactive.needs_pause());
        assert!(MenuSafety::ReadOnly.needs_pause());
        assert!(MenuSafety::MutatingConfirm.needs_pause());
    }

    #[test]
    fn catalog_filter_matches_en_pt_and_command_preview_safely() {
        assert_eq!(filter_indices("").len(), MENU_ITEMS.len());
        let pt_matches = filter_indices("desligamento");
        assert!(pt_matches.iter().any(|&i| MENU_ITEMS[i].hotkey == 'p'));
        assert!(pt_matches.iter().any(|&i| MENU_ITEMS[i].hotkey == 'x'));

        let cmd_matches = filter_indices("--auto-update");
        assert_eq!(cmd_matches.len(), 1);
        assert_eq!(MENU_ITEMS[cmd_matches[0]].hotkey, 'u');

        assert!(filter_indices("definitely-no-such-command-xyz").is_empty());
    }
}
