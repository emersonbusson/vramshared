// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/menu/mod.rs
//! Interactive Command Hub (`ramshared menu [--lang en|pt-BR]`).
//!
//! Enforces fail-closed non-TTY refusal, RAII alternate-screen custody around
//! child CLI invocations, and zero-subprocess live status header refreshes.

pub(crate) mod catalog;
pub(crate) mod exec;
pub(crate) mod render;
pub(crate) mod state;

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event};
use ratatui::crossterm::execute;

use crate::cascade::{CACHE_STATUS_FILE, CacheState, PID_FILE, cache_state_from_status};
use crate::cli_dispatch::SystemCliActions;
use crate::menu::catalog::MENU_ITEMS;
use crate::menu::exec::{ContinueResult, run_menu_action, wait_for_continue};
use crate::menu::render::render_menu;
use crate::menu::state::{MenuHitMap, MenuState, MenuTransition};
use crate::monitor::{GPU_BUDGET_MAX_AGE_MS, Language};
use crate::tty_format::format_kib_human;

const POLL_INTERVAL: Duration = Duration::from_millis(120);
const PROC_MEMINFO_PATH: &str = "/proc/meminfo";
const PROC_SWAPS_PATH: &str = "/proc/swaps";
const PROC_ROOT_PATH: &str = "/proc";

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct MenuHeaderSummary {
    pub(crate) ram_used_kib: Option<u64>,
    pub(crate) ram_total_kib: Option<u64>,
    pub(crate) zram_used_kib: Option<u64>,
    pub(crate) zram_size_kib: Option<u64>,
    pub(crate) vram_cache_summary: Option<String>,
    pub(crate) daemon_alive: bool,
}

fn current_unix_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
}

/// Parse zero-subprocess header telemetry from raw procfs / runtime JSON text
/// using the current wall clock for cache-status freshness validation.
pub(crate) fn parse_header_summary(
    meminfo: Option<&str>,
    swaps: Option<&str>,
    cache_json: Option<&str>,
    daemon_alive: bool,
) -> MenuHeaderSummary {
    parse_header_summary_at(meminfo, swaps, cache_json, daemon_alive, current_unix_ms())
}

/// Parse zero-subprocess header telemetry using the shared `cascade/snapshot`
/// freshness and daemon-liveness contract (`A10`).
pub(crate) fn parse_header_summary_at(
    meminfo: Option<&str>,
    swaps: Option<&str>,
    cache_json: Option<&str>,
    daemon_alive: bool,
    now_unix_ms: Option<u64>,
) -> MenuHeaderSummary {
    let mut summary = MenuHeaderSummary {
        daemon_alive,
        ..MenuHeaderSummary::default()
    };

    if let Some(text) = meminfo {
        let mut total = None;
        let mut avail = None;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u64>().ok());
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u64>().ok());
            }
        }
        if let (Some(t), Some(a)) = (total, avail) {
            summary.ram_total_kib = Some(t);
            summary.ram_used_kib = Some(t.saturating_sub(a));
        }
    }

    if let Some(text) = swaps {
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 4
                && cols[0].starts_with("/dev/zram")
                && let (Ok(size), Ok(used)) = (cols[2].parse::<u64>(), cols[3].parse::<u64>())
            {
                summary.zram_size_kib = Some(size);
                summary.zram_used_kib = Some(used);
                break;
            }
        }
    }

    if let Some(text) = cache_json {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(text) {
            let published = val.get("cache_state").and_then(serde_json::Value::as_str);
            let ok_flag = val.get("ok").and_then(serde_json::Value::as_bool);
            let written_at = val
                .get("written_at_unix_ms")
                .and_then(serde_json::Value::as_u64);
            let is_stale = match (written_at, now_unix_ms) {
                (Some(ts), Some(now)) => now < ts || now.saturating_sub(ts) > GPU_BUDGET_MAX_AGE_MS,
                // Active/Restricted claims require a verifiable fresh timestamp.
                (None, _) if matches!(published, Some("ACTIVE" | "RESTRICTED")) => true,
                _ => false,
            };
            let cache_status_ok = ok_flag != Some(false) && !is_stale;
            let state = cache_state_from_status(published, daemon_alive, cache_status_ok);
            let cached_kib = val
                .get("vram_cached_kib")
                .and_then(serde_json::Value::as_u64);
            let headroom_kib = val
                .get("gpu_headroom_kib")
                .and_then(serde_json::Value::as_u64);
            summary.vram_cache_summary = Some(match state {
                CacheState::Active => match (cached_kib, headroom_kib) {
                    (Some(used), _) if used > 0 => format!("ACTIVE {}", format_kib_human(used)),
                    (_, Some(free)) if free > 0 => {
                        format!("ACTIVE ({} free)", format_kib_human(free))
                    }
                    _ => "ACTIVE".to_string(),
                },
                CacheState::Restricted => "RESTRICTED".to_string(),
                CacheState::Off => "OFF".to_string(),
                CacheState::Stuck => "STUCK".to_string(),
                CacheState::Unavailable => {
                    if is_stale && daemon_alive {
                        "STALE".to_string()
                    } else {
                        "UNAVAILABLE".to_string()
                    }
                }
            });
        } else if daemon_alive {
            summary.vram_cache_summary = Some("UNAVAILABLE".to_string());
        }
    } else if daemon_alive {
        summary.vram_cache_summary = Some("UNAVAILABLE".to_string());
    }

    summary
}

/// Zero-subprocess live header refresh (`contract requirement`) reusing canonical cascade runtime paths.
pub(crate) fn load_live_header_summary() -> MenuHeaderSummary {
    load_live_header_summary_at(
        Path::new(PROC_MEMINFO_PATH),
        Path::new(PROC_SWAPS_PATH),
        Path::new(CACHE_STATUS_FILE),
        Path::new(PID_FILE),
        Path::new(PROC_ROOT_PATH),
    )
}

fn load_live_header_summary_at(
    meminfo_path: &Path,
    swaps_path: &Path,
    cache_path: &Path,
    pid_path: &Path,
    proc_root: &Path,
) -> MenuHeaderSummary {
    let meminfo = fs::read_to_string(meminfo_path).ok();
    let swaps = fs::read_to_string(swaps_path).ok();
    let cache_json = fs::read_to_string(cache_path).ok();
    let daemon_alive = fs::read_to_string(pid_path)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .and_then(|pid| fs::read_to_string(proc_root.join(pid.to_string()).join("comm")).ok())
        .is_some_and(|comm| comm.trim() == "ramsharedd");
    parse_header_summary(
        meminfo.as_deref(),
        swaps.as_deref(),
        cache_json.as_deref(),
        daemon_alive,
    )
}

/// Injectable I/O seam for `menu_loop` so the complete TUI lifecycle is unit-testable.
pub(crate) trait MenuRuntime {
    fn next_event(&mut self, timeout: Duration) -> Option<Event>;
    fn load_header(&mut self) -> MenuHeaderSummary;
    fn execute_action(&mut self, item_index: usize, lang: Language) -> ExitCode;
    fn wait_continue(&mut self, lang: Language, exit: ExitCode) -> ContinueResult;
}

/// Outcome of one alternate-screen menu cycle before leaving raw mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MenuCycleOutcome {
    Execute(usize),
    Quit,
}

/// Runs one alternate-screen interactive cycle until the operator selects an action or quits.
pub(crate) fn run_menu_cycle<B: Backend>(
    terminal: &mut Terminal<B>,
    state: &mut MenuState,
    header: &mut MenuHeaderSummary,
    runtime: &mut dyn MenuRuntime,
) -> io::Result<MenuCycleOutcome> {
    let mut hit_map = MenuHitMap::default();
    loop {
        terminal
            .draw(|frame| {
                hit_map = render_menu(frame, state, header);
            })
            .map_err(|error| io::Error::other(error.to_string()))?;
        let transition = match runtime.next_event(POLL_INTERVAL) {
            Some(Event::Key(key)) => state.handle_key(key),
            Some(Event::Mouse(mouse)) => state.handle_mouse(mouse, &hit_map),
            _ => MenuTransition::Stay,
        };
        match transition {
            MenuTransition::Stay => {}
            MenuTransition::RefreshHeader => {
                *header = runtime.load_header();
            }
            MenuTransition::Execute(index) => return Ok(MenuCycleOutcome::Execute(index)),
            MenuTransition::Quit => return Ok(MenuCycleOutcome::Quit),
        }
    }
}

/// Orchestrates multi-cycle execution: draw in TUI -> exit TUI -> run action -> pause -> re-enter TUI.
pub(crate) fn run_menu_session<B, F>(
    lang: Language,
    runtime: &mut dyn MenuRuntime,
    mut with_terminal: F,
) -> io::Result<ExitCode>
where
    B: Backend,
    F: FnMut(
        &mut dyn FnMut(&mut Terminal<B>) -> io::Result<MenuCycleOutcome>,
    ) -> io::Result<MenuCycleOutcome>,
{
    let mut state = MenuState::new(lang);
    let mut header = runtime.load_header();

    loop {
        let outcome = with_terminal(&mut |terminal| {
            run_menu_cycle(terminal, &mut state, &mut header, runtime)
        })?;
        match outcome {
            MenuCycleOutcome::Quit => return Ok(ExitCode::SUCCESS),
            MenuCycleOutcome::Execute(item_index) => {
                let exit = runtime.execute_action(item_index, state.lang);
                let item = &MENU_ITEMS[item_index];
                state.last_status = Some(format!(
                    "{}: {}",
                    item.command_preview,
                    if exit == ExitCode::SUCCESS {
                        "ok"
                    } else {
                        "non-zero"
                    }
                ));
                if item.safety.needs_pause()
                    && runtime.wait_continue(state.lang, exit) == ContinueResult::Exit
                {
                    return Ok(ExitCode::SUCCESS);
                }
                header = runtime.load_header();
            }
        }
    }
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Self {
        let _ = execute!(io::stdout(), EnableMouseCapture);
        Self
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableMouseCapture);
        ratatui::restore();
    }
}

struct LiveMenuRuntime<'a> {
    stdout: &'a mut dyn Write,
    stderr: &'a mut dyn Write,
}

impl MenuRuntime for LiveMenuRuntime<'_> {
    fn next_event(&mut self, timeout: Duration) -> Option<Event> {
        if event::poll(timeout).unwrap_or(false) {
            event::read().ok()
        } else {
            None
        }
    }

    fn load_header(&mut self) -> MenuHeaderSummary {
        load_live_header_summary()
    }

    fn execute_action(&mut self, item_index: usize, lang: Language) -> ExitCode {
        let mut actions = SystemCliActions;
        run_menu_action(item_index, lang, &mut actions, self.stdout, self.stderr)
    }

    fn wait_continue(&mut self, lang: Language, exit: ExitCode) -> ContinueResult {
        let stdin = io::stdin();
        let mut reader = stdin.lock();
        wait_for_continue(&mut reader, self.stdout, lang, exit)
    }
}

pub(crate) fn run(
    lang: Option<Language>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    run_with_tty_check(
        io::stdin().is_terminal(),
        io::stdout().is_terminal(),
        lang.unwrap_or_default(),
        stdout,
        stderr,
    )
}

fn finish_session_result(result: io::Result<ExitCode>, stderr: &mut dyn Write) -> ExitCode {
    match result {
        Ok(code) => code,
        Err(error) => {
            let _ = writeln!(stderr, "ramshared menu terminal error: {error}");
            ExitCode::from(1)
        }
    }
}

fn run_with_tty_check(
    stdin_tty: bool,
    stdout_tty: bool,
    lang: Language,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if !stdin_tty || !stdout_tty {
        let _ = writeln!(
            stderr,
            "ramshared menu requires an interactive terminal (TTY on stdin and stdout); use `ramshared --help` for non-interactive commands"
        );
        return ExitCode::from(2);
    }

    let mut runtime = LiveMenuRuntime { stdout, stderr };
    let result = run_menu_session(lang, &mut runtime, |cycle| {
        let mut terminal = ratatui::init();
        let _guard = TerminalGuard::enter();
        cycle(&mut terminal)
    });
    finish_session_result(result, stderr)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::VecDeque;

    struct ScriptedRuntime {
        events: VecDeque<Event>,
        executed: Vec<(usize, Language)>,
        exit_codes: VecDeque<ExitCode>,
        pause_results: VecDeque<ContinueResult>,
        header_loads: usize,
    }

    impl MenuRuntime for ScriptedRuntime {
        fn next_event(&mut self, _timeout: Duration) -> Option<Event> {
            self.events.pop_front()
        }

        fn load_header(&mut self) -> MenuHeaderSummary {
            self.header_loads += 1;
            parse_header_summary(
                Some("MemTotal: 16777216 kB\nMemAvailable: 8388608 kB\n"),
                Some(
                    "Filename Type Size Used Priority\n/dev/zram7 partition 4194304 1048576 200\n",
                ),
                Some(
                    r#"{"cache_state":"ACTIVE","vram_cached_kib":426888,"gpu_headroom_kib":2786304}"#,
                ),
                true,
            )
        }

        fn execute_action(&mut self, item_index: usize, lang: Language) -> ExitCode {
            self.executed.push((item_index, lang));
            self.exit_codes.pop_front().unwrap_or(ExitCode::SUCCESS)
        }

        fn wait_continue(&mut self, _lang: Language, _exit: ExitCode) -> ContinueResult {
            self.pause_results
                .pop_front()
                .unwrap_or(ContinueResult::Exit)
        }
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn run_refuses_non_tty_without_touching_terminal() {
        for (stdin_tty, stdout_tty) in [(false, true), (true, false), (false, false)] {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let code = run_with_tty_check(
                stdin_tty,
                stdout_tty,
                Language::En,
                &mut stdout,
                &mut stderr,
            );
            assert_eq!(code, ExitCode::from(2));
            assert!(stdout.is_empty());
            assert!(String::from_utf8_lossy(&stderr).contains("ramshared --help"));
        }
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            assert_eq!(
                run(Some(Language::PtBr), &mut stdout, &mut stderr),
                ExitCode::from(2)
            );
        }
    }

    #[test]
    fn menu_loop_executes_action_pauses_and_handles_eof_cleanly() {
        let status_idx = crate::menu::catalog::find_by_hotkey('s').expect("status");
        let top_idx = crate::menu::catalog::find_by_hotkey('t').expect("top");

        let mut runtime = ScriptedRuntime {
            events: VecDeque::from([
                Event::FocusGained, // non-key event stays in loop
                key(KeyCode::Char('r')),
                key(KeyCode::Char('l')), // EN -> PT-BR
                key(KeyCode::Char('t')), // Interactive top (no pause)
                key(KeyCode::Char('s')), // ReadOnly status (pause -> ReturnToMenu)
                key(KeyCode::Char('s')), // ReadOnly status (pause -> Exit on EOF)
            ]),
            executed: Vec::new(),
            exit_codes: VecDeque::from([ExitCode::SUCCESS, ExitCode::SUCCESS, ExitCode::from(1)]),
            pause_results: VecDeque::from([ContinueResult::ReturnToMenu, ContinueResult::Exit]),
            header_loads: 0,
        };

        let exit = run_menu_session(Language::En, &mut runtime, |cycle| {
            let Ok(mut terminal) = Terminal::new(TestBackend::new(110, 30));
            cycle(&mut terminal)
        })
        .expect("session completes");

        assert_eq!(exit, ExitCode::SUCCESS);
        assert_eq!(
            runtime.executed,
            vec![
                (top_idx, Language::PtBr),
                (status_idx, Language::PtBr),
                (status_idx, Language::PtBr),
            ]
        );
        assert!(runtime.header_loads >= 4);

        // Quit cycle exits cleanly without executing any action.
        let mut quit_runtime = ScriptedRuntime {
            events: VecDeque::from([key(KeyCode::Char('q'))]),
            executed: Vec::new(),
            exit_codes: VecDeque::new(),
            pause_results: VecDeque::new(),
            header_loads: 0,
        };
        let quit_exit = run_menu_session(Language::En, &mut quit_runtime, |cycle| {
            let Ok(mut terminal) = Terminal::new(TestBackend::new(110, 30));
            cycle(&mut terminal)
        })
        .expect("quit session");
        assert_eq!(quit_exit, ExitCode::SUCCESS);
        assert!(quit_runtime.executed.is_empty());

        // Header parser branches + filesystem loader + terminal error formatter.
        let now_ms = 1_700_000_000_000u64;
        assert_eq!(
            parse_header_summary_at(
                None,
                None,
                Some(r#"{"cache_state":"OFF"}"#),
                false,
                Some(now_ms)
            )
            .vram_cache_summary
            .as_deref(),
            Some("OFF")
        );
        assert_eq!(
            parse_header_summary_at(
                None,
                None,
                Some(r#"{"cache_state":"ACTIVE","ok":true,"written_at_unix_ms":1700000000000,"vram_cached_kib":1024}"#),
                true,
                Some(now_ms)
            )
            .vram_cache_summary
            .as_deref(),
            Some("ACTIVE 1.0 MiB")
        );
        assert_eq!(
            parse_header_summary_at(
                None,
                None,
                Some(r#"{"cache_state":"ACTIVE","ok":true,"written_at_unix_ms":1700000000000}"#),
                true,
                Some(now_ms)
            )
            .vram_cache_summary
            .as_deref(),
            Some("ACTIVE")
        );
        // Contradictory state (ACTIVE while daemon is down) must fail closed.
        assert_eq!(
            parse_header_summary_at(
                None,
                None,
                Some(r#"{"cache_state":"ACTIVE","ok":true,"written_at_unix_ms":1700000000000,"vram_cached_kib":1024}"#),
                false,
                Some(now_ms)
            )
            .vram_cache_summary
            .as_deref(),
            Some("UNAVAILABLE")
        );
        let dir = std::env::temp_dir().join(format!("ramshared-menu-test-{}", std::process::id()));
        let _ = fs::create_dir_all(dir.join("4242"));
        let _ = fs::write(
            dir.join("meminfo"),
            "MemTotal: 1024 kB\nMemAvailable: 512 kB\n",
        );
        let _ = fs::write(
            dir.join("swaps"),
            "Filename Type Size Used Priority\n/dev/zram0 partition 2048 128 200\n",
        );
        let _ = fs::write(
            dir.join("cache.json"),
            r#"{"cache_state":"ACTIVE","vram_cached_kib":4096}"#,
        );
        let _ = fs::write(dir.join("pid"), "4242\n");
        let _ = fs::write(dir.join("4242/comm"), "ramsharedd\n");
        let loaded = load_live_header_summary_at(
            &dir.join("meminfo"),
            &dir.join("swaps"),
            &dir.join("cache.json"),
            &dir.join("pid"),
            &dir,
        );
        assert!(loaded.daemon_alive);
        assert_eq!(loaded.ram_used_kib, Some(512));
        assert_eq!(loaded.zram_used_kib, Some(128));
        let _ = fs::remove_dir_all(&dir);

        let _ = load_live_header_summary();
        let mut live_out = Vec::new();
        let mut live_err = Vec::new();
        let mut live = LiveMenuRuntime {
            stdout: &mut live_out,
            stderr: &mut live_err,
        };
        let _ = live.load_header();
        let build_info_idx = crate::menu::catalog::find_by_hotkey('i').expect("build info");
        assert_eq!(
            live.execute_action(build_info_idx, Language::En),
            ExitCode::SUCCESS
        );
        assert!(String::from_utf8_lossy(&live_out).contains("ramshared --build-info"));

        let mut err_buf = Vec::new();
        assert_eq!(
            finish_session_result(Ok(ExitCode::SUCCESS), &mut err_buf),
            ExitCode::SUCCESS
        );
        assert_eq!(
            finish_session_result(Err(io::Error::other("broken tty")), &mut err_buf),
            ExitCode::from(1)
        );
        assert!(String::from_utf8_lossy(&err_buf).contains("broken tty"));
    }

    #[test]
    fn stale_cache_never_implies_ready() {
        let now_ms = 1_700_000_010_000u64;
        // 1. Missing daemon with stale ACTIVE status file must never render ACTIVE.
        let dead_daemon = parse_header_summary_at(
            None,
            None,
            Some(
                r#"{"cache_state":"ACTIVE","ok":true,"written_at_unix_ms":1700000010000,"vram_cached_kib":4096}"#,
            ),
            false,
            Some(now_ms),
        );
        assert_eq!(
            dead_daemon.vram_cache_summary.as_deref(),
            Some("UNAVAILABLE")
        );

        // 2. Alive daemon with aged-out timestamp renders STALE, never ACTIVE.
        let stale_ts = parse_header_summary_at(
            None,
            None,
            Some(
                r#"{"cache_state":"ACTIVE","ok":true,"written_at_unix_ms":1700000000000,"vram_cached_kib":4096}"#,
            ),
            true,
            Some(now_ms),
        );
        assert_eq!(stale_ts.vram_cache_summary.as_deref(), Some("STALE"));

        // 3. ok=false refuses ACTIVE even with fresh timestamp and live daemon.
        let ok_false = parse_header_summary_at(
            None,
            None,
            Some(r#"{"cache_state":"ACTIVE","ok":false,"written_at_unix_ms":1700000010000}"#),
            true,
            Some(now_ms),
        );
        assert_eq!(ok_false.vram_cache_summary.as_deref(), Some("UNAVAILABLE"));

        // 4. Unreadable/malformed status with live daemon stays UNAVAILABLE (not OFF).
        let bad_json = parse_header_summary_at(None, None, Some("{broken"), true, Some(now_ms));
        assert_eq!(bad_json.vram_cache_summary.as_deref(), Some("UNAVAILABLE"));

        // 5. Missing status when daemon is off stays distinct from verified OFF.
        let absent = parse_header_summary_at(None, None, None, false, Some(now_ms));
        assert_eq!(absent.vram_cache_summary, None);

        // 6. Exercise all remaining cache state branches (ACTIVE free/bare, RESTRICTED, STUCK, live-none).
        let active_free = parse_header_summary_at(
            None,
            None,
            Some(
                r#"{"cache_state":"ACTIVE","ok":true,"written_at_unix_ms":1700000010000,"vram_cached_kib":0,"gpu_headroom_kib":2048}"#,
            ),
            true,
            Some(now_ms),
        );
        assert!(
            active_free
                .vram_cache_summary
                .as_deref()
                .unwrap()
                .contains("free")
        );
        let active_bare = parse_header_summary_at(
            None,
            None,
            Some(r#"{"cache_state":"ACTIVE","ok":true,"written_at_unix_ms":1700000010000}"#),
            true,
            Some(now_ms),
        );
        assert_eq!(active_bare.vram_cache_summary.as_deref(), Some("ACTIVE"));
        let restricted = parse_header_summary_at(
            None,
            None,
            Some(r#"{"cache_state":"RESTRICTED","ok":true,"written_at_unix_ms":1700000010000}"#),
            true,
            Some(now_ms),
        );
        assert_eq!(restricted.vram_cache_summary.as_deref(), Some("RESTRICTED"));
        let stuck = parse_header_summary_at(
            None,
            None,
            Some(r#"{"cache_state":"STUCK","ok":false,"written_at_unix_ms":1700000010000}"#),
            true,
            Some(now_ms),
        );
        assert_eq!(stuck.vram_cache_summary.as_deref(), Some("STUCK"));
        let off = parse_header_summary_at(
            None,
            None,
            Some(r#"{"cache_state":"OFF","ok":true,"written_at_unix_ms":1700000010000}"#),
            true,
            Some(now_ms),
        );
        assert_eq!(off.vram_cache_summary.as_deref(), Some("OFF"));
        let live_none = parse_header_summary_at(None, None, None, true, Some(now_ms));
        assert_eq!(live_none.vram_cache_summary.as_deref(), Some("UNAVAILABLE"));
    }

    #[test]
    fn fresh_status_matches_rendered_state() {
        let now_ms = 1_700_000_010_000u64;
        let fresh = parse_header_summary_at(
            Some("MemTotal: 8388608 kB\nMemAvailable: 4194304 kB\n"),
            Some("Filename Type Size Used Priority\n/dev/zram0 partition 2097152 131072 200\n"),
            Some(
                r#"{"cache_state":"ACTIVE","ok":true,"written_at_unix_ms":1700000009000,"vram_cached_kib":4096}"#,
            ),
            true,
            Some(now_ms),
        );
        assert_eq!(fresh.vram_cache_summary.as_deref(), Some("ACTIVE 4.0 MiB"));
        let state = MenuState::new(Language::En);
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal
            .draw(|frame| {
                let _ = render_menu(frame, &state, &fresh);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(rendered.contains("ACTIVE 4.0 MiB"));
        assert!(rendered.contains("ALIVE"));
    }
}
