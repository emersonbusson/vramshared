// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/tui/input.rs
//! Top navigation and exit intent.

use ratatui::crossterm::event::KeyEvent;

use super::{
    KeyCode, KeyModifiers, MonitorOptions, Observation, Screen, TuiHandoffState,
    benchmark::Benchmark,
};

pub(super) fn requests_exit(
    key: KeyEvent,
    ui: &mut TuiHandoffState,
    benchmark: &mut Benchmark,
    observation: &Observation,
    options: &MonitorOptions,
) -> bool {
    if key.code == KeyCode::Char('q')
        || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
    {
        return true;
    }
    if key.code == KeyCode::Char('c') && benchmark.owns_work() {
        benchmark.cancel();
        return false;
    }
    if benchmark.visible && key.code != KeyCode::Char('l') {
        benchmark.key(key.code, observation, options.benchmark_evidence.clone());
        if !benchmark.visible {
            ui.screen = Screen::Main;
        }
        return false;
    }
    let next = match key.code {
        KeyCode::Esc if ui.screen == Screen::Main => return true,
        KeyCode::Esc => Screen::Main,
        KeyCode::Char('p') => Screen::Pressure,
        KeyCode::Char('d') => Screen::Details,
        KeyCode::Char('?') => Screen::Help,
        KeyCode::Char('b') => {
            benchmark.visible = true;
            return false;
        }
        KeyCode::Char('l') => {
            ui.language = ui.language.toggle();
            return false;
        }
        _ => return false,
    };
    ui.screen = if ui.screen == next {
        Screen::Main
    } else {
        next
    };
    false
}
