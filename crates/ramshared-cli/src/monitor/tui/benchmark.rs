// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/tui/benchmark.rs
//! Interactive campaign controls and phase-aligned charts.

mod status;

use std::path::PathBuf;

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::stress::campaign::{
    Context, DEFAULT_ROUNDS, Finished, MIB, Mode, Outcome, Phase, Profile, Sample, Session,
};

use super::{GPU_BUDGET_MAX_AGE_MS, Language, Observation};

pub(super) use status::draw_background_status;

pub(super) struct Benchmark {
    pub(super) visible: bool,
    round_count: u8,
    mode: Mode,
    performance_view: bool,
    run: Option<Session>,
    finished: Option<Finished>,
    error: Option<String>,
}

impl Default for Benchmark {
    fn default() -> Self {
        Self {
            visible: false,
            round_count: DEFAULT_ROUNDS,
            mode: Mode::Tiers,
            performance_view: false,
            run: None,
            finished: None,
            error: None,
        }
    }
}

impl Benchmark {
    pub(super) fn owns_work(&self) -> bool {
        self.run.is_some()
    }

    pub(super) fn allows_restart(&self) -> bool {
        !self.visible && !self.owns_work()
    }

    pub(super) fn cancel(&self) {
        if let Some(run) = &self.run {
            run.cancel();
        }
    }

    pub(super) fn poll(&mut self) {
        if let Some(finished) = self.run.as_mut().and_then(Session::poll) {
            self.run = None;
            match finished {
                Ok(finished) => self.finished = Some(finished),
                Err(error) => self.error = Some(error),
            };
        }
    }

    pub(super) fn key(
        &mut self,
        key: KeyCode,
        observation: &Observation,
        baseline: Option<PathBuf>,
    ) {
        self.handle_key(key, |profile| {
            let gpu = observation
                .gpu
                .as_ref()
                .filter(|gpu| {
                    observation.sample_age_ms <= GPU_BUDGET_MAX_AGE_MS
                        && gpu.is_fresh_at(observation.epoch_ms, GPU_BUDGET_MAX_AGE_MS)
                })
                .map(|gpu| gpu.adapter.clone());
            Session::start(
                profile,
                Context {
                    gpu,
                    ..Context::default()
                },
                baseline,
            )
        });
    }

    fn handle_key(&mut self, key: KeyCode, start: impl FnOnce(Profile) -> Result<Session, String>) {
        match key {
            KeyCode::Char('b') | KeyCode::Esc => self.visible = false,
            KeyCode::Char('c') => self.cancel(),
            KeyCode::Char('g') => self.performance_view = !self.performance_view,
            KeyCode::Char('m') if !self.owns_work() => {
                self.mode = match self.mode {
                    Mode::Tiers => Mode::Resident,
                    Mode::Resident => Mode::Tiers,
                };
            }
            KeyCode::Char('+') if !self.owns_work() => {
                self.round_count = (self.round_count + 1).min(5)
            }
            KeyCode::Char('-') if !self.owns_work() => {
                self.round_count = self.round_count.saturating_sub(1).max(1)
            }
            KeyCode::Enter | KeyCode::Char('s') if !self.owns_work() => {
                self.finished = None;
                self.error = None;
                match start(Profile::new(self.round_count, self.mode)) {
                    Ok(run) => self.run = Some(run),
                    Err(error) => self.error = Some(error),
                }
            }
            _ => {}
        }
    }

    pub(super) fn draw(&self, frame: &mut Frame<'_>, language: Language) {
        let area = frame.area();
        let mut lines = self.controls(language);
        let graph_width = usize::from(area.width.saturating_sub(39)).clamp(1, 80);
        if let Some(run) = &self.run {
            let clock = run.elapsed().as_secs();
            let state = if run.cancelling() {
                tr(
                    language,
                    "Cancelling · releasing test pages",
                    "Cancelando · liberando páginas do teste",
                )
            } else {
                tr(language, "Running", "Em execução")
            };
            lines.push(Line::from(format!(
                "{state}  {} / {}",
                time(clock),
                time(Profile::new(self.round_count, self.mode).seconds())
            )));
            run.progress(|progress| {
                if let Some(phase) = progress.phase {
                    lines.push(Line::from(format!(
                        "{} {}/{}  {}  {} MiB",
                        tr(language, "Round", "Rodada"),
                        progress.round,
                        self.round_count,
                        phase_label(phase, language),
                        progress.offered_bytes / MIB,
                    )));
                }
                self.append_graphs(&mut lines, &progress.samples, graph_width);
            });
        } else if let Some(result) = &self.finished {
            let receipt = &result.receipt;
            let status = match receipt.outcome {
                Outcome::Complete => tr(language, "Complete", "Concluído"),
                Outcome::Cancelled => tr(language, "Cancelled", "Cancelado"),
                Outcome::Refused => tr(language, "Refused", "Recusado"),
                Outcome::Halted => tr(
                    language,
                    "Stopped · partial evidence",
                    "Parou · evidência parcial",
                ),
            };
            lines.push(Line::from(format!(
                "{status}  {}  {} {}/{}",
                time(receipt.elapsed_ms / 1_000),
                tr(language, "Rounds", "Rodadas"),
                receipt.completed_rounds,
                receipt.profile.rounds(),
            )));
            if let Some(reason) = &receipt.reason {
                lines.push(Line::from(reason.as_str()));
            }
            if let Some((rate, p50, p99)) = receipt.performance() {
                lines.push(Line::from(format!(
                    "Verified MiB/s {rate:.1}  ·  p50 {p50:.2} ms  ·  p99 {p99:.2} ms"
                )));
            }
            let seen = receipt.activity(None);
            let mark = |active| if active { "✓" } else { "—" };
            lines.push(Line::from(format!(
                "{}  ZRAM {}  VRAM {}  SSD {}",
                tr(language, "Activity observed", "Atividade observada"),
                mark(seen.zram),
                mark(seen.vram),
                mark(seen.fallback_ssd),
            )));
            if !seen.zram || !seen.vram || !seen.fallback_ssd {
                lines.push(Line::from(tr(
                    language,
                    "— Tier activity unverified",
                    "— Atividade da camada sem comprovação",
                )));
            }
            if let Some(comparison) = &result.comparison {
                lines.push(Line::from(match comparison {
                    Ok(diff) => format!(
                        "Reference delta  ·  MiB/s {:+.1}%  ·  p99 {:+.1}%",
                        diff.throughput_delta_pct, diff.p99_delta_pct
                    ),
                    Err(reason) => format!("Reference  ·  {reason}"),
                }));
            }
            lines.push(Line::from(match &result.archive {
                Ok(path) => format!("JSON  {}", path.display()),
                Err(error) => format!("JSON  {error}"),
            }));
            self.append_graphs(&mut lines, &receipt.samples, graph_width);
        } else if let Some(error) = &self.error {
            lines.push(Line::from(error.as_str()));
        }
        frame.render_widget(
            Paragraph::new(lines).block(Block::bordered().title(" RamShared Benchmark ")),
            area,
        );
    }

    fn controls(&self, language: Language) -> Vec<Line<'_>> {
        let active = self.owns_work();
        let mode = match self.mode {
            Mode::Tiers => tr(language, "Tiers", "Camadas"),
            Mode::Resident => tr(language, "Resident control", "Controle residente"),
        };
        let view = if self.performance_view {
            tr(language, "Performance", "Desempenho")
        } else {
            tr(language, "Stress", "Stress")
        };
        vec![
            Line::from(vec![
                button(
                    tr(language, " [Enter] Start ", " [Enter] Iniciar "),
                    !active,
                ),
                button(tr(language, " [c] Cancel ", " [c] Cancelar "), active),
                button(tr(language, " [Esc] Back ", " [Esc] Voltar "), true),
                button(view, true),
                Span::raw(" [g]"),
            ]),
            Line::from(format!(
                "[+/-] {} {}  [m] {mode}  {} {}",
                tr(language, "Rounds", "Rodadas"),
                self.round_count,
                tr(language, "Target", "Alvo"),
                time(Profile::new(self.round_count, self.mode).seconds()),
            )),
        ]
    }

    fn append_graphs(&self, lines: &mut Vec<Line<'_>>, samples: &[Sample], width: usize) {
        let Some(last) = samples.last() else { return };
        let column = |sample: &Sample| {
            ((u128::from(sample.elapsed_ms) * (width - 1) as u128)
                / u128::from(last.elapsed_ms.max(1))) as usize
        };
        let mut phases = vec![' '; width];
        for sample in samples {
            phases[column(sample)] = sample.phase.marker();
        }
        lines.push(Line::from(format!(
            "{:>18}  {}",
            "Phase / time",
            phases.into_iter().collect::<String>()
        )));
        let series = if self.performance_view {
            PERFORMANCE
        } else {
            STRESS
        };
        for (label, read) in series {
            let mut values = vec![None::<f64>; width];
            let mut latest = None;
            for (index, sample) in samples.iter().enumerate() {
                let previous = index
                    .checked_sub(1)
                    .and_then(|previous| samples.get(previous));
                latest = read(sample, previous).filter(|value| value.is_finite() && *value >= 0.0);
                if let Some(value) = latest {
                    let slot = &mut values[column(sample)];
                    *slot = Some(slot.map_or(value, |peak| peak.max(value)));
                }
            }
            let peak = values.iter().flatten().copied().reduce(f64::max);
            let plot: String = values
                .into_iter()
                .map(|value| chart_bar(value, peak))
                .collect();
            let format = |value: Option<f64>| {
                value.map_or_else(|| "—".into(), |value| format!("{value:.1}"))
            };
            lines.push(Line::from(format!(
                "{label:>18}  {plot} {} / {}",
                format(latest),
                format(peak)
            )));
        }
        lines.push(Line::from(
            "B baseline  R ramp  M measure  L release  C recovery  ·  last / peak",
        ));
    }
}

type Chart = (&'static str, fn(&Sample, Option<&Sample>) -> Option<f64>);

const STRESS: &[Chart] = &[
    ("PSI full %", |sample, _| sample.pressure_pct()),
    ("Stall ms/s", Sample::stall_ms_per_sec),
    ("RAM avail MiB", |sample, _| sample.ram_mib()),
    ("ZRAM MiB", |sample, _| sample.zram_mib()),
    ("VRAM MiB", |sample, _| sample.vram_mib()),
    ("Fallback SSD MiB", |sample, _| sample.ssd_mib()),
];

const PERFORMANCE: &[Chart] = &[
    ("Verified MiB/s", |sample, _| sample.verified_mib_per_sec()),
    ("Verify pass ms", |sample, _| sample.latency_ms()),
    ("ZRAM I/O MiB/s", Sample::zram_mib_per_sec),
    ("VRAM hits/s", Sample::vram_hits_per_sec),
    ("Origin reads/s", Sample::origin_reads_per_sec),
    ("Origin write MiB/s", Sample::origin_write_mib_per_sec),
    ("Fallback SSD MiB/s", Sample::ssd_mib_per_sec),
];

fn chart_bar(value: Option<f64>, peak: Option<f64>) -> char {
    let Some(value) = value else { return ' ' };
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let index = peak
        .filter(|peak| *peak > 0.0)
        .map_or(0, |peak| (value / peak * 7.0).round() as usize);
    BARS[index.min(BARS.len() - 1)]
}

fn button(label: &'static str, enabled: bool) -> Span<'static> {
    let style = if enabled {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Gray)
    };
    Span::styled(label, style)
}

fn phase_label(phase: Phase, language: Language) -> &'static str {
    match phase {
        Phase::Preflight => tr(language, "Preflight", "Verificação"),
        Phase::Ramp => tr(language, "Ramp", "Subida"),
        Phase::Measure => tr(language, "Measure", "Medição"),
        Phase::Release => tr(language, "Release", "Liberação"),
        Phase::Recover => tr(language, "Recovery", "Recuperação"),
    }
}

fn time(seconds: u64) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

fn tr(language: Language, english: &'static str, portuguese: &'static str) -> &'static str {
    match language {
        Language::En => english,
        Language::PtBr => portuguese,
    }
}

#[cfg(test)]
mod tests;
