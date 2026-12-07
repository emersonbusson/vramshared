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
//! Adapts cleanly across narrow (`80x24`) and wide (`160x40`) terminals using
//! rounded panels, high-contrast dark selection highlights, mouse hit-testing,
//! and zero-clipping telemetry and legend bars.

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

const SELECTION_BG: Color = Color::Rgb(28, 44, 66);
const HEADER_ACCENT: Color = Color::Cyan;
const PANEL_BORDER: Color = Color::Rgb(78, 92, 112);

const HEADER_HEIGHT: u16 = 3;
const FOOTER_HEIGHT: u16 = 3;
const MIN_BODY_HEIGHT: u16 = 10;
const HEADER_WIDE_COLS: u16 = 104;
const HEADER_MEDIUM_COLS: u16 = 82;
const BODY_SPLIT_COLS: u16 = 98;
const FOOTER_WIDE_COLS: u16 = 122;
const CONFIRM_MODAL_HEIGHT: u16 = 10;
const LIST_CHROME_COLS: u16 = 6;
const LIST_MIN_SUDO_INNER_W: usize = 44;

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

fn rounded_block(title: String, title_color: Color, border_color: Color) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .padding(Padding::horizontal(1))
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
        Language::En => " ● RamShared Interactive Command Hub ",
        Language::PtBr => " ● RamShared Hub Interativo de Comandos ",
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
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            "○ OFF",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
    };

    let sep = Span::styled(" │ ", Style::default().fg(PANEL_BORDER));
    let mut spans = vec![
        Span::styled("RAM ", Style::default().fg(Color::Gray)),
        Span::styled(
            ram,
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        sep.clone(),
        Span::styled("ZRAM ", Style::default().fg(Color::Gray)),
        Span::styled(zram, Style::default().fg(Color::Cyan)),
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
        spans.push(sep.clone());
        spans.push(Span::styled("VRAM ", Style::default().fg(Color::Gray)));
        spans.push(Span::styled(vram, Style::default().fg(Color::Magenta)));
    }
    spans.push(sep.clone());
    spans.push(Span::styled("daemon ", Style::default().fg(Color::Gray)));
    spans.push(daemon_span);
    spans.push(sep);
    spans.push(Span::styled(
        format!("[{}]", state.lang.code()),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ));

    let widget = Paragraph::new(Line::from(spans)).block(rounded_block(
        title.to_string(),
        HEADER_ACCENT,
        HEADER_ACCENT,
    ));
    frame.render_widget(widget, area);
}

fn render_body(frame: &mut Frame<'_>, area: Rect, state: &MenuState) -> MenuHitMap {
    if area.width >= BODY_SPLIT_COLS {
        let columns = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
            .split(area);
        let hit = render_list(frame, columns[0], state);
        render_inspector(frame, columns[1], state);
        hit
    } else {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(area);
        let hit = render_list(frame, rows[0], state);
        render_inspector(frame, rows[1], state);
        hit
    }
}

fn category_marker(category: MenuCategory) -> (&'static str, Color) {
    match category {
        MenuCategory::Observe => ("●", Color::Cyan),
        MenuCategory::Diagnostics => ("◆", Color::LightBlue),
        MenuCategory::Operations => ("▲", Color::Yellow),
        MenuCategory::Maintenance => ("■", Color::Gray),
    }
}

fn safety_style(safety: MenuSafety) -> Style {
    match safety {
        MenuSafety::ReadOnly => Style::default().fg(Color::Green),
        MenuSafety::Interactive => Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
        MenuSafety::MutatingConfirm => Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    }
}

fn build_list_item(
    item: &MenuItem,
    lang: Language,
    title_w: usize,
    show_sudo: bool,
) -> ListItem<'static> {
    let (dot, dot_color) = category_marker(item.category);
    let title = truncate_text(item.title(lang), title_w);
    let mut spans = vec![
        Span::styled(
            format!("[{}] ", item.hotkey),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("{dot} "), Style::default().fg(dot_color)),
        Span::styled(
            format!("{title:<title_w$} "),
            Style::default().fg(Color::White),
        ),
        Span::styled(
            format!("{:<9}", item.safety.badge(lang)),
            safety_style(item.safety),
        ),
    ];
    if show_sudo && item.requires_root {
        spans.push(Span::styled(
            " sudo",
            Style::default()
                .fg(Color::LightRed)
                .add_modifier(Modifier::BOLD),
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
                " Commands ({}/{}) — /{} ",
                state.visible.len(),
                MENU_ITEMS.len(),
                state.filter
            ),
            Language::PtBr => format!(
                " Comandos ({}/{}) — /{} ",
                state.visible.len(),
                MENU_ITEMS.len(),
                state.filter
            ),
        }
    };

    let inner_w = usize::from(area.width.saturating_sub(LIST_CHROME_COLS));
    let show_sudo = inner_w >= LIST_MIN_SUDO_INNER_W;
    let suffix_w = 10 + if show_sudo { 5 } else { 0 };
    let title_w = inner_w.saturating_sub(6 + suffix_w + 1).clamp(14, 30);

    let items: Vec<ListItem<'_>> = if state.visible.is_empty() {
        let empty = match state.lang {
            Language::En => "No commands match the active filter. Press Esc to reset.",
            Language::PtBr => "Nenhum comando corresponde ao filtro. Pressione Esc para limpar.",
        };
        vec![ListItem::new(Line::from(Span::styled(
            empty,
            Style::default().fg(Color::Gray),
        )))]
    } else {
        state
            .visible
            .iter()
            .map(|&idx| build_list_item(&MENU_ITEMS[idx], state.lang, title_w, show_sudo))
            .collect()
    };

    let mut list_state = ListState::default();
    if !state.visible.is_empty() {
        list_state.select(Some(state.selected_pos));
    }

    let block = rounded_block(list_title, Color::White, PANEL_BORDER);
    let list_inner = block.inner(area);
    let list = List::new(items)
        .block(block)
        .highlight_style(
            Style::default()
                .bg(SELECTION_BG)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");

    frame.render_stateful_widget(list, area, &mut list_state);
    MenuHitMap {
        list_inner,
        list_offset: list_state.offset(),
    }
}

fn build_inspector_lines(
    item: &MenuItem,
    lang: Language,
    last_status: Option<&str>,
) -> Vec<Line<'static>> {
    let (cat_lbl, cmd_lbl, safety_lbl, priv_lbl, priv_val, run_hint) = match lang {
        Language::En => (
            "Category ",
            "Executes",
            "Posture  ",
            "Privilege",
            if item.requires_root {
                " root / sudo required"
            } else {
                " standard user or root"
            },
            format!("Press [{}], [Enter], or Click to run", item.hotkey),
        ),
        Language::PtBr => (
            "Categoria",
            "Comando ",
            "Postura  ",
            "Permissão",
            if item.requires_root {
                " requer root / sudo"
            } else {
                " usuário comum ou root"
            },
            format!(
                "Pressione [{}], [Enter] ou clique para executar",
                item.hotkey
            ),
        ),
    };
    let (dot, dot_color) = category_marker(item.category);
    let mut out = vec![
        Line::from(vec![
            Span::styled(
                format!("[{}] ", item.hotkey),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                item.title(lang).to_string(),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(Span::styled(
            item.summary(lang).to_string(),
            Style::default().fg(Color::Gray),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(cat_lbl, Style::default().fg(Color::Gray)),
            Span::raw("  "),
            Span::styled(format!("{dot} "), Style::default().fg(dot_color)),
            Span::styled(item.category.label(lang), Style::default().fg(dot_color)),
        ]),
        Line::from(vec![
            Span::styled(safety_lbl, Style::default().fg(Color::Gray)),
            Span::raw("  "),
            Span::styled(item.safety.badge(lang), safety_style(item.safety)),
        ]),
        Line::from(vec![
            Span::styled(priv_lbl, Style::default().fg(Color::Gray)),
            Span::raw(" "),
            Span::styled(
                priv_val,
                Style::default().fg(if item.requires_root {
                    Color::LightRed
                } else {
                    Color::Green
                }),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(cmd_lbl, Style::default().fg(Color::Gray))),
        Line::from(Span::styled(
            format!(" $ {} ", item.command_preview),
            Style::default()
                .fg(Color::Green)
                .bg(SELECTION_BG)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            item.detail(lang).to_string(),
            Style::default().fg(Color::White),
        )),
        Line::from(""),
        Line::from(Span::styled(
            run_hint,
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
    ];
    if let Some(last) = last_status {
        out.push(Line::from(Span::styled(
            format!("Last: {last}"),
            Style::default().fg(Color::Yellow),
        )));
    }
    out
}

fn render_inspector(frame: &mut Frame<'_>, area: Rect, state: &MenuState) {
    let title = match state.lang {
        Language::En => " Command Inspector ",
        Language::PtBr => " Detalhes do Comando ",
    };
    let lines = match state.selected_item() {
        Some(item) => build_inspector_lines(item, state.lang, state.last_status.as_deref()),
        None => vec![Line::from(Span::styled(
            match state.lang {
                Language::En => "Select a command or clear the filter with Esc.",
                Language::PtBr => "Selecione um comando ou limpe o filtro com Esc.",
            },
            Style::default().fg(Color::Gray),
        ))],
    };

    let widget = Paragraph::new(lines)
        .wrap(Wrap { trim: true })
        .block(rounded_block(title.to_string(), Color::White, PANEL_BORDER));
    frame.render_widget(widget, area);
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
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  ({}/{})   ", state.visible.len(), MENU_ITEMS.len()),
                    Style::default().fg(Color::Cyan),
                ),
                Span::styled(
                    match state.lang {
                        Language::En => "[Enter] Apply  [Backspace] Del  [Esc] Clear",
                        Language::PtBr => "[Enter] Aplicar  [Backspace] Apagar  [Esc] Limpar",
                    },
                    Style::default().fg(Color::Gray),
                ),
            ]),
            Color::Yellow,
        ),
        MenuMode::Browse | MenuMode::Confirm { .. } => {
            let legend = match (state.lang, wide) {
                (Language::En, true) => {
                    "[a-z] Hotkey  [↑/↓ j/k / Mouse] Select  [Enter/Click] Run  [/] Filter  [l] EN/PT-BR  [r] Refresh  [q] Quit"
                }
                (Language::En, false) => {
                    "[a-z] Hotkey  [↑↓/Mouse] Move  [Enter/Click] Run  [/] Filter  [l] EN/PT  [r] Reload  [q] Quit"
                }
                (Language::PtBr, true) => {
                    "[a-z] Atalho  [↑/↓ j/k / Mouse] Mover  [Enter/Clique] Rodar  [/] Filtrar  [l] EN/PT-BR  [r] Atualizar  [q] Sair"
                }
                (Language::PtBr, false) => {
                    "[a-z] Atalho  [↑↓/Mouse] Mover  [Enter/Clique] Rodar  [/] Filtro  [l] EN/PT  [r] Atualiz.  [q] Sair"
                }
            };
            (
                match state.lang {
                    Language::En => " Controls ",
                    Language::PtBr => " Controles ",
                },
                Line::from(Span::styled(legend, Style::default().fg(Color::White))),
                PANEL_BORDER,
            )
        }
    };

    let footer =
        Paragraph::new(line).block(rounded_block(title.to_string(), border_color, border_color));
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
            " Confirmar Ação ",
            "Esta ação altera pressão de memória ou o estado ativo da cascata:",
            "[y] Sim, executar agora",
            "[n / Esc] Cancelar com segurança",
        ),
    };
    let lines = vec![
        Line::from(Span::styled(
            item.title(lang),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(prompt, Style::default().fg(Color::White))),
        Line::from(""),
        Line::from(Span::styled(
            format!(" $ {} ", item.command_preview),
            Style::default()
                .fg(Color::Green)
                .bg(SELECTION_BG)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                yes_lbl,
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("      "),
            Span::styled(
                no_lbl,
                Style::default()
                    .fg(Color::LightRed)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
    ];
    let modal = Paragraph::new(lines)
        .wrap(Wrap { trim: true })
        .block(rounded_block(
            title.to_string(),
            Color::Yellow,
            Color::Yellow,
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
        let mut terminal = Terminal::new(TestBackend::new(118, 32)).expect("test backend");

        let mut state = MenuState::new(Language::En);
        state.last_status = Some("ramshared status: ok".to_string());
        let mut hit = MenuHitMap::default();
        terminal
            .draw(|frame| {
                hit = render_menu(frame, &state, &header);
            })
            .expect("draw EN browse");
        assert!(hit.list_inner.width > 20);
        let en_text = buffer_text(&terminal);
        assert!(en_text.contains("RamShared Interactive Command Hub"));
        assert!(en_text.contains("ALIVE"));
        assert!(en_text.contains("ramshared top"));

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
        assert!(confirm.contains("Confirmar Ação"));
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
