// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/tui/benchmark/status.rs
//! Compact visibility for an owned benchmark hidden behind the dashboard.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::Paragraph;

use super::{Benchmark, Language, phase_label, time, tr};

impl Benchmark {
    pub(in crate::monitor::tui) fn background_status(&self, language: Language) -> Option<String> {
        if self.visible {
            return None;
        }
        let run = self.run.as_ref()?;
        let state = if run.cancelling() {
            tr(language, "CANCELLING", "CANCELANDO")
        } else {
            tr(language, "RUNNING", "EM EXECUÇÃO")
        };
        let mut progress_label = tr(language, "starting", "iniciando").to_string();
        run.progress(|progress| {
            if let Some(phase) = progress.phase {
                progress_label = format!(
                    "{}/{} {}",
                    progress.round,
                    self.round_count,
                    phase_label(phase, language),
                );
            }
        });
        Some(format!(
            "Bench {state} {progress_label} {} · [b] {} · [c] {} · [q] {}",
            time(run.elapsed().as_secs()),
            tr(language, "view", "ver"),
            tr(language, "cancel", "cancelar"),
            tr(language, "quit", "sair"),
        ))
    }
}

pub(in crate::monitor::tui) fn draw_background_status(frame: &mut Frame<'_>, status: &str) {
    let area = frame.area();
    if area.height == 0 {
        return;
    }
    frame.render_widget(
        Paragraph::new(status),
        Rect::new(
            area.x,
            area.y.saturating_add(area.height.saturating_sub(1)),
            area.width,
            1,
        ),
    );
}
