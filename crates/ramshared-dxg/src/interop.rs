// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/interop.rs
//! Session-scoped WSL observations. Never fall back to distribution init.
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;
use std::process::Command;

fn relay_pid(path: &str) -> Option<u32> {
    let pid = path.strip_prefix("/run/WSL/")?.strip_suffix("_interop")?;
    let id = pid.parse::<u32>().ok()?;
    (id > 2 && id.to_string() == pid).then_some(id)
}

fn ancestor(mut pid: u32, relay: u32, mut inspect: impl FnMut(u32) -> Option<String>) -> bool {
    // A stopped or reparented session has no usable observer. Bound the walk
    // even on a cycle caused by PID reuse between procfs reads.
    for _ in 0..64 {
        if pid <= 2 {
            break;
        }
        let Some(stat) = inspect(pid) else { break };
        let Some((name, fields)) = stat.rsplit_once(") ") else {
            break;
        };
        let mut fields = fields.split_ascii_whitespace();
        let state = fields.next();
        if pid == relay {
            return matches!(state, Some("R" | "S")) && name.starts_with(&format!("{pid} (Relay("));
        }
        // An intermediate parent waiting for I/O still owns its children.
        // It does not service the socket. Only the endpoint must be runnable
        // or sleeping interruptibly.
        if !matches!(state, Some("R" | "S" | "D" | "I" | "T" | "t")) {
            break;
        }
        let Some(parent) = fields.next().and_then(|v| v.parse::<u32>().ok()) else {
            break;
        };
        pid = parent;
    }
    false
}

fn owned_socket(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.uid() == 0 && m.file_type().is_socket())
}

/// Bind the child to its caller's live relay. A failure must abort the spawn.
/// This is a liveness check, not authority to request elevated operations.
pub fn bind_session_relay(cmd: &mut Command) -> bool {
    bind_inherited(cmd, std::env::var("WSL_INTEROP").ok())
}

fn bind_inherited(cmd: &mut Command, inherited: Option<String>) -> bool {
    let Some(path) = inherited else {
        return false;
    };
    let Some(relay) = relay_pid(&path) else {
        return false;
    };
    if !owned_socket(Path::new(&path))
        || !ancestor(std::process::id(), relay, |pid| {
            fs::read_to_string(format!("/proc/{pid}/stat")).ok()
        })
    {
        return false;
    }
    cmd.env("WSL_INTEROP", path);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_init_and_stale_paths_cannot_select_an_observer() {
        for path in [
            None,
            Some("/run/WSL/2_interop"),
            Some("/run/WSL/4294967295_interop"),
        ] {
            let mut observer = Command::new("/bin/false");
            assert!(!bind_inherited(&mut observer, path.map(String::from)));
            assert_eq!(observer.get_envs().count(), 0);
        }
    }

    #[test]
    fn canonical_session_only() {
        assert_eq!(relay_pid("/run/WSL/901_interop"), Some(901));
        for path in [
            "",
            "/run/WSL/1_interop",
            "/run/WSL/2_interop",
            "/run/WSL/09_interop",
            "/run/WSL/+9_interop",
            "/run/WSL/../9_interop",
            "/tmp/9_interop",
            "/run/WSL/9_interop/",
        ] {
            assert_eq!(relay_pid(path), None);
        }
        assert!(!owned_socket(Path::new("/proc/self/stat")));
    }

    #[test]
    fn a_relay_must_be_a_live_ancestor() {
        let tree = |id| match id {
            17 => Some("17 (child ) with spaces) R 12".to_string()),
            12 => Some("12 (Relay(17)) S 8".to_string()),
            8 => Some("8 (SessionLeader) S 2".to_string()),
            _ => None,
        };
        assert!(ancestor(17, 12, tree));
        assert!(ancestor(17, 12, |id| tree(id).map(|s| s.replace(" R ", " D "))));
        assert!(!ancestor(17, 12, |id| tree(id).map(|s| s.replace(" S ", " D "))));
        assert!(!ancestor(17, 8, tree));
        assert!(!ancestor(17, 11, tree));
        assert!(!ancestor(23, 12, tree));
        for bad in [
            "",
            "12 (Relay(17)) Z 8",
            "12 (Relay(17)) S -1",
            "12 (child) S 12",
        ] {
            assert!(!ancestor(12, 19, |_| Some(bad.to_string())));
        }
        assert!(!ancestor(12, 12, |_| Some(
            "12 (Relay(17)) Z 8".to_string()
        )));
    }

    #[test]
    #[ignore = "requires a live interactive WSL relay, never spawns a Windows program"]
    fn inherited_socket_only() {
        let mut observer = Command::new("/bin/false");
        assert!(bind_session_relay(&mut observer));
        assert!(observer.get_envs().any(|(key, value)| key == "WSL_INTEROP"
            && value == std::env::var_os("WSL_INTEROP").as_deref()));
    }
}
