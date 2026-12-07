// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/menu/exec.rs
//! Typed `MenuAction -> CLI argv` dispatch and post-command TTY pause handling.
//!
//! Zero shell strings are constructed or passed to `sh -c`: every menu entry
//! translates into a closed native argv vector validated by `parse_cli_command`.

use std::io::{BufRead, Write};
use std::process::ExitCode;

use crate::cli_dispatch::{CliActionRunner, run_from_args};
use crate::menu::catalog::{MENU_ITEMS, MenuAction};
use crate::monitor::Language;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ContinueResult {
    ReturnToMenu,
    Exit,
}

pub(crate) fn action_argv(action: MenuAction, lang: Language) -> Vec<String> {
    let raw: Vec<&str> = match action {
        MenuAction::Top => vec!["top", "--lang", lang.code()],
        MenuAction::Status => vec!["status"],
        MenuAction::MonitorCompact => vec!["monitor", "--compact", "--once"],
        MenuAction::Check => vec!["check"],
        MenuAction::Doctor => vec!["doctor"],
        MenuAction::ServiceStatus => vec!["service", "status"],
        MenuAction::RecoverStatus => vec!["recover", "--status"],
        MenuAction::ConfigShow => vec!["config", "show"],
        MenuAction::ConfigPlan => vec!["config", "plan"],
        MenuAction::DownPlan => vec!["down", "--plan"],
        MenuAction::AutoUpdateStatus => vec!["install", "--auto-update", "--status"],
        MenuAction::BuildInfo => vec!["--build-info"],
        MenuAction::Help => vec!["--help"],
        MenuAction::StressDemo => vec![
            "stress",
            "--start",
            "20",
            "--target",
            "35",
            "--step",
            "5",
            "--hold-sec",
            "5",
            "--drain-sec",
            "3",
            "--min-ram-mb",
            "512",
        ],
        MenuAction::Down => vec!["down"],
    };
    raw.into_iter().map(String::from).collect()
}

pub(crate) fn run_menu_action<R: CliActionRunner>(
    item_index: usize,
    lang: Language,
    actions: &mut R,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let item = &MENU_ITEMS[item_index];
    let argv = action_argv(item.action, lang);
    if item.safety.needs_pause() {
        let _ = writeln!(
            stdout,
            "\n\x1b[1;36m$ ramshared {}\x1b[0m\n",
            argv.join(" ")
        );
        let _ = stdout.flush();
    }
    let exit = run_from_args(&argv, actions, stdout, stderr);
    let _ = stdout.flush();
    let _ = stderr.flush();
    exit
}

pub(crate) fn wait_for_continue<R: BufRead, W: Write + ?Sized>(
    reader: &mut R,
    writer: &mut W,
    lang: Language,
    exit: ExitCode,
) -> ContinueResult {
    let ok = exit == ExitCode::SUCCESS;
    let status = match (ok, lang) {
        (true, Language::En) => "\x1b[32mCommand completed cleanly.\x1b[0m",
        (true, Language::PtBr) => "\x1b[32mComando concluido com sucesso.\x1b[0m",
        (false, Language::En) => {
            "\x1b[33mCommand returned a non-zero status (check output above; some actions require sudo).\x1b[0m"
        }
        (false, Language::PtBr) => {
            "\x1b[33mComando retornou erro (veja a saida acima; algumas acoes exigem sudo).\x1b[0m"
        }
    };
    let prompt = match lang {
        Language::En => {
            "Press [Enter] to return to RamShared Menu, or type 'q' + [Enter] to quit: "
        }
        Language::PtBr => {
            "Pressione [Enter] para voltar ao Menu RamShared, ou digite 'q' + [Enter] para sair: "
        }
    };
    let _ = writeln!(writer, "\n{status}");
    let _ = write!(writer, "{prompt}");
    let _ = writer.flush();

    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) | Err(_) => ContinueResult::Exit,
        Ok(_) => {
            if line.trim().eq_ignore_ascii_case("q") {
                ContinueResult::Exit
            } else {
                ContinueResult::ReturnToMenu
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]
    use super::*;
    use crate::command::parse_cli_command;
    use crate::tests::RecordingCliActions;
    use std::io::Cursor;

    #[test]
    fn every_menu_action_maps_to_explicit_cli_argv_without_shell() {
        for lang in [Language::En, Language::PtBr] {
            for item in MENU_ITEMS {
                let argv = action_argv(item.action, lang);
                assert!(!argv.is_empty(), "empty argv for {:?}", item.action);
                for arg in &argv {
                    assert!(
                        !arg.contains(';') && !arg.contains('|') && !arg.contains("$("),
                        "shell metacharacter in {arg:?}"
                    );
                }
                assert!(
                    parse_cli_command(&argv).is_ok(),
                    "menu action {:?} produced unparseable argv {argv:?}",
                    item.action
                );
            }
        }

        let status_idx = crate::menu::catalog::find_by_hotkey('s').expect("status hotkey");
        let mut actions = RecordingCliActions::default();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_menu_action(
            status_idx,
            Language::En,
            &mut actions,
            &mut stdout,
            &mut stderr,
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(actions.calls.len(), 1);
        assert!(String::from_utf8_lossy(&stdout).contains("ramshared status"));

        let mut out = Vec::new();
        let mut enter_in = Cursor::new(b"\n".as_slice());
        assert_eq!(
            wait_for_continue(&mut enter_in, &mut out, Language::En, ExitCode::SUCCESS),
            ContinueResult::ReturnToMenu
        );
        let mut quit_in = Cursor::new(b"q\n".as_slice());
        assert_eq!(
            wait_for_continue(&mut quit_in, &mut out, Language::PtBr, ExitCode::from(1)),
            ContinueResult::Exit
        );
        let mut eof_in = Cursor::new(b"".as_slice());
        assert_eq!(
            wait_for_continue(&mut eof_in, &mut out, Language::En, ExitCode::SUCCESS),
            ContinueResult::Exit
        );
    }
}
