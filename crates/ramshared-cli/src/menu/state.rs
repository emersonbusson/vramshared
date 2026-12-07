// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/menu/state.rs
//! Pure state machine for `ramshared menu`.
//!
//! Translates keyboard and mouse (hover, click, scroll) events into
//! deterministic transitions (`Browse`, `Filter`, `Confirm`) without
//! performing terminal I/O or subprocess execution.

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;

use crate::menu::catalog::{MENU_ITEMS, MenuItem, MenuSafety, filter_indices, find_by_hotkey};
use crate::monitor::Language;

pub(crate) const MAX_FILTER_LEN: usize = 64;
const PAGE_STEP: usize = 5;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct MenuHitMap {
    pub(crate) list_inner: Rect,
    pub(crate) list_offset: usize,
    /// Maps each visual list row (including non-interactive category dividers)
    /// to its index in `MenuState::visible`. Empty uses direct 1:1 mapping.
    pub(crate) row_to_visible: Vec<Option<usize>>,
}

impl MenuHitMap {
    pub(crate) fn row_at(&self, column: u16, row: u16, visible_len: usize) -> Option<usize> {
        let in_x =
            column >= self.list_inner.x && column < self.list_inner.x + self.list_inner.width;
        let in_y = row >= self.list_inner.y && row < self.list_inner.y + self.list_inner.height;
        if !in_x || !in_y {
            return None;
        }
        let visual_idx = self.list_offset + usize::from(row - self.list_inner.y);
        if self.row_to_visible.is_empty() {
            (visual_idx < visible_len).then_some(visual_idx)
        } else {
            self.row_to_visible
                .get(visual_idx)
                .copied()
                .flatten()
                .filter(|&pos| pos < visible_len)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MenuMode {
    Browse,
    Filter,
    Confirm { item_index: usize },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MenuTransition {
    Stay,
    RefreshHeader,
    Execute(usize),
    Quit,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MenuState {
    pub(crate) lang: Language,
    pub(crate) mode: MenuMode,
    pub(crate) filter: String,
    pub(crate) visible: Vec<usize>,
    pub(crate) selected_pos: usize,
    pub(crate) last_status: Option<String>,
}

impl MenuState {
    pub(crate) fn new(lang: Language) -> Self {
        Self {
            lang,
            mode: MenuMode::Browse,
            filter: String::new(),
            visible: (0..MENU_ITEMS.len()).collect(),
            selected_pos: 0,
            last_status: None,
        }
    }

    pub(crate) fn selected_item_index(&self) -> Option<usize> {
        self.visible.get(self.selected_pos).copied()
    }

    pub(crate) fn selected_item(&self) -> Option<&'static MenuItem> {
        self.selected_item_index().map(|index| &MENU_ITEMS[index])
    }

    fn move_down(&mut self) {
        if !self.visible.is_empty() {
            self.selected_pos = (self.selected_pos + 1) % self.visible.len();
        }
    }

    fn move_up(&mut self) {
        if !self.visible.is_empty() {
            self.selected_pos = if self.selected_pos == 0 {
                self.visible.len() - 1
            } else {
                self.selected_pos - 1
            };
        }
    }

    fn move_page_down(&mut self) {
        if !self.visible.is_empty() {
            self.selected_pos = (self.selected_pos + PAGE_STEP).min(self.visible.len() - 1);
        }
    }

    fn move_page_up(&mut self) {
        self.selected_pos = self.selected_pos.saturating_sub(PAGE_STEP);
    }

    fn move_home(&mut self) {
        self.selected_pos = 0;
    }

    fn move_end(&mut self) {
        if !self.visible.is_empty() {
            self.selected_pos = self.visible.len() - 1;
        }
    }

    fn rebuild_visible(&mut self) {
        self.visible = filter_indices(&self.filter);
        if self.visible.is_empty() {
            self.selected_pos = 0;
        } else if self.selected_pos >= self.visible.len() {
            self.selected_pos = self.visible.len() - 1;
        }
    }

    fn trigger_item(&mut self, item_index: usize) -> MenuTransition {
        let item = &MENU_ITEMS[item_index];
        match item.safety {
            MenuSafety::MutatingConfirm => {
                self.mode = MenuMode::Confirm { item_index };
                MenuTransition::Stay
            }
            MenuSafety::ReadOnly | MenuSafety::Interactive => MenuTransition::Execute(item_index),
        }
    }

    pub(crate) fn handle_mouse(&mut self, mouse: MouseEvent, hit: &MenuHitMap) -> MenuTransition {
        if matches!(self.mode, MenuMode::Confirm { .. }) {
            return MenuTransition::Stay;
        }
        match mouse.kind {
            MouseEventKind::Moved => {
                if let Some(pos) = hit.row_at(mouse.column, mouse.row, self.visible.len()) {
                    self.selected_pos = pos;
                }
                MenuTransition::Stay
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(pos) = hit.row_at(mouse.column, mouse.row, self.visible.len()) {
                    self.selected_pos = pos;
                    self.mode = MenuMode::Browse;
                    if let Some(item_index) = self.selected_item_index() {
                        return self.trigger_item(item_index);
                    }
                }
                MenuTransition::Stay
            }
            MouseEventKind::ScrollDown => {
                self.move_down();
                MenuTransition::Stay
            }
            MouseEventKind::ScrollUp => {
                self.move_up();
                MenuTransition::Stay
            }
            _ => MenuTransition::Stay,
        }
    }

    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> MenuTransition {
        if key.kind == KeyEventKind::Release {
            return MenuTransition::Stay;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return MenuTransition::Quit;
        }

        match self.mode {
            MenuMode::Confirm { item_index } => self.handle_confirm_key(item_index, key.code),
            MenuMode::Filter => self.handle_filter_key(key.code),
            MenuMode::Browse => self.handle_browse_key(key.code),
        }
    }

    fn handle_confirm_key(&mut self, item_index: usize, code: KeyCode) -> MenuTransition {
        match code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.mode = MenuMode::Browse;
                MenuTransition::Execute(item_index)
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.mode = MenuMode::Browse;
                MenuTransition::Stay
            }
            // Deliberately ignore Enter and stray keys so an accidental
            // double-Enter can never confirm a mutating action.
            _ => MenuTransition::Stay,
        }
    }

    fn handle_filter_key(&mut self, code: KeyCode) -> MenuTransition {
        match code {
            KeyCode::Esc => {
                self.filter.clear();
                self.rebuild_visible();
                self.mode = MenuMode::Browse;
            }
            KeyCode::Enter => {
                self.mode = MenuMode::Browse;
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.rebuild_visible();
            }
            KeyCode::Down => self.move_down(),
            KeyCode::Up => self.move_up(),
            KeyCode::Char(ch)
                if !ch.is_control() && self.filter.chars().count() < MAX_FILTER_LEN =>
            {
                self.filter.push(ch);
                self.rebuild_visible();
            }
            _ => {}
        }
        MenuTransition::Stay
    }

    fn handle_browse_key(&mut self, code: KeyCode) -> MenuTransition {
        match code {
            KeyCode::Char('q') => MenuTransition::Quit,
            KeyCode::Esc => {
                if !self.filter.is_empty() {
                    self.filter.clear();
                    self.rebuild_visible();
                    MenuTransition::Stay
                } else {
                    MenuTransition::Quit
                }
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                self.move_down();
                MenuTransition::Stay
            }
            KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                self.move_up();
                MenuTransition::Stay
            }
            KeyCode::PageDown => {
                self.move_page_down();
                MenuTransition::Stay
            }
            KeyCode::PageUp => {
                self.move_page_up();
                MenuTransition::Stay
            }
            KeyCode::Home => {
                self.move_home();
                MenuTransition::Stay
            }
            KeyCode::End => {
                self.move_end();
                MenuTransition::Stay
            }
            KeyCode::Char('l') | KeyCode::Char('L') => {
                self.lang = self.lang.toggle();
                MenuTransition::Stay
            }
            KeyCode::Char('/') => {
                self.mode = MenuMode::Filter;
                MenuTransition::Stay
            }
            KeyCode::Char('r') | KeyCode::Char('R') => MenuTransition::RefreshHeader,
            KeyCode::Enter => match self.selected_item_index() {
                Some(index) => self.trigger_item(index),
                None => MenuTransition::Stay,
            },
            KeyCode::Char(ch) => match find_by_hotkey(ch) {
                Some(item_index) => {
                    if let Some(pos) = self.visible.iter().position(|&idx| idx == item_index) {
                        self.selected_pos = pos;
                    }
                    self.trigger_item(item_index)
                }
                None => MenuTransition::Stay,
            },
            _ => MenuTransition::Stay,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]
    use super::*;
    use crate::menu::catalog::MenuAction;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn readonly_hotkey_executes_directly_and_mutating_hotkey_requires_confirm() {
        let mut state = MenuState::new(Language::En);

        let status_idx = find_by_hotkey('s').expect("status hotkey exists");
        assert_eq!(
            state.handle_key(press(KeyCode::Char('s'))),
            MenuTransition::Execute(status_idx)
        );
        assert_eq!(state.mode, MenuMode::Browse);

        let down_idx = find_by_hotkey('x').expect("down hotkey exists");
        assert_eq!(
            state.handle_key(press(KeyCode::Char('x'))),
            MenuTransition::Stay
        );
        assert_eq!(
            state.mode,
            MenuMode::Confirm {
                item_index: down_idx
            }
        );

        // Accidental Enter must NOT confirm a mutating action.
        assert_eq!(
            state.handle_key(press(KeyCode::Enter)),
            MenuTransition::Stay
        );
        assert_eq!(
            state.mode,
            MenuMode::Confirm {
                item_index: down_idx
            }
        );

        // Explicit 'y' confirms and returns to Browse.
        assert_eq!(
            state.handle_key(press(KeyCode::Char('y'))),
            MenuTransition::Execute(down_idx)
        );
        assert_eq!(state.mode, MenuMode::Browse);
        assert_eq!(MENU_ITEMS[down_idx].action, MenuAction::Down);
    }

    #[test]
    fn confirm_cancel_and_language_toggle_are_idempotent() {
        let mut state = MenuState::new(Language::En);
        let initial = state.clone();

        assert_eq!(
            state.handle_key(press(KeyCode::Char('l'))),
            MenuTransition::Stay
        );
        assert_eq!(state.lang, Language::PtBr);
        assert_eq!(
            state.handle_key(press(KeyCode::Char('l'))),
            MenuTransition::Stay
        );
        assert_eq!(state, initial);

        for cancel_key in [KeyCode::Char('n'), KeyCode::Esc] {
            let stress_idx = find_by_hotkey('b').expect("stress hotkey exists");
            assert_eq!(
                state.handle_key(press(KeyCode::Char('b'))),
                MenuTransition::Stay
            );
            assert_eq!(
                state.mode,
                MenuMode::Confirm {
                    item_index: stress_idx
                }
            );
            assert_eq!(state.handle_key(press(cancel_key)), MenuTransition::Stay);
            assert_eq!(state.mode, MenuMode::Browse);
        }

        let mut release = press(KeyCode::Char('q'));
        release.kind = KeyEventKind::Release;
        assert_eq!(state.handle_key(release), MenuTransition::Stay);
        assert_eq!(
            state.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            MenuTransition::Quit
        );
    }

    #[test]
    fn filter_mode_never_executes_unmatched_or_mutating_input() {
        let mut state = MenuState::new(Language::En);
        assert_eq!(
            state.handle_key(press(KeyCode::Char('/'))),
            MenuTransition::Stay
        );
        assert_eq!(state.mode, MenuMode::Filter);

        for ch in "xyz_no_match".chars() {
            assert_eq!(
                state.handle_key(press(KeyCode::Char(ch))),
                MenuTransition::Stay
            );
        }
        assert!(state.visible.is_empty());
        assert_eq!(state.selected_item(), None);

        assert_eq!(
            state.handle_key(press(KeyCode::Enter)),
            MenuTransition::Stay
        );
        assert_eq!(state.mode, MenuMode::Browse);
        assert_eq!(
            state.handle_key(press(KeyCode::Enter)),
            MenuTransition::Stay
        );

        assert_eq!(state.handle_key(press(KeyCode::Esc)), MenuTransition::Stay);
        assert!(state.filter.is_empty());
        assert_eq!(state.visible.len(), MENU_ITEMS.len());

        // Extended keyboard navigation (PageDown, PageUp, End, Home, Tab, BackTab).
        state.handle_key(press(KeyCode::PageDown));
        assert_eq!(state.selected_pos, PAGE_STEP);
        state.handle_key(press(KeyCode::PageUp));
        assert_eq!(state.selected_pos, 0);
        state.handle_key(press(KeyCode::End));
        assert_eq!(state.selected_pos, MENU_ITEMS.len() - 1);
        state.handle_key(press(KeyCode::Home));
        assert_eq!(state.selected_pos, 0);
        state.handle_key(press(KeyCode::Tab));
        assert_eq!(state.selected_pos, 1);
        state.handle_key(press(KeyCode::BackTab));
        assert_eq!(state.selected_pos, 0);

        // Mouse hover updates selection; left click runs read-only or opens confirm for mutating.
        let hit = MenuHitMap {
            list_inner: Rect::new(2, 4, 50, 15),
            list_offset: 0,
            row_to_visible: Vec::new(),
        };
        assert_eq!(
            state.handle_mouse(mouse(MouseEventKind::Moved, 10, 5), &hit),
            MenuTransition::Stay
        );
        assert_eq!(state.selected_pos, 1);
        assert_eq!(
            state.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 10, 5), &hit),
            MenuTransition::Execute(1)
        );
        assert_eq!(
            state.handle_mouse(mouse(MouseEventKind::ScrollDown, 10, 5), &hit),
            MenuTransition::Stay
        );
        assert_eq!(state.selected_pos, 2);
        assert_eq!(
            state.handle_mouse(mouse(MouseEventKind::ScrollUp, 10, 5), &hit),
            MenuTransition::Stay
        );
        assert_eq!(state.selected_pos, 1);

        // Grouped visual map ignores category header rows (`None`) and resolves command rows.
        let grouped_hit = MenuHitMap {
            list_inner: Rect::new(2, 4, 50, 15),
            list_offset: 0,
            row_to_visible: vec![None, Some(0), Some(1)],
        };
        assert_eq!(
            state.handle_mouse(mouse(MouseEventKind::Moved, 10, 4), &grouped_hit),
            MenuTransition::Stay
        );
        assert_eq!(state.selected_pos, 1);
        assert_eq!(
            state.handle_mouse(mouse(MouseEventKind::Moved, 10, 5), &grouped_hit),
            MenuTransition::Stay
        );
        assert_eq!(state.selected_pos, 0);

        // Mouse clicks inside Confirm modal are safely ignored.
        let down_idx = find_by_hotkey('x').expect("down");
        state.mode = MenuMode::Confirm {
            item_index: down_idx,
        };
        assert_eq!(
            state.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 10, 4), &hit),
            MenuTransition::Stay
        );
        state.mode = MenuMode::Browse;
        assert_eq!(
            state.handle_key(press(KeyCode::Char('r'))),
            MenuTransition::RefreshHeader
        );
        assert_eq!(state.handle_key(press(KeyCode::Esc)), MenuTransition::Quit);
    }
}
