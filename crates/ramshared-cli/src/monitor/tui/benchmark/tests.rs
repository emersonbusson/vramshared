// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/tui/benchmark/tests.rs
#![allow(clippy::unwrap_used)]

use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};

use crate::monitor::MonitorOptions;
use crate::monitor::dashboard::Screen;
use crate::monitor::tests::observation;
use crate::monitor::tui::handoff::TuiHandoffState;
use crate::monitor::tui::input::requests_exit;
use crate::stress::campaign::tests::{comparison_receipt, held_session};

use super::*;

fn draw(bench: &Benchmark, language: Language) -> String {
    let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
    terminal.draw(|frame| bench.draw(frame, language)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn benchmark_graph_preserves_a_peak_when_samples_share_a_column() {
    let template = comparison_receipt(Mode::Tiers, 10.0).samples[0];
    let sample = |elapsed_ms: u64, psi: Option<f64>| {
        let mut value = serde_json::to_value(template).unwrap();
        value["elapsed_ms"] = elapsed_ms.into();
        value["memory_psi_full_pct"] = serde_json::json!(psi);
        serde_json::from_value::<Sample>(value).unwrap()
    };
    let mut lines = Vec::new();
    let mut samples = [
        sample(0, Some(0.0)),
        sample(40, Some(8.0)),
        sample(49, Some(1.0)),
        sample(100, None),
    ];
    let benchmark = Benchmark::default();
    benchmark.append_graphs(&mut lines, &samples, 3);
    let pressure = lines
        .iter()
        .find(|line| line.to_string().contains("PSI full %"))
        .unwrap();
    assert!(pressure.to_string().ends_with("█   — / 8.0"), "{pressure}");

    lines.clear();
    samples[3] = sample(100, Some(0.0));
    benchmark.append_graphs(&mut lines, &samples, 3);
    let pressure = lines
        .iter()
        .find(|line| line.to_string().contains("PSI full %"))
        .unwrap();
    assert!(
        pressure.to_string().ends_with("█ ▁ 0.0 / 8.0"),
        "{pressure}"
    );
}

#[test]
fn benchmark_tab_starts_cancels_and_renders_measured_series() {
    let mut bench = Benchmark {
        visible: true,
        ..Benchmark::default()
    };
    let idle = draw(&bench, Language::PtBr);
    for label in ["Iniciar", "Cancelar", "Voltar", "Rodadas 3", "02:30"] {
        assert!(idle.contains(label), "{label} missing");
    }
    let (session, observed, release) = held_session();
    bench.handle_key(KeyCode::Enter, |profile| {
        assert_eq!(profile.rounds(), 3);
        Ok(session)
    });
    assert!(bench.owns_work());
    bench.handle_key(KeyCode::Enter, |_| {
        panic!("start replay must keep the first owner")
    });
    bench.handle_key(KeyCode::Esc, |_| panic!("back cannot start"));
    assert!(!bench.visible);
    assert!(bench.owns_work());
    let background = bench.background_status(Language::En).unwrap();
    assert!(background.contains("Bench RUNNING"), "{background}");
    assert!(background.contains("[b] view"), "{background}");
    assert!(background.contains("[c] cancel"), "{background}");
    assert!(background.contains("[q] quit"), "{background}");
    let localized = bench.background_status(Language::PtBr).unwrap();
    assert!(localized.chars().count() <= 80, "{localized}");
    assert!(localized.contains("[q] sair"), "{localized}");
    bench.handle_key(KeyCode::Char('c'), |_| panic!("cancel cannot start"));
    observed.recv_timeout(Duration::from_secs(1)).unwrap();
    let cancelling_status = bench.background_status(Language::En).unwrap();
    assert!(
        cancelling_status.contains("Bench CANCELLING"),
        "{cancelling_status}"
    );
    bench.poll();
    let cancelling = draw(&bench, Language::En);
    for label in [
        "Cancelling",
        "Round 3/3",
        "PSI full %",
        "ZRAM MiB",
        "VRAM MiB",
        "Fallback SSD MiB",
    ] {
        assert!(cancelling.contains(label), "{label} missing");
    }
    assert!(cancelling.contains('█'));
    assert_eq!(chart_bar(None, Some(3.0)), ' ');
    assert_eq!(chart_bar(Some(0.0), Some(3.0)), '▁');
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while bench.owns_work() && Instant::now() < deadline {
        bench.poll();
        std::thread::yield_now();
    }
    assert!(draw(&bench, Language::En).contains("Cancelled"));
    bench.handle_key(KeyCode::Char('g'), |_| panic!("graph switch cannot start"));
    let performance = draw(&bench, Language::En);
    for label in [
        "p99",
        "Verified MiB/s",
        "VRAM hits/s",
        "Origin reads/s",
        "Fallback SSD MiB/s",
        "/fixture/receipt.json",
    ] {
        assert!(performance.contains(label), "{label} missing");
    }
}

#[test]
fn background_status_cancel_and_reopen_keep_the_campaign_owned() {
    let (session, cancelled, release) = held_session();
    let mut bench = Benchmark {
        run: Some(session),
        ..Benchmark::default()
    };
    let mut ui = TuiHandoffState::default();
    let sample = observation(true, false);
    let options = MonitorOptions::default();
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

    assert!(!requests_exit(
        key(KeyCode::Char('c')),
        &mut ui,
        &mut bench,
        &sample,
        &options,
    ));
    cancelled.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(bench.owns_work());
    assert!(
        bench
            .background_status(Language::En)
            .unwrap()
            .contains("Bench CANCELLING")
    );

    assert!(!requests_exit(
        key(KeyCode::Char('b')),
        &mut ui,
        &mut bench,
        &sample,
        &options,
    ));
    assert!(bench.visible);
    assert!(!requests_exit(
        key(KeyCode::Esc),
        &mut ui,
        &mut bench,
        &sample,
        &options,
    ));
    assert!(!bench.visible);
    assert_eq!(ui.screen, Screen::Main);
    assert!(bench.owns_work());

    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while bench.owns_work() && Instant::now() < deadline {
        bench.poll();
        std::thread::yield_now();
    }
    assert!(!bench.owns_work());
}

#[test]
fn background_status_is_drawn_in_the_dashboard_footer() {
    let status = "Bench RUNNING 1/3 Measure 00:04 · [b] view · [c] cancel · [q] quit";
    let mut terminal = Terminal::new(TestBackend::new(100, 3)).unwrap();
    terminal
        .draw(|frame| draw_background_status(frame, status))
        .unwrap();
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .skip(200)
        .take(100)
        .map(|cell| cell.symbol())
        .collect();
    assert!(rendered.contains(status), "{rendered}");
}

#[test]
fn top_defers_reexec_while_campaign_owns_work() {
    let mut bench = Benchmark::default();
    assert!(bench.allows_restart());
    bench.visible = true;
    assert!(!bench.allows_restart());
    let (session, cancelled, release) = held_session();
    bench.handle_key(KeyCode::Enter, |_| Ok(session));
    bench.handle_key(KeyCode::Esc, |_| panic!("back cannot start"));
    bench.cancel();
    cancelled.recv_timeout(Duration::from_secs(1)).unwrap();
    bench.poll();
    assert!(!bench.allows_restart());
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while !bench.allows_restart() && Instant::now() < deadline {
        bench.poll();
        std::thread::yield_now();
    }
    assert!(bench.allows_restart());
}

#[test]
fn benchmark_shows_archive_failure_and_refuses_start_without_a_session() {
    let mut bench = Benchmark {
        visible: true,
        ..Benchmark::default()
    };
    for _ in 0..6 {
        bench.handle_key(KeyCode::Char('+'), |_| panic!("round changes cannot start"));
    }
    assert_eq!(bench.round_count, 5);
    for _ in 0..7 {
        bench.handle_key(KeyCode::Char('-'), |_| panic!("round changes cannot start"));
    }
    bench.handle_key(KeyCode::Char('m'), |_| panic!("mode changes cannot start"));
    bench.handle_key(KeyCode::Enter, |profile| {
        assert_eq!(profile, Profile::new(1, Mode::Resident));
        Err("fixture start failed".into())
    });
    assert!(draw(&bench, Language::PtBr).contains("fixture start failed"));
    let mut receipt = comparison_receipt(Mode::Resident, 5.0);
    receipt.outcome = Outcome::Halted;
    receipt.reason = Some("reserve changed".into());
    bench.finished = Some(Finished {
        receipt,
        archive: Err("storage unavailable".into()),
        comparison: Some(Err("reference differed")),
    });
    let buffer = draw(&bench, Language::En);
    for label in [
        "partial evidence",
        "reserve changed",
        "reference differed",
        "storage unavailable",
    ] {
        assert!(buffer.contains(label));
    }
}
