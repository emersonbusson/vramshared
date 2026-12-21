// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/menu/render.rs
//! Pure, responsive `ratatui` presentation layer for `ramshared menu`.
//!
//! Styled with a crates.io / docs.rs-inspired dark-slate developer palette:
//! warm Rust amber brand accents, crisp cyan keycaps, grouped category headers,
//! generous breathing gutters, and structured documentation inspector cards.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap,
};

use crate::menu::MenuHeaderSummary;
use crate::menu::catalog::{MENU_ITEMS, MenuCategory, MenuItem, MenuSafety};
use crate::menu::state::{MenuHitMap, MenuMode, MenuState};
use crate::monitor::Language;
use crate::tty_format::format_kib_human;

// Crates.io / docs.rs-inspired dark-slate palette (high contrast on #0C0C0C).
const RUST_AMBER: Color = Color::Rgb(244, 168, 72);
const CRATE_CYAN: Color = Color::Rgb(92, 206, 238);
const DOC_EMERALD: Color = Color::Rgb(96, 214, 138);
const DOC_GOLD: Color = Color::Rgb(246, 204, 98);
const DOC_CORAL: Color = Color::Rgb(244, 118, 122);
const DOC_LAVENDER: Color = Color::Rgb(176, 148, 246);
const SLATE_BORDER: Color = Color::Rgb(70, 88, 112);
const SLATE_RULE: Color = Color::Rgb(52, 66, 86);
const SLATE_MUTED: Color = Color::Rgb(148, 163, 184);
const TEXT_BRIGHT: Color = Color::Rgb(236, 242, 248);
const SURFACE_CARD: Color = Color::Rgb(22, 32, 46);
const SELECTION_BG: Color = Color::Rgb(30, 52, 78);

const HEADER_HEIGHT: u16 = 3;
const FOOTER_HEIGHT: u16 = 3;
const MIN_BODY_HEIGHT: u16 = 10;
const HEADER_WIDE_COLS: u16 = 106;
const HEADER_MEDIUM_COLS: u16 = 84;
const BODY_SPLIT_COLS: u16 = 96;
const WIDE_PADDING_COLS: u16 = 108;
const TALL_INSPECTOR_ROWS: u16 = 22;
const FOOTER_WIDE_COLS: u16 = 122;
const CONFIRM_MODAL_HEIGHT: u16 = 11;
const LIST_CHROME_COLS: u16 = 8;
const LIST_MIN_SUDO_INNER_W: usize = 42;

pub(crate) fn render_menu(
    frame: &mut Frame<'_>,
    state: &MenuState,
    header: &MenuHeaderSummary,
) -> MenuHitMap {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(HEADER_HEIGHT),
            Constraint::Min(MIN_BODY_HEIGHT),
            Constraint::Length(FOOTER_HEIGHT),
        ])
        .split(frame.area());

    render_header(frame, chunks[0], state, header);
    let hit_map = render_body(frame, chunks[1], state);
    render_footer(frame, chunks[2], state);

    if let MenuMode::Confirm { item_index } = state.mode {
        render_confirm_modal(frame, item_index, state.lang);
    }
    hit_map
}

fn compact_kib(kib: u64) -> String {
    if kib >= 1024 * 1024 {
        format!("{:.1}G", kib as f64 / (1024.0 * 1024.0))
    } else if kib >= 1024 {
        format!("{:.0}M", kib as f64 / 1024.0)
    } else {
        format!("{kib}K")
    }
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        text.to_string()
    } else if max_chars <= 1 {
        "…".to_string()
    } else {
        let mut out: String = text.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

fn rounded_block(
    title: String,
    title_color: Color,
    border_color: Color,
    padding: Padding,
) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .padding(padding)
        .title(Span::styled(
            title,
            Style::default()
                .fg(title_color)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(border_color))
}

fn render_header(frame: &mut Frame<'_>, area: Rect, state: &MenuState, header: &MenuHeaderSummary) {
    let title = match state.lang {
        Language::En => format!(
            " ◈ RamShared v{} · Interactive Command Hub ",
            env!("CARGO_PKG_VERSION")
        ),
        Language::PtBr => format!(
            " ◈ RamShared v{} · Hub Interativo de Comandos ",
            env!("CARGO_PKG_VERSION")
        ),
    };
    let wide = area.width >= HEADER_WIDE_COLS;
    let medium = area.width >= HEADER_MEDIUM_COLS;

    let ram = match (header.ram_used_kib, header.ram_total_kib) {
        (Some(used), Some(total)) if wide => {
            format!("{} / {}", format_kib_human(used), format_kib_human(total))
        }
        (Some(used), Some(total)) => format!("{}/{}", compact_kib(used), compact_kib(total)),
        _ => "n/a".to_string(),
    };
    let zram = match (header.zram_used_kib, header.zram_size_kib) {
        (Some(used), Some(size)) if wide => {
            format!("{} / {}", format_kib_human(used), format_kib_human(size))
        }
        (Some(used), Some(size)) => format!("{}/{}", compact_kib(used), compact_kib(size)),
        _ => "off".to_string(),
    };
    let daemon_span = if header.daemon_alive {
        Span::styled(
            "● ALIVE",
            Style::default()
                .fg(DOC_EMERALD)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            "○ OFF",
            Style::default().fg(DOC_GOLD).add_modifier(Modifier::BOLD),
        )
    };

    let sep = Span::styled("  │  ", Style::default().fg(SLATE_RULE));
    let mut spans = vec![
        Span::styled("RAM ", Style::default().fg(SLATE_MUTED)),
        Span::styled(
            ram,
            Style::default()
                .fg(TEXT_BRIGHT)
                .add_modifier(Modifier::BOLD),
        ),
        sep.clone(),
        Span::styled("ZRAM ", Style::default().fg(SLATE_MUTED)),
        Span::styled(zram, Style::default().fg(CRATE_CYAN)),
    ];
    if medium {
        let vram_raw = header.vram_cache_summary.as_deref().unwrap_or("n/a");
        let vram = if wide {
            vram_raw.to_string()
        } else {
            vram_raw
                .split_whitespace()
                .next()
                .unwrap_or("n/a")
                .to_string()
        };
        let vram_color = if vram.starts_with("ACTIVE") {
            DOC_EMERALD
        } else if matches!(
            vram.as_str(),
            "STALE" | "UNAVAILABLE" | "STUCK" | "RESTRICTED"
        ) {
            DOC_GOLD
        } else {
            DOC_LAVENDER
        };
        spans.push(sep.clone());
        spans.push(Span::styled("VRAM ", Style::default().fg(SLATE_MUTED)));
        spans.push(Span::styled(vram, Style::default().fg(vram_color)));
    }
    spans.push(sep.clone());
    spans.push(Span::styled("Daemon ", Style::default().fg(SLATE_MUTED)));
    spans.push(daemon_span);
    spans.push(sep);
    spans.push(Span::styled(
        format!("[{}]", state.lang.code()),
        Style::default().fg(RUST_AMBER).add_modifier(Modifier::BOLD),
    ));

    let pad = if wide {
        Padding::horizontal(2)
    } else {
        Padding::horizontal(1)
    };
    let widget =
        Paragraph::new(Line::from(spans)).block(rounded_block(title, RUST_AMBER, RUST_AMBER, pad));
    frame.render_widget(widget, area);
}

fn render_body(frame: &mut Frame<'_>, area: Rect, state: &MenuState) -> MenuHitMap {
    if area.width >= BODY_SPLIT_COLS {
        let columns = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(51),
                Constraint::Length(1),
                Constraint::Percentage(48),
            ])
            .split(area);
        let hit = render_list(frame, columns[0], state);
        render_inspector(frame, columns[2], state);
        hit
    } else {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
            .split(area);
        let hit = render_list(frame, rows[0], state);
        render_inspector(frame, rows[1], state);
        hit
    }
}

fn category_marker(category: MenuCategory) -> (&'static str, Color) {
    match category {
        MenuCategory::Observe => ("●", CRATE_CYAN),
        MenuCategory::Diagnostics => ("◆", DOC_LAVENDER),
        MenuCategory::Operations => ("▲", RUST_AMBER),
        MenuCategory::Maintenance => ("■", SLATE_MUTED),
    }
}

fn safety_style(safety: MenuSafety) -> Style {
    match safety {
        MenuSafety::ReadOnly => Style::default().fg(DOC_EMERALD),
        MenuSafety::Interactive => Style::default().fg(CRATE_CYAN).add_modifier(Modifier::BOLD),
        MenuSafety::MutatingConfirm => Style::default().fg(DOC_GOLD).add_modifier(Modifier::BOLD),
    }
}

fn build_category_divider(
    category: MenuCategory,
    lang: Language,
    inner_w: usize,
) -> ListItem<'static> {
    let (dot, color) = category_marker(category);
    let label = category.label(lang).to_uppercase();
    let prefix_len = 4 + label.chars().count();
    let rule_len = inner_w.saturating_sub(prefix_len + 2).min(28);
    let rule = "─".repeat(rule_len);
    ListItem::new(Line::from(vec![
        Span::styled(
            format!(" {dot} {label} "),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(rule, Style::default().fg(SLATE_RULE)),
    ]))
}

fn build_list_item(
    item: &MenuItem,
    lang: Language,
    title_w: usize,
    show_sudo: bool,
) -> ListItem<'static> {
    let title = truncate_text(item.title(lang), title_w);
    let mut spans = vec![
        Span::styled(
            format!("[{}] ", item.hotkey),
            Style::default().fg(CRATE_CYAN).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{title:<title_w$} "),
            Style::default().fg(TEXT_BRIGHT),
        ),
        Span::styled(
            format!("{:<9}", item.safety.badge(lang)),
            safety_style(item.safety),
        ),
    ];
    if show_sudo && item.requires_root {
        spans.push(Span::styled(
            " sudo",
            Style::default().fg(DOC_CORAL).add_modifier(Modifier::BOLD),
        ));
    }
    ListItem::new(Line::from(spans))
}

fn render_list(frame: &mut Frame<'_>, area: Rect, state: &MenuState) -> MenuHitMap {
    let list_title = if state.filter.is_empty() {
        match state.lang {
            Language::En => format!(" Commands ({}) ", state.visible.len()),
            Language::PtBr => format!(" Comandos ({}) ", state.visible.len()),
        }
    } else {
        match state.lang {
            Language::En => format!(
                " Commands ({}/{}) · /{} ",
                state.visible.len(),
                MENU_ITEMS.len(),
                state.filter
            ),
            Language::PtBr => format!(
                " Comandos ({}/{}) · /{} ",
                state.visible.len(),
                MENU_ITEMS.len(),
                state.filter
            ),
        }
    };

    let wide_pad = area.width >= WIDE_PADDING_COLS / 2;
    let inner_w = usize::from(area.width.saturating_sub(LIST_CHROME_COLS));
    let show_sudo = inner_w >= LIST_MIN_SUDO_INNER_W;
    let suffix_w = 10 + if show_sudo { 5 } else { 0 };
    let title_w = inner_w.saturating_sub(5 + suffix_w).clamp(14, 32);

    let mut items: Vec<ListItem<'_>> = Vec::new();
    let mut row_to_visible: Vec<Option<usize>> = Vec::new();
    let mut selected_visual_row: Option<usize> = None;

    if state.visible.is_empty() {
        let empty = match state.lang {
            Language::En => "No commands match the active filter. Press Esc to reset.",
            Language::PtBr => "Nenhum comando corresponde ao filtro. Pressione Esc para limpar.",
        };
        items.push(ListItem::new(Line::from(Span::styled(
            empty,
            Style::default().fg(SLATE_MUTED),
        ))));
    } else {
        let mut last_category: Option<MenuCategory> = None;
        let spacious_rows = area.height >= 26;
        for (vis_pos, &item_idx) in state.visible.iter().enumerate() {
            let item = &MENU_ITEMS[item_idx];
            if last_category != Some(item.category) {
                if spacious_rows && last_category.is_some() {
                    items.push(ListItem::new(Line::from("")));
                    row_to_visible.push(None);
                }
                items.push(build_category_divider(item.category, state.lang, inner_w));
                row_to_visible.push(None);
                last_category = Some(item.category);
            }
            if vis_pos == state.selected_pos {
                selected_visual_row = Some(items.len());
            }
            items.push(build_list_item(item, state.lang, title_w, show_sudo));
            row_to_visible.push(Some(vis_pos));
        }
    }

    let mut list_state = ListState::default();
    if let Some(row) = selected_visual_row {
        list_state.select(Some(row));
    }

    let pad = if wide_pad {
        Padding::horizontal(2)
    } else {
        Padding::horizontal(1)
    };
    let block = rounded_block(list_title, TEXT_BRIGHT, SLATE_BORDER, pad);
    let list_inner = block.inner(area);
    let list = List::new(items)
        .block(block)
        .highlight_style(
            Style::default()
                .bg(SELECTION_BG)
                .fg(TEXT_BRIGHT)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol(Span::styled(
            "▎ ",
            Style::default().fg(RUST_AMBER).add_modifier(Modifier::BOLD),
        ));

    frame.render_stateful_widget(list, area, &mut list_state);
    MenuHitMap {
        list_inner,
        list_offset: list_state.offset(),
        row_to_visible,
    }
}

fn section_heading(label: &'static str) -> Line<'static> {
    Line::from(Span::styled(
        label,
        Style::default().fg(RUST_AMBER).add_modifier(Modifier::BOLD),
    ))
}

fn build_inspector_lines(
    item: &MenuItem,
    lang: Language,
    inner_w: usize,
    last_status: Option<&str>,
) -> Vec<Line<'static>> {
    let (cmd_lbl, what_lbl, when_lbl, priv_val, run_hint) = match lang {
        Language::En => (
            "COMMAND",
            "WHAT IT DOES",
            "WHEN TO USE",
            if item.requires_root {
                "⚡ sudo required"
            } else {
                "✓ standard user"
            },
            format!("▸ Press [{}], [Enter], or Click to launch", item.hotkey),
        ),
        Language::PtBr => (
            "COMANDO",
            "O QUE FAZ",
            "QUANDO USAR",
            if item.requires_root {
                "⚡ requer sudo"
            } else {
                crate::monitor::pt_br::REGULAR_USER
            },
            format!(
                "▸ Pressione [{}], [Enter] ou clique para executar",
                item.hotkey
            ),
        ),
    };
    let (dot, dot_color) = category_marker(item.category);
    let rule = "─".repeat(inner_w.clamp(16, 48));
    let mut out = vec![
        Line::from(vec![
            Span::styled(
                format!(" [{}] ", item.hotkey),
                Style::default()
                    .fg(CRATE_CYAN)
                    .bg(SURFACE_CARD)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(
                item.title(lang).to_string(),
                Style::default()
                    .fg(TEXT_BRIGHT)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(Span::styled(
            item.summary(lang).to_string(),
            Style::default().fg(SLATE_MUTED),
        )),
        Line::from(Span::styled(rule, Style::default().fg(SLATE_RULE))),
        Line::from(vec![
            Span::styled(format!("{dot} "), Style::default().fg(dot_color)),
            Span::styled(
                item.category.label(lang),
                Style::default().fg(dot_color).add_modifier(Modifier::BOLD),
            ),
            Span::styled("  ·  ", Style::default().fg(SLATE_RULE)),
            Span::styled(item.safety.badge(lang), safety_style(item.safety)),
            Span::styled("  ·  ", Style::default().fg(SLATE_RULE)),
            Span::styled(
                priv_val,
                Style::default().fg(if item.requires_root {
                    DOC_CORAL
                } else {
                    DOC_EMERALD
                }),
            ),
        ]),
        Line::from(""),
        section_heading(cmd_lbl),
        Line::from(Span::styled(
            format!("  $ {}  ", item.command_preview),
            Style::default()
                .fg(DOC_EMERALD)
                .bg(SURFACE_CARD)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        section_heading(what_lbl),
        Line::from(Span::styled(
            item.detail(lang).to_string(),
            Style::default().fg(TEXT_BRIGHT),
        )),
        Line::from(""),
        section_heading(when_lbl),
        Line::from(Span::styled(
            item.when(lang).to_string(),
            Style::default().fg(SLATE_MUTED),
        )),
        Line::from(""),
        Line::from(Span::styled(
            run_hint,
            Style::default().fg(CRATE_CYAN).add_modifier(Modifier::BOLD),
        )),
    ];
    if let Some(last) = last_status {
        out.push(Line::from(Span::styled(
            format!("Last: {last}"),
            Style::default().fg(DOC_GOLD),
        )));
    }
    out
}

fn append_architecture_guide(lines: &mut Vec<Line<'static>>, lang: Language, inner_w: usize) {
    let rule = "─".repeat(inner_w.clamp(16, 48));
    let (title, t1, t2, t3) = match lang {
        Language::En => (
            "CASCADE ARCHITECTURE",
            ("Tier 1 · ZRAM ", "in-RAM lzo-rle + cold zstd recompress"),
            ("Tier 2 · VRAM ", "CUDA/PTX LZ4 read cache (fail-closed)"),
            ("Tier 3 · SSD  ", "authoritative origin · swapoff-first"),
        ),
        Language::PtBr => (
            crate::monitor::pt_br::CASCADE_ARCHITECTURE,
            ("Tier 1 · ZRAM ", "lzo-rle em RAM + recompressão zstd fria"),
            ("Tier 2 · VRAM ", "cache CUDA/PTX LZ4 (fail-closed)"),
            ("Tier 3 · SSD  ", "origem autoritativa · swapoff-first"),
        ),
    };
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        rule,
        Style::default().fg(SLATE_RULE),
    )));
    lines.push(section_heading(title));
    for (badge, desc, color) in [
        (t1.0, t1.1, CRATE_CYAN),
        (t2.0, t2.1, DOC_LAVENDER),
        (t3.0, t3.1, DOC_EMERALD),
    ] {
        lines.push(Line::from(vec![
            Span::styled(
                badge,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(desc, Style::default().fg(SLATE_MUTED)),
        ]));
    }
}

fn render_inspector(frame: &mut Frame<'_>, area: Rect, state: &MenuState) {
    let title = match state.lang {
        Language::En => " Command Inspector ",
        Language::PtBr => " Detalhes do Comando ",
    };
    let pad = if area.height >= TALL_INSPECTOR_ROWS {
        Padding::new(2, 2, 1, 0)
    } else {
        Padding::horizontal(1)
    };
    let inner_w = usize::from(area.width.saturating_sub(6));
    let mut lines = match state.selected_item() {
        Some(item) => {
            build_inspector_lines(item, state.lang, inner_w, state.last_status.as_deref())
        }
        None => vec![Line::from(Span::styled(
            match state.lang {
                Language::En => "Select a command or clear the filter with Esc.",
                Language::PtBr => "Selecione um comando ou limpe o filtro com Esc.",
            },
            Style::default().fg(SLATE_MUTED),
        ))],
    };
    if area.height >= 26 && state.selected_item().is_some() {
        append_architecture_guide(&mut lines, state.lang, inner_w);
    }

    let widget = Paragraph::new(lines)
        .wrap(Wrap { trim: true })
        .block(rounded_block(
            title.to_string(),
            TEXT_BRIGHT,
            SLATE_BORDER,
            pad,
        ));
    frame.render_widget(widget, area);
}

fn keycap_legend(pairs: &[(&'static str, &'static str)]) -> Line<'static> {
    let mut spans = Vec::with_capacity(pairs.len() * 3);
    for (idx, &(key, label)) in pairs.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(
            key,
            Style::default().fg(CRATE_CYAN).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(SLATE_MUTED),
        ));
    }
    Line::from(spans)
}

fn render_footer(frame: &mut Frame<'_>, area: Rect, state: &MenuState) {
    let wide = area.width >= FOOTER_WIDE_COLS;
    let (title, line, border_color) = match state.mode {
        MenuMode::Filter => (
            match state.lang {
                Language::En => " Filter Mode ",
                Language::PtBr => " Modo Filtro ",
            },
            Line::from(vec![
                Span::styled(
                    format!("/{}▌", state.filter),
                    Style::default().fg(DOC_GOLD).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  ({}/{})   ", state.visible.len(), MENU_ITEMS.len()),
                    Style::default().fg(CRATE_CYAN),
                ),
                Span::styled(
                    match state.lang {
                        Language::En => "[Enter] Apply  [Backspace] Del  [Esc] Clear",
                        Language::PtBr => "[Enter] Aplicar  [Backspace] Apagar  [Esc] Limpar",
                    },
                    Style::default().fg(SLATE_MUTED),
                ),
            ]),
            DOC_GOLD,
        ),
        MenuMode::Browse | MenuMode::Confirm { .. } => {
            let pairs: &[(&'static str, &'static str)] = match (state.lang, wide) {
                (Language::En, true) => &[
                    ("[a-z]", "Hotkey"),
                    ("[↑↓ / Mouse]", "Select"),
                    ("[Enter / Click]", "Run"),
                    ("[/]", "Filter"),
                    ("[l]", "EN/PT-BR"),
                    ("[r]", "Refresh"),
                    ("[q]", "Quit"),
                ],
                (Language::En, false) => &[
                    ("[a-z]", "Key"),
                    ("[↑↓]", "Move"),
                    ("[Enter]", "Run"),
                    ("[/]", "Filter"),
                    ("[l]", "Lang"),
                    ("[r]", "Reload"),
                    ("[q]", "Quit"),
                ],
                (Language::PtBr, true) => &[
                    ("[a-z]", "Atalho"),
                    ("[↑↓ / Mouse]", "Mover"),
                    ("[Enter / Clique]", "Rodar"),
                    ("[/]", "Filtrar"),
                    ("[l]", "EN/PT-BR"),
                    ("[r]", "Atualizar"),
                    ("[q]", "Sair"),
                ],
                (Language::PtBr, false) => &[
                    ("[a-z]", "Tecla"),
                    ("[↑↓]", "Mover"),
                    ("[Enter]", "Rodar"),
                    ("[/]", "Filtro"),
                    ("[l]", "Idioma"),
                    ("[r]", "Atual."),
                    ("[q]", "Sair"),
                ],
            };
            (
                match state.lang {
                    Language::En => " Controls ",
                    Language::PtBr => " Controles ",
                },
                keycap_legend(pairs),
                SLATE_BORDER,
            )
        }
    };

    let footer = Paragraph::new(line).block(rounded_block(
        title.to_string(),
        border_color,
        border_color,
        Padding::horizontal(2),
    ));
    frame.render_widget(footer, area);
}

fn render_confirm_modal(frame: &mut Frame<'_>, item_index: usize, lang: Language) {
    let item = &MENU_ITEMS[item_index];
    let modal_pct = if frame.area().width < 90 { 88 } else { 68 };
    let area = centered_rect(modal_pct, CONFIRM_MODAL_HEIGHT, frame.area());
    frame.render_widget(Clear, area);

    let (title, prompt, yes_lbl, no_lbl) = match lang {
        Language::En => (
            " Confirm Action ",
            "This action changes live memory pressure or active cascade state:",
            "[y] Yes, execute now",
            "[n / Esc] Cancel safely",
        ),
        Language::PtBr => (
            crate::monitor::pt_br::CONFIRM_TITLE,
            crate::monitor::pt_br::CONFIRM_WARNING,
            "[y] Sim, executar agora",
            "[n / Esc] Cancelar com segurança",
        ),
    };
    let lines = vec![
        Line::from(Span::styled(
            item.title(lang),
            Style::default().fg(DOC_GOLD).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(prompt, Style::default().fg(TEXT_BRIGHT))),
        Line::from(""),
        Line::from(Span::styled(
            format!("  $ {}  ", item.command_preview),
            Style::default()
                .fg(DOC_EMERALD)
                .bg(SURFACE_CARD)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                yes_lbl,
                Style::default()
                    .fg(DOC_EMERALD)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("      "),
            Span::styled(
                no_lbl,
                Style::default().fg(DOC_CORAL).add_modifier(Modifier::BOLD),
            ),
        ]),
    ];
    let modal = Paragraph::new(lines)
        .wrap(Wrap { trim: true })
        .block(rounded_block(
            title.to_string(),
            DOC_GOLD,
            DOC_GOLD,
            Padding::new(2, 2, 1, 0),
        ));
    frame.render_widget(modal, area);
}

fn centered_rect(percent_x: u16, height: u16, area: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(0),
            Constraint::Length(height.min(area.height)),
            Constraint::Min(0),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1])[1]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn render_browse_filter_and_confirm_screens_in_en_and_pt_br() {
        let header = MenuHeaderSummary {
            ram_used_kib: Some(4 * 1024 * 1024),
            ram_total_kib: Some(16 * 1024 * 1024),
            zram_used_kib: Some(512 * 1024),
            zram_size_kib: Some(4 * 1024 * 1024),
            vram_cache_summary: Some("ACTIVE 400 MiB".to_string()),
            daemon_alive: true,
        };
        let mut terminal = Terminal::new(TestBackend::new(132, 34)).expect("test backend");

        let mut state = MenuState::new(Language::En);
        state.last_status = Some("ramshared status: ok".to_string());
        let mut hit = MenuHitMap::default();
        terminal
            .draw(|frame| {
                hit = render_menu(frame, &state, &header);
            })
            .expect("draw EN browse");
        assert!(hit.list_inner.width > 20);
        // Row 0 is the OBSERVE divider (`None`), Row 1 is `visible[0]` (`Some(0)`).
        assert_eq!(hit.row_to_visible.first().copied().flatten(), None);
        assert_eq!(hit.row_to_visible.get(1).copied().flatten(), Some(0));
        let en_text = buffer_text(&terminal);
        assert!(en_text.contains("Interactive Command Hub"), "{en_text}");
        assert!(en_text.contains("ALIVE"), "{en_text}");
        assert!(en_text.contains("OBSERVE"), "{en_text}");
        assert!(en_text.contains("WHAT IT DOES"), "{en_text}");
        assert!(en_text.contains("WHEN TO USE"), "{en_text}");
        assert!(en_text.contains("ramshared top"), "{en_text}");

        let mut narrow = Terminal::new(TestBackend::new(80, 24)).expect("narrow backend");
        narrow
            .draw(|frame| {
                let _ = render_menu(frame, &state, &header);
            })
            .expect("draw narrow browse");
        let narrow_text = buffer_text(&narrow);
        assert!(narrow_text.contains("Commands (15)"));
        assert!(narrow_text.contains("Command Inspector"));

        state.lang = Language::PtBr;
        state.mode = MenuMode::Filter;
        state.filter = "status".to_string();
        state.visible = crate::menu::catalog::filter_indices("status");
        terminal
            .draw(|frame| {
                let _ = render_menu(frame, &state, &header);
            })
            .expect("draw PT filter");
        let pt_filter = buffer_text(&terminal);
        assert!(pt_filter.contains("Hub Interativo de Comandos"));
        assert!(pt_filter.contains("Modo Filtro"));
        assert!(pt_filter.contains("O QUE FAZ"));
        assert!(pt_filter.contains("QUANDO USAR"));

        let down_idx = crate::menu::catalog::find_by_hotkey('x').expect("down hotkey");
        state.mode = MenuMode::Confirm {
            item_index: down_idx,
        };
        terminal
            .draw(|frame| {
                let _ = render_menu(frame, &state, &header);
            })
            .expect("draw PT confirm");
        let confirm = buffer_text(&terminal);
        assert!(confirm.contains(crate::monitor::pt_br::EXPECTED_CONFIRM));
        assert!(confirm.contains("ramshared down"));

        state.mode = MenuMode::Browse;
        state.visible.clear();
        terminal
            .draw(|frame| {
                let _ = render_menu(frame, &state, &MenuHeaderSummary::default());
            })
            .expect("draw empty");
        assert!(buffer_text(&terminal).contains("OFF"));
        assert_eq!(compact_kib(512), "512K");
        assert_eq!(truncate_text("abcdef", 4), "abc…");
        assert_eq!(truncate_text("a", 0), "");
        assert_eq!(truncate_text("abc", 1), "…");
    }
}
