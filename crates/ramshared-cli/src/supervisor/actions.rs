// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/supervisor/actions.rs
//! Admission actions and identity-bound recovery of legacy frozen scopes.

use super::*;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FrozenPhase {
    Pending,
    Applied,
}

#[derive(Debug, Deserialize)]
struct FrozenScope {
    schema_version: u32,
    #[serde(rename = "phase")]
    _phase: FrozenPhase,
    unit: String,
    invocation_id: String,
    updated_at_unix_ms: u64,
}

pub(super) fn remove_runtime_record_at(parent: &Path, name: &str) -> Result<(), String> {
    fs::remove_file(parent.join(name)).map_err(|error| error.to_string())?;
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| error.to_string())
}

fn read_frozen_scope(parent: &Path) -> Result<Option<FrozenScope>, String> {
    let name = "frozen-scope.json";
    const MAX_RUNTIME_RECORD_BYTES: u64 = 16 * 1024;
    let path = parent.join(name);
    let opened = match rustix::fs::open(
        &path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC
            | rustix::fs::OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    ) {
        Ok(opened) => opened,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(format!("open {name} without following links: {error}")),
    };
    let mut file = File::from(opened);
    let before = file
        .metadata()
        .map_err(|error| format!("inspect {name}: {error}"))?;
    if !before.is_file()
        || before.nlink() != 1
        || before.uid() != rustix::process::geteuid().as_raw()
        || before.mode() & 0o022 != 0
        || before.len() > MAX_RUNTIME_RECORD_BYTES
    {
        return Err(format!("{name} has unsafe metadata"));
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_RUNTIME_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read {name}: {error}"))?;
    if bytes.len() as u64 > MAX_RUNTIME_RECORD_BYTES {
        return Err(format!("{name} exceeds its bounded size"));
    }
    let after = file
        .metadata()
        .map_err(|error| format!("reinspect {name}: {error}"))?;
    let named =
        fs::symlink_metadata(&path).map_err(|error| format!("reinspect named {name}: {error}"))?;
    if !named.is_file()
        || before.dev() != after.dev()
        || before.ino() != after.ino()
        || before.len() != after.len()
        || before.dev() != named.dev()
        || before.ino() != named.ino()
        || before.len() != named.len()
    {
        return Err(format!("{name} identity or size changed during read"));
    }
    let record: FrozenScope =
        serde_json::from_slice(&bytes).map_err(|_| format!("{name} is malformed"))?;
    if record.schema_version != 3
        || record.updated_at_unix_ms == 0
        || !valid_scope_unit(&record.unit)
        || !workload::valid_systemd_invocation_id(&record.invocation_id)
    {
        return Err("frozen scope evidence has invalid identity, schema, or timestamp".into());
    }
    Ok(Some(record))
}

pub(super) fn unix_time_ms() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .map_err(|error| format!("system clock is before the Unix epoch: {error}"))
}

pub(super) fn valid_daemon_instance_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn current_daemon_instance_at(runtime: &Path, now_ms: u64) -> Result<String, String> {
    let path = runtime.join("cache-status.json");
    // The one reader for a published status document: descriptor-bound,
    // `O_NOFOLLOW`, owner-matches-parent, neither side writable by a peer.
    // The supervisor snapshot only names a trusted and current daemon.
    let value = read_status_document(&path)
        .ok_or("cache status is missing, unreadable, or not a trusted publication")?;
    let schema_version = value
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .ok_or("cache status schema is missing")?;
    let daemon_instance_id = value
        .get("daemon_instance_id")
        .and_then(serde_json::Value::as_str)
        .filter(|value| valid_daemon_instance_id(value))
        .ok_or("cache status daemon instance is missing")?;
    let written_at_ms = value
        .get("written_at_unix_ms")
        .and_then(serde_json::Value::as_u64)
        .ok_or("cache status freshness is missing")?;
    if schema_version != 1
        || now_ms < written_at_ms
        || now_ms.saturating_sub(written_at_ms) > CACHE_STATUS_MAX_AGE_MS
    {
        return Err("cache status is stale or invalid".into());
    }
    Ok(daemon_instance_id.to_string())
}

pub(super) fn run_systemctl_bounded(args: &[&str]) -> Result<(), String> {
    run_systemctl_bounded_for(Path::new("systemctl"), args, Duration::from_secs(1))
}

pub(super) fn run_systemctl_bounded_for(
    command: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<(), String> {
    let mut command = Command::new(command);
    command.args(args);
    let output = bounded_process::run_capture_command(
        &mut command,
        "systemctl action",
        timeout,
        bounded_process::DEFAULT_OUTPUT_LIMIT,
        |_| {},
    )
    .map_err(|error| format!("bounded systemctl action failed: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.is_empty() {
            Err(format!("systemctl exited with {}", output.status))
        } else {
            Err(format!("systemctl exited with {}: {stderr}", output.status))
        }
    }
}

pub(super) trait UnitActionRunner {
    fn current_invocation_id(&self, unit: &str) -> Result<String, String>;
    fn thaw(&self, unit: &str) -> Result<(), String>;
}

pub(super) struct SystemUnitActionRunner;

impl UnitActionRunner for SystemUnitActionRunner {
    fn current_invocation_id(&self, unit: &str) -> Result<String, String> {
        query_unit_invocation_id(Path::new("systemctl"), unit)
    }

    fn thaw(&self, unit: &str) -> Result<(), String> {
        run_systemctl_bounded(&["thaw", unit])
    }
}

pub(super) fn parse_unit_invocation_id(unit: &str, output: &str) -> Result<String, String> {
    let mut id = None;
    let mut invocation_id = None;
    for line in output.lines() {
        let (name, value) = line
            .split_once('=')
            .ok_or("malformed systemd identity response")?;
        let target = match name {
            "Id" => &mut id,
            "InvocationID" => &mut invocation_id,
            _ => return Err("unexpected systemd identity field".into()),
        };
        if target.replace(value.to_string()).is_some() {
            return Err("duplicate systemd identity field".into());
        }
    }
    if id.as_deref() != Some(unit) {
        return Err("systemd unit identity changed".into());
    }
    invocation_id
        .filter(|value| workload::valid_systemd_invocation_id(value))
        .ok_or_else(|| "systemd InvocationID is missing or invalid".into())
}

pub(super) fn query_unit_invocation_id(program: &Path, unit: &str) -> Result<String, String> {
    if !valid_scope_unit(unit) {
        return Err("invalid managed scope unit".into());
    }
    let mut command = Command::new(program);
    command.args(["show", "--property=Id", "--property=InvocationID", unit]);
    let output = bounded_process::run_capture_command(
        &mut command,
        "systemd identity query",
        SYSTEMCTL_IDENTITY_TIMEOUT,
        bounded_process::DEFAULT_OUTPUT_LIMIT,
        |_| {},
    )
    .map_err(|error| format!("bounded systemd identity query failed: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "systemd identity query exited with {}",
            output.status
        ));
    }
    let output = String::from_utf8(output.stdout)
        .map_err(|error| format!("systemd identity query returned non-UTF-8 output: {error}"))?;
    parse_unit_invocation_id(unit, &output)
}

pub(super) struct ActionPaths<'a> {
    runtime: &'a Path,
    pub(super) daemon_instance_id: Option<&'a str>,
    legacy_freeze: Result<Option<FrozenScope>, String>,
}

impl<'a> ActionPaths<'a> {
    pub(super) fn new(runtime: &'a Path, daemon_instance_id: Option<&'a str>) -> Self {
        Self {
            runtime,
            daemon_instance_id,
            legacy_freeze: read_frozen_scope(runtime),
        }
    }

    pub(super) fn needs_thaw(&self) -> bool {
        !matches!(self.legacy_freeze, Ok(None))
    }

    fn thaw(&self, runner: &dyn UnitActionRunner) -> Result<(), String> {
        let scope = self
            .legacy_freeze
            .as_ref()
            .map_err(Clone::clone)?
            .as_ref()
            .ok_or("no_frozen_scope")?;
        if runner.current_invocation_id(&scope.unit)? != scope.invocation_id {
            return Err("managed scope InvocationID changed; thaw refused".into());
        }
        runner.thaw(&scope.unit)?;
        remove_runtime_record_at(self.runtime, "frozen-scope.json")
    }
}

pub(super) fn execute_actions_with<F>(
    decision: &SupervisorDecision,
    paths: &ActionPaths<'_>,
    runner: &dyn UnitActionRunner,
    mut close_admission: F,
) -> Vec<SupervisorActionResult>
where
    F: FnMut() -> Result<(), String>,
{
    decision
        .actions
        .iter()
        .map(|action| {
            let result = match action {
                SupervisorAction::CloseAdmission => close_admission(),
                SupervisorAction::ThawDiscardable => paths.thaw(runner),
            };
            SupervisorActionResult::from_result(*action, result)
        })
        .collect()
}
