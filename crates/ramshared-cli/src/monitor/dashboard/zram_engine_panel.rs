// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/dashboard/zram_engine_panel.rs
//! Detailed ZRAM compression, spill-pump, and cascade-capabilities panel shown
//! in `ramshared top` whenever no GPU VRAM cache surface or history is active
//! (e.g. integrated-GPU/UMA hosts, CPU-only VMs, or origin-only deployments).

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

use super::super::i18n::{Language, reason_label, status_label, text};
use super::super::model::Observation;
use super::super::render::{DashHistory, make_tier_bar};
use super::cache_panel::CacheSnapshot;
use super::{KIB, fmt_bytes, pick, sparkline, state_lane};

const ZRAM_PAGE_BYTES: u64 = 4096;
const ZRAM_BAR_WIDTH: u64 = 18;
const ZRAM_CPU_SPARK_WIDTH: usize = 12;
const STATE_LANE_WIDTH: usize = 40;
const LEFT_COLUMN_PCT: u16 = 62;
const GUTTER_COLS: u16 = 2;
const MS_PER_SEC_F64: f64 = 1000.0;
const US_PER_MS_F64: f64 = 1000.0;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct ZramDetailMetrics {
    pub(super) orig_bytes: u64,
    pub(super) compr_bytes: u64,
    pub(super) mem_used_bytes: u64,
    pub(super) backed_bytes: u64,
    pub(super) same_pages: Option<u64>,
    pub(super) huge_pages: Option<u64>,
    pub(super) compressor: Option<String>,
}

impl ZramDetailMetrics {
    pub(super) fn net_ram_saved(&self) -> u64 {
        self.orig_bytes.saturating_sub(self.mem_used_bytes)
    }

    pub(super) fn allocator_overhead_bytes(&self) -> u64 {
        self.mem_used_bytes.saturating_sub(self.compr_bytes)
    }

    pub(super) fn ratio(&self) -> Option<f64> {
        crate::zram_compression::compression_ratio_of(self.orig_bytes, self.compr_bytes)
    }

    pub(super) fn overhead_pct(&self) -> Option<f64> {
        (self.mem_used_bytes > 0)
            .then(|| (self.allocator_overhead_bytes() as f64 * 100.0) / self.mem_used_bytes as f64)
    }
}

pub(super) fn extract_zram_metrics(observation: &Observation) -> Option<ZramDetailMetrics> {
    let zram = observation.value("zram_compression")?;
    let (orig_bytes, compr_bytes) =
        crate::zram_compression::resident_compression_from_status(zram)?;
    let mem_used_bytes = zram.get("mem_used_bytes")?.as_u64()?;
    let backed_bytes = zram.get("backed_data_bytes")?.as_u64()?;
    let same_pages = zram.get("same_pages").and_then(|v| v.as_u64());
    if orig_bytes > 0 && compr_bytes == 0 && same_pages == Some(0) {
        return None;
    }
    let huge_pages = zram.get("huge_pages").and_then(|v| v.as_u64());
    let compressor = zram
        .get("compressor")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    Some(ZramDetailMetrics {
        orig_bytes,
        compr_bytes,
        mem_used_bytes,
        backed_bytes,
        same_pages,
        huge_pages,
        compressor,
    })
}

pub(super) fn draw_zram_engine_panel(
    frame: &mut Frame<'_>,
    area: Rect,
    observation: &Observation,
    cache: &CacheSnapshot,
    history: &DashHistory,
    language: Language,
) {
    let title = pick(
        language,
        "ZRAM & CASCADE ENGINE (NO GPU VRAM CACHE)",
        "ZRAM E MOTOR DA CASCATA (SEM CACHE VRAM)",
    );
    let block = Block::default().borders(Borders::ALL).title(title);
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(LEFT_COLUMN_PCT),
            Constraint::Length(GUTTER_COLS),
            Constraint::Min(0),
        ])
        .split(area.inner(ratatui::layout::Margin::new(1, 1)));
    let zram = extract_zram_metrics(observation);
    let left_width = usize::from(columns[0].width);
    let left = build_left_lines(
        observation,
        cache,
        zram.as_ref(),
        history,
        language,
        left_width,
    );
    let right = build_right_lines(observation, zram.as_ref(), history, language);
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(left).wrap(Wrap { trim: false }), columns[0]);
    frame.render_widget(Paragraph::new(right).wrap(Wrap { trim: false }), columns[2]);
}

fn build_left_lines(
    observation: &Observation,
    cache: &CacheSnapshot,
    zram: Option<&ZramDetailMetrics>,
    history: &DashHistory,
    language: Language,
    left_width: usize,
) -> Vec<Line<'static>> {
    let text = text(language);
    let mode_reason = cache
        .reason
        .as_deref()
        .map(|r| reason_label(language, r))
        .unwrap_or_else(|| {
            pick(
                language,
                "no discrete VRAM cache (origin / ZRAM mode)",
                "sem cache VRAM dedicado (modo origem / ZRAM)",
            )
            .to_string()
        });
    let mode_line = format!(
        " {}: {} · {}",
        pick(language, "Mode", "Modo"),
        status_label(language, &cache.state),
        mode_reason,
    );
    let engine_wide = pick(
        language,
        " Engine: Tier 1 ZRAM (zstd/lzo-rle + cold recompress) · Tier 2 spill pump · Tier 3 disk",
        " Motor: Tier 1 ZRAM (zstd/lzo-rle + recompressão fria) · bomba Tier 2 · disco Tier 3",
    );
    let engine_compact = pick(
        language,
        " Engine: T1 ZRAM (zstd/lzo-rle) · T2 spill pump · T3 disk",
        " Motor: T1 ZRAM (zstd/lzo-rle) · bomba T2 · disco T3",
    );
    let engine_line = if engine_wide.chars().count() <= left_width {
        engine_wide
    } else {
        engine_compact
    };
    let guards_wide = pick(
        language,
        " Guards: swapoff-first teardown · PSI governor · cgroup isolation · SHA-256 stress",
        " Proteções: teardown swapoff-first · governador PSI · isolamento cgroup · stress SHA-256",
    );
    let guards_compact = pick(
        language,
        " Guards: swapoff-first · PSI governor · cgroup · SHA-256 stress",
        " Proteções: swapoff-first · PSI · cgroup · stress SHA-256",
    );
    let guards_line = if guards_wide.chars().count() <= left_width {
        guards_wide
    } else {
        guards_compact
    };
    let state_line = if cache.state == "OFF" && !history.cache_active.iter().any(|&active| active) {
        format!(
            " {}  {}",
            text.state,
            pick(
                language,
                "standalone ZRAM (VRAM cache off)",
                "ZRAM autônomo (cache VRAM desligado)",
            )
        )
    } else {
        let lane_width = STATE_LANE_WIDTH.min(left_width.saturating_sub(10).max(8));
        format!(" {} {}", text.state, state_lane(history, lane_width))
    };
    vec![
        Line::from(mode_line),
        Line::from(format_zram_ram_bar_line(zram, language, left_width)),
        Line::from(format_zram_anatomy_line(zram, language, left_width)),
        Line::from(format_zram_cpu_line(
            observation,
            history,
            language,
            left_width,
        )),
        Line::from(format_spill_and_origin_line(observation, zram, language)),
        Line::from(format_control_and_psi_line(observation, language)),
        Line::from(engine_line),
        Line::from(guards_line),
        Line::from(state_line),
    ]
}

fn format_zram_cpu_line(
    observation: &Observation,
    history: &DashHistory,
    language: Language,
    left_width: usize,
) -> String {
    if let Some(rate) = history.last_zram_cpu_rate {
        let host_pct = language.number(format!("{:.1}", rate.host_cpu_pct));
        let core_pct = language.number(format!("{:.1}", rate.core_cpu_pct));
        let read_mb = language.number(format!("{:.1}", rate.read_mib_per_s));
        let write_mb = language.number(format!("{:.1}", rate.write_mib_per_s));
        let idle = rate.host_cpu_pct < 0.05
            && rate.core_cpu_pct < 0.05
            && rate.read_mib_per_s < 0.05
            && rate.write_mib_per_s < 0.05;
        if idle {
            return format!(
                " ZRAM CPU  {} ({host_pct}% {}) · R {read_mb} · W {write_mb} MiB/s",
                pick(language, "idle", "ocioso"),
                pick(language, "host", "total"),
            );
        }
        let spark = sparkline(&history.zram_cpu_pct, 100, ZRAM_CPU_SPARK_WIDTH);
        let r_lat = rate
            .read_avg_us
            .map(|us| format!(" ({}µs/op)", language.number(format!("{us:.1}"))))
            .unwrap_or_default();
        let w_lat = rate
            .write_avg_us
            .map(|us| format!(" ({}µs/op)", language.number(format!("{us:.1}"))))
            .unwrap_or_default();
        let wide = format!(
            " ZRAM CPU  {spark} {host_pct}% {} ({core_pct}% 1c) · R {read_mb} MiB/s{r_lat} · W {write_mb} MiB/s{w_lat}",
            pick(language, "host", "total"),
        );
        if wide.chars().count() <= left_width {
            return wide;
        }
        let spark_short = sparkline(&history.zram_cpu_pct, 100, 8);
        let medium = format!(
            " ZRAM CPU  {spark_short} {host_pct}% ({core_pct}% 1c) · R {read_mb} · W {write_mb} MiB/s"
        );
        if medium.chars().count() <= left_width {
            return medium;
        }
        return format!(" ZRAM CPU  {host_pct}% ({core_pct}% 1c) · R {read_mb} W {write_mb} MiB/s");
    }
    let Some(sample) = observation.zram_cpu.as_ref() else {
        return format!(" ZRAM CPU: {}", text(language).not_measured);
    };
    let total_secs =
        sample.read_ticks_ms.saturating_add(sample.write_ticks_ms) as f64 / MS_PER_SEC_F64;
    let r_us = (sample.read_ios > 0 && sample.read_ticks_ms > 0)
        .then(|| (sample.read_ticks_ms as f64 * US_PER_MS_F64) / sample.read_ios as f64);
    let w_us = (sample.write_ios > 0 && sample.write_ticks_ms > 0)
        .then(|| (sample.write_ticks_ms as f64 * US_PER_MS_F64) / sample.write_ios as f64);
    format!(
        " ZRAM CPU  {} {}s ({} CPUs) · R {} · W {}",
        pick(language, "cumulative", "acumulado"),
        language.number(format!("{total_secs:.1}")),
        sample.cpu_count,
        format_avg_us(r_us, language),
        format_avg_us(w_us, language),
    )
}

fn format_avg_us(avg_us: Option<f64>, language: Language) -> String {
    avg_us.map_or_else(
        || "—".to_string(),
        |us| format!("{}µs/op", language.number(format!("{us:.1}"))),
    )
}

fn format_zram_ram_bar_line(
    zram: Option<&ZramDetailMetrics>,
    language: Language,
    left_width: usize,
) -> String {
    let Some(metrics) = zram else {
        return format!(" ZRAM RAM: {}", text(language).not_measured);
    };
    let algo = metrics.compressor.as_deref().unwrap_or("n/a");
    if metrics.orig_bytes == 0 {
        return format!(
            " ZRAM RAM  {} ({algo})",
            pick(
                language,
                "0 B resident (tier ready)",
                "0 B residente (camada pronta)"
            )
        );
    }
    let mem = fmt_bytes(metrics.mem_used_bytes, language);
    let orig = fmt_bytes(metrics.orig_bytes, language);
    let ratio = metrics
        .ratio()
        .map(|r| format!("{}:1", language.number(format!("{r:.2}"))))
        .unwrap_or_else(|| pick(language, "same-filled", "mesmo-valor").to_string());
    let saved = fmt_bytes(metrics.net_ram_saved(), language);
    let saved_word = pick(language, "saved", "economizados");
    let wide = format!(
        " ZRAM RAM  {} {mem} -> {orig} ({ratio} · {algo} · +{saved} {saved_word})",
        make_tier_bar(metrics.mem_used_bytes, metrics.orig_bytes, ZRAM_BAR_WIDTH),
    );
    if wide.chars().count() <= left_width {
        return wide;
    }
    let medium = format!(
        " ZRAM RAM  {} {mem} -> {orig} ({ratio} · {algo} · +{saved} {saved_word})",
        make_tier_bar(metrics.mem_used_bytes, metrics.orig_bytes, 10),
    );
    if medium.chars().count() <= left_width {
        return medium;
    }
    format!(" ZRAM RAM  {mem} -> {orig} ({ratio} · {algo} · +{saved} {saved_word})")
}

fn format_zram_anatomy_line(
    zram: Option<&ZramDetailMetrics>,
    language: Language,
    left_width: usize,
) -> String {
    let Some(metrics) = zram else {
        return pick(
            language,
            " ZRAM pages: waiting for /sys/block/zram*/mm_stat",
            " Páginas ZRAM: aguardando /sys/block/zram*/mm_stat",
        )
        .to_string();
    };
    let payload = fmt_bytes(metrics.compr_bytes, language);
    let overhead = fmt_bytes(metrics.allocator_overhead_bytes(), language);
    let overhead_pct = metrics
        .overhead_pct()
        .map(|p| format!("{}%", language.number(format!("{p:.1}"))))
        .unwrap_or_else(|| "0%".to_string());
    let same = metrics.same_pages.map_or_else(
        || text(language).not_measured.to_string(),
        |pages| {
            format!(
                "{} ({pages})",
                fmt_bytes(pages.saturating_mul(ZRAM_PAGE_BYTES), language)
            )
        },
    );
    let huge = metrics.huge_pages.map_or_else(
        || text(language).not_measured.to_string(),
        |pages| {
            format!(
                "{} ({pages})",
                fmt_bytes(pages.saturating_mul(ZRAM_PAGE_BYTES), language)
            )
        },
    );
    let compr_lbl = pick(language, "compressed", "comprimido");
    let same_lbl = pick(language, "same", "iguais");
    let wide = format!(
        " {compr_lbl}: {payload} · zsmalloc: {overhead} ({overhead_pct}) · {same_lbl}: {same} · huge 1:1: {huge}"
    );
    if wide.chars().count() <= left_width {
        return wide;
    }
    let medium = format!(
        " {compr_lbl}: {payload} · zsmalloc: {overhead} ({overhead_pct}) · {same_lbl}: {same}"
    );
    if medium.chars().count() <= left_width {
        return medium;
    }
    format!(" {compr_lbl}: {payload} · zsmalloc: {overhead} ({overhead_pct})")
}

fn format_spill_and_origin_line(
    observation: &Observation,
    zram: Option<&ZramDetailMetrics>,
    language: Language,
) -> String {
    let origin_state = status_label(language, observation.string("origin_state"));
    let rate = observation
        .value("writeback_mib_per_s")
        .and_then(|v| v.as_u64());
    let p99 = observation
        .value("writeback_p99_ms")
        .and_then(|v| v.as_u64());
    let backed = zram.map(|m| m.backed_bytes);
    let backed_label = backed.map_or_else(
        || text(language).not_measured.to_string(),
        |bytes| fmt_bytes(bytes, language),
    );
    if let (Some(rate_mib), Some(p99_ms)) = (rate, p99) {
        return format!(
            " {}: {rate_mib} MiB/s · p99 {p99_ms} ms · {}: {} ({origin_state})",
            pick(language, "Spill pump", "Bomba spill"),
            pick(language, "backed", "na origem"),
            backed_label,
        );
    }
    let writeback_bound = observation
        .value("tier_roles")
        .and_then(|v| v.get("writeback_target_is_tier"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if backed.is_some_and(|bytes| bytes > 0) || writeback_bound {
        format!(
            " Tier 2 {}: {origin_state} · {} {}",
            pick(language, "origin", "origem"),
            backed_label,
            pick(language, "spilled from ZRAM", "escorrido do ZRAM"),
        )
    } else {
        format!(
            " Tier 2 {}: {origin_state} · {}",
            pick(language, "origin", "origem"),
            pick(
                language,
                "standalone ZRAM (no Tier 2 writeback bound)",
                "ZRAM autônomo (sem writeback Tier 2 vinculado)",
            ),
        )
    }
}

fn format_control_and_psi_line(observation: &Observation, language: Language) -> String {
    let control = status_label(language, observation.string("control_state"));
    let psi_full = if observation.control_plane.memory_psi_available {
        let value = observation.control_plane.memory_psi_full_avg10;
        format!("{}%", language.number(format!("{value:.2}")))
    } else {
        text(language).not_measured.to_string()
    };
    let avail = observation
        .mem
        .available_kib
        .map(|kib| fmt_bytes(kib.saturating_mul(KIB), language))
        .unwrap_or_else(|| text(language).not_measured.to_string());
    format!(
        " {}: {control} · PSI full: {psi_full} · {}: {avail}",
        pick(language, "Control", "Controle"),
        pick(language, "MemAvail", "RAM disp."),
    )
}

fn build_right_lines(
    observation: &Observation,
    zram: Option<&ZramDetailMetrics>,
    history: &DashHistory,
    language: Language,
) -> Vec<Line<'static>> {
    let text = text(language);
    let algo = zram
        .and_then(|m| m.compressor.clone())
        .unwrap_or_else(|| text.not_measured.to_string());
    let ratio = zram
        .and_then(|m| {
            m.ratio()
                .map(|r| format!("{}:1", language.number(format!("{r:.2}"))))
                .or_else(|| (m.orig_bytes == 0).then(|| "0 B".to_string()))
        })
        .unwrap_or_else(|| text.not_measured.to_string());
    let saved = zram
        .map(|m| format!("+{}", fmt_bytes(m.net_ram_saved(), language)))
        .unwrap_or_else(|| text.not_measured.to_string());
    let cost = zram
        .map(|m| fmt_bytes(m.mem_used_bytes, language))
        .unwrap_or_else(|| text.not_measured.to_string());
    let zram_cpu = if let Some(rate) = history.last_zram_cpu_rate {
        format!(
            "{}% ({}% 1c)",
            language.number(format!("{:.1}", rate.host_cpu_pct)),
            language.number(format!("{:.1}", rate.core_cpu_pct)),
        )
    } else if let Some(sample) = observation.zram_cpu.as_ref() {
        let secs =
            sample.read_ticks_ms.saturating_add(sample.write_ticks_ms) as f64 / MS_PER_SEC_F64;
        format!("{}s tot", language.number(format!("{secs:.1}")))
    } else {
        text.not_measured.to_string()
    };
    let huge = zram
        .and_then(|m| m.huge_pages)
        .map(|p| {
            format!(
                "{} ({p})",
                fmt_bytes(p.saturating_mul(ZRAM_PAGE_BYTES), language)
            )
        })
        .unwrap_or_else(|| text.not_measured.to_string());
    let tier1 = format_tier_summary(observation, "zram", language);
    let tier3 = format_tier_summary(observation, "disk", language);
    let origin_state = status_label(language, observation.string("origin_state"));
    vec![
        Line::from(format!(" ZRAM {}", text.now.to_uppercase())),
        Line::from(format!(" {:<11} {algo}", pick(language, "codec", "codec"))),
        Line::from(format!(" {:<11} {ratio}", pick(language, "ratio", "taxa"))),
        Line::from(format!(
            " {:<11} {saved}",
            pick(language, "RAM saved", "RAM ganha")
        )),
        Line::from(format!(
            " {:<11} {cost}",
            pick(language, "RAM cost", "custo RAM")
        )),
        Line::from(format!(" {:<11} {zram_cpu}", "ZRAM CPU")),
        Line::from(format!(" {:<11} {huge}", "huge 1:1")),
        Line::from(format!(
            " {}",
            pick(language, "CASCADE TIERS", "CAMADAS CASCATA")
        )),
        Line::from(format!(" Tier 1      {tier1}")),
        Line::from(format!(" Tier 2      {origin_state}")),
        Line::from(format!(" Tier 3      {tier3}")),
    ]
}

fn format_tier_summary(observation: &Observation, tier_key: &str, language: Language) -> String {
    let Some(tier) = observation.value("tiers").and_then(|v| v.get(tier_key)) else {
        return text(language).not_measured.to_string();
    };
    let present = tier
        .get("present")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !present {
        return pick(language, "not present", "ausente").to_string();
    }
    let used = tier
        .get("used_kib")
        .and_then(|v| v.as_u64())
        .map(|k| fmt_bytes(k.saturating_mul(KIB), language))
        .unwrap_or_else(|| "?".to_string());
    let size = tier
        .get("size_kib")
        .and_then(|v| v.as_u64())
        .map(|k| fmt_bytes(k.saturating_mul(KIB), language))
        .unwrap_or_else(|| "?".to_string());
    let prio = tier
        .get("prio")
        .and_then(|v| v.as_i64())
        .map(|p| format!("p{p}"))
        .unwrap_or_else(|| "p?".to_string());
    format!("{used}/{size} ({prio})")
}
