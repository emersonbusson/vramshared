// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/dashboard/lifecycle.rs
//! Lifecycle presentation for `ramshared top` before, during and after install.
//!
//! The classifier is fail-closed: a calm, non-live view is chosen only when
//! calm, non-live view is chosen only when every tier is verifiably `OFF`, no
//! daemon is alive, no managed swap or ghost exists and the sample is fresh.
//! Anything uncertain stays [`LifecyclePresentation::Live`], whose rendering
//! (including red `BLOCKED`) is untouched.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use serde_json::Value;

use super::super::classify::observation_sample_is_stale;
use super::super::i18n::Language;
use super::super::model::{MemoryScope, Observation};
use super::super::render::DashboardMetadata;
use super::operation_banner::has_active_operation;
use super::pick;
use crate::operation_progress::OperationKind;

/// The one status word every tier publishes when it is cleanly stopped.
const TIER_OFF: &str = "OFF";
/// Managed swap tiers whose occupancy proves the cascade still holds pages.
const MANAGED_SWAP_TIERS: [&str; 2] = ["zram", "vram"];
/// Status keys whose non-`OFF` value means some tier is (or may be) live.
const TIER_STATE_KEYS: [&str; 3] = ["protection_state", "origin_state", "cache_state"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LifecyclePresentation {
    /// A CLI operation (install, startup, teardown, stress...) is running.
    ActiveOperation { cascade_live: bool },
    /// No release is installed and nothing is running.
    NotInstalled,
    /// A release is installed and every tier is cleanly stopped.
    Standby,
    /// WSL cannot admit a new NBD tier even after a clean boot.
    WslStandby,
    /// Live product (healthy or faulted): the existing fail-closed views.
    Live,
}

impl LifecyclePresentation {
    /// Whether the GPU/cache panels should show calm guidance instead of
    /// live telemetry rows that would all read "not measured".
    pub(super) fn calm_panels(self) -> bool {
        !matches!(
            self,
            Self::Live | Self::ActiveOperation { cascade_live: true }
        )
    }
}

pub(super) fn classify_lifecycle(
    observation: &Observation,
    metadata: &DashboardMetadata,
) -> LifecyclePresentation {
    // A stopped tier can still have a latched fault. Do not offer startup
    // commands or readiness claims in the GPU and cache panels.
    if observation
        .string("hardware_health")
        .starts_with("refused_")
    {
        return LifecyclePresentation::Live;
    }
    let cascade_live = is_cascade_live(observation);
    if has_active_operation(observation) {
        return LifecyclePresentation::ActiveOperation { cascade_live };
    }
    let has_health_errors = observation
        .value("health_errors")
        .and_then(Value::as_array)
        .is_some_and(|errors| !errors.is_empty());
    if cascade_live
        || observation_sample_is_stale(observation)
        || observation.bool_value("ghost") == Some(true)
        || has_health_errors
    {
        return LifecyclePresentation::Live;
    }
    match metadata.release_installed {
        None => return LifecyclePresentation::Live,
        Some(false) => return LifecyclePresentation::NotInstalled,
        Some(true) => {}
    }
    match observation.memory_scope {
        MemoryScope::LinuxHost => LifecyclePresentation::Standby,
        MemoryScope::Wsl | MemoryScope::Wsl2 => LifecyclePresentation::WslStandby,
    }
}

/// Fail-closed liveness: only an exact `OFF` on every tier counts as stopped.
fn is_cascade_live(observation: &Observation) -> bool {
    TIER_STATE_KEYS
        .iter()
        .any(|key| observation.string(key) != TIER_OFF)
        || observation.daemon_alive() == Some(true)
        || has_managed_swap_tier(observation)
}

fn has_managed_swap_tier(observation: &Observation) -> bool {
    let Some(tiers) = observation.value("tiers") else {
        return false;
    };
    MANAGED_SWAP_TIERS.iter().any(|name| {
        tiers
            .get(name)
            .and_then(|tier| tier.get("size_kib"))
            .and_then(Value::as_u64)
            .is_some_and(|size| size > 0)
    })
}

/// Header verdict word, cause and color for a non-live or draining lifecycle state.
pub(super) fn header_verdict(
    observation: &Observation,
    presentation: LifecyclePresentation,
    language: Language,
) -> Option<(&'static str, &'static str, Color)> {
    match presentation {
        LifecyclePresentation::NotInstalled => Some((
            pick(
                language,
                "NOT INSTALLED",
                crate::monitor::pt_br::NOT_INSTALLED,
            ),
            pick(
                language,
                "setup required",
                crate::monitor::pt_br::SETUP_REQUIRED,
            ),
            Color::Cyan,
        )),
        LifecyclePresentation::Standby | LifecyclePresentation::WslStandby => Some((
            pick(language, "STANDBY", "EM ESPERA"),
            pick(language, "cascade stopped", "cascata parada"),
            Color::Yellow,
        )),
        LifecyclePresentation::ActiveOperation {
            cascade_live: false,
        } => Some((
            pick(language, "IN PROGRESS", "EM ANDAMENTO"),
            pick(
                language,
                "operation running",
                crate::monitor::pt_br::OPERATION_RUNNING,
            ),
            Color::Cyan,
        )),
        // Intentional teardown/install drain on a live cascade shows a calm
        // yellow/cyan header instead of red BLOCKED (unless ghost/stale).
        // Stress/benchmark/rebalance always keep their strict fail-closed verdict.
        LifecyclePresentation::ActiveOperation { cascade_live: true } => {
            if observation.bool_value("ghost") == Some(true)
                || observation_sample_is_stale(observation)
            {
                return None;
            }
            let kind = observation.operation_progress.as_ref()?.kind;
            match kind {
                OperationKind::Teardown | OperationKind::SwapDrain => Some((
                    pick(language, "STOPPING", "PARANDO"),
                    pick(
                        language,
                        "draining swap safely",
                        "drenando swap com segurança",
                    ),
                    Color::Yellow,
                )),
                OperationKind::SetupInstall | OperationKind::ReleaseInstall => Some((
                    pick(language, "UPGRADING", "ATUALIZANDO"),
                    pick(
                        language,
                        "quiescing cascade safely",
                        "pausando cascata com segurança",
                    ),
                    Color::Cyan,
                )),
                _ => None,
            }
        }
        LifecyclePresentation::Live => None,
    }
}

/// A refusal overrides activation advice even after the swap row disappears.
pub(super) fn footer_lines(
    presentation: LifecyclePresentation,
    language: Language,
    hardware: &str,
) -> Option<(&'static str, &'static str)> {
    if hardware.starts_with("refused_") {
        let now = match hardware {
            "refused_mce" | "refused_sigbus" => pick(
                language,
                "NOW Processes may still exit with SIGBUS after swap removal.",
                crate::monitor::pt_br::MEMORY_FAULT_STATUS,
            ),
            _ => pick(
                language,
                "NOW Tier activation blocked by the health check.",
                crate::monitor::pt_br::REFUSED_STATUS,
            ),
        };
        return Some((
            now,
            pick(
                language,
                "ACTION Save your work. Review the kernel log before reactivation.",
                crate::monitor::pt_br::REFUSED_ACTION,
            ),
        ));
    }
    match presentation {
        LifecyclePresentation::NotInstalled => Some((
            pick(
                language,
                "NOW RamShared is not installed yet — guest RAM and baseline swap are monitored live.",
                crate::monitor::pt_br::PREINSTALL_STATUS,
            ),
            pick(
                language,
                "ACTION Run 'ramshared menu' or 'sudo ramshared install --plan' to set up.",
                crate::monitor::pt_br::SETUP_ACTION,
            ),
        )),
        LifecyclePresentation::WslStandby => Some((
            pick(
                language,
                "NOW NBD swap is disabled on WSL. Losing the peer can make pages unreadable.",
                crate::monitor::pt_br::WSL_NBD_STATUS,
            ),
            pick(
                language,
                "ACTION Check active swap with 'swapon --show'. Leave existing devices in place.",
                crate::monitor::pt_br::WSL_NBD_ACTION,
            ),
        )),
        LifecyclePresentation::Standby => Some((
            pick(
                language,
                "NOW Standby — RamShared is installed and all 3 tiers are cleanly stopped.",
                "AGORA Em espera — RamShared instalado e os 3 tiers parados com segurança.",
            ),
            pick(
                language,
                "ACTION Run 'ramshared menu' or 'sudo systemctl start ramshared-cascade' to activate.",
                crate::monitor::pt_br::START_ACTION,
            ),
        )),
        LifecyclePresentation::ActiveOperation {
            cascade_live: false,
        } => Some((
            "",
            pick(
                language,
                "ACTION Wait for the operation to finish — press [q] to leave the monitor.",
                crate::monitor::pt_br::WAIT_ACTION,
            ),
        )),
        _ => None,
    }
}

/// Replacement for memory-panel rows that only exist once the cascade runs.
pub(super) fn idle_memory_row(language: Language, row: IdleRow) -> &'static str {
    match row {
        IdleRow::HostBridge => pick(
            language,
            " HOST WINDOWS: available after install (host bridge)",
            " WINDOWS (host): disponível após instalar (ponte do host)",
        ),
        IdleRow::Compression => pick(
            language,
            " Idle — ZRAM compression starts with the cascade",
            " Inativo — compressão ZRAM inicia com a cascata",
        ),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum IdleRow {
    HostBridge,
    Compression,
}

fn heading(text: &'static str) -> Line<'static> {
    Line::from(Span::styled(
        text,
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ))
}

fn command(text: &'static str) -> Line<'static> {
    Line::from(Span::styled(text, Style::default().fg(Color::Green)))
}

fn plain(text: &'static str) -> Line<'static> {
    Line::from(Span::styled(text, Style::default().fg(Color::Gray)))
}

/// Calm GPU panel: readiness guidance instead of a column of "not measured".
pub(super) fn draw_calm_gpu(
    frame: &mut Frame<'_>,
    area: Rect,
    presentation: LifecyclePresentation,
    detected_gpu: Option<&super::gpu_status::DetectedGpuSummary>,
    host_wddm_gpu: Option<&super::host_wddm_gpu::HostWddmGpuSample>,
    language: Language,
) {
    let status = match presentation {
        LifecyclePresentation::WslStandby => pick(
            language,
            " VRAM cache: stopped (WSL NBD disabled)",
            crate::monitor::pt_br::WSL_CACHE_STOPPED,
        ),
        LifecyclePresentation::Standby => pick(
            language,
            " VRAM cache: stopped (ready to start)",
            " Cache VRAM: parado (pronto para iniciar)",
        ),
        LifecyclePresentation::ActiveOperation { .. } => pick(
            language,
            " VRAM cache: waiting for the operation",
            crate::monitor::pt_br::CACHE_WAITING,
        ),
        _ => pick(
            language,
            " VRAM cache: awaiting installation",
            " Cache VRAM: aguardando instalação",
        ),
    };
    let mut lines = vec![heading(status)];
    if let Some(detected) = detected_gpu {
        lines.extend(super::gpu_status::detected_gpu_lines_for_state(
            detected, true, language,
        ));
    }
    if let Some(sample) =
        host_wddm_gpu.filter(|sample| sample.is_fresh_at(std::time::Instant::now()))
    {
        let inner_width = usize::from(area.width.saturating_sub(2));
        lines.extend(super::gpu_status::host_wddm_gpu_lines(
            sample,
            detected_gpu,
            language,
            inner_width,
        ));
        let budget_rows = usize::from(area.height.saturating_sub(lines.len() as u16 + 5)).min(2);
        lines.extend(
            super::gpu_status::host_wddm_process_rows(sample, language, budget_rows)
                .into_iter()
                .map(Line::from),
        );
    }
    lines.extend([
        plain(pick(
            language,
            " GPU budget and busy time appear automatically",
            " Orçamento e uso da GPU aparecem sozinhos",
        )),
        plain(pick(
            language,
            " once the cache worker starts.",
            " quando o worker de cache iniciar.",
        )),
        Line::from(""),
        command(pick(
            language,
            " $ ramshared check   → GPU & disk readiness",
            " $ ramshared check   → prontidão de GPU e disco",
        )),
    ]);
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL).title(" GPU "))
            .wrap(Wrap { trim: false }),
        area,
    );
}

/// Calm cache panel: explains the 3-tier cascade and the next steps.
pub(super) fn draw_calm_cache(
    frame: &mut Frame<'_>,
    area: Rect,
    presentation: LifecyclePresentation,
    language: Language,
) {
    let title = pick(
        language,
        " ORIGIN CACHE (VRAM) ",
        " CACHE DE ORIGEM (VRAM) ",
    );
    let block = Block::default().borders(Borders::ALL).title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .split(inner);
    let left = vec![
        heading(pick(language, " HOW IT WORKS", " COMO FUNCIONA")),
        plain(pick(
            language,
            " Tier 1  ZRAM      compressed RAM (fastest)",
            " Tier 1  ZRAM      RAM comprimida (mais rápido)",
        )),
        plain(pick(
            language,
            " Tier 2  GPU VRAM  read cache over the SSD origin",
            " Tier 2  GPU VRAM  cache de leitura sobre a origem SSD",
        )),
        plain(pick(
            language,
            " Tier 3  SSD       authoritative origin",
            " Tier 3  SSD       origem autoritativa",
        )),
        Line::from(""),
        plain(pick(
            language,
            " Hits, codec ratio and capacity appear here live.",
            " Acertos, taxa do codec e capacidade aparecem aqui.",
        )),
    ];
    frame.render_widget(Paragraph::new(left).wrap(Wrap { trim: false }), columns[0]);
    frame.render_widget(
        Paragraph::new(next_steps(presentation, language)).wrap(Wrap { trim: false }),
        columns[1],
    );
}

fn next_steps(presentation: LifecyclePresentation, language: Language) -> Vec<Line<'static>> {
    let mut lines = vec![heading(pick(language, " NEXT STEPS", " PRÓXIMOS PASSOS"))];
    match presentation {
        LifecyclePresentation::WslStandby => {
            lines.push(command(" $ swapon --show"));
            lines.push(command(" $ ramshared status"));
        }
        LifecyclePresentation::Standby => {
            lines.push(command(" $ ramshared menu"));
            lines.push(command(" $ sudo systemctl start ramshared-cascade"));
        }
        LifecyclePresentation::ActiveOperation { .. } => lines.push(plain(pick(
            language,
            " Progress is shown in the banner above.",
            " O progresso aparece no banner acima.",
        ))),
        _ => {
            lines.push(command(" $ ramshared check"));
            lines.push(command(" $ ramshared menu"));
            lines.push(command(" $ sudo ramshared install --plan"));
        }
    }
    lines
}

#[cfg(test)]
mod tests;
