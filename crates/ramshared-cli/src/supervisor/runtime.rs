// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/supervisor/runtime.rs
//! Pressure sampling loop, status publication, and decision application.

use super::*;

fn memory_bytes(text: &str, field: &str) -> Option<u64> {
    let mut rows = text.lines().filter_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key == field).then_some(value)
    });
    let mut parts = rows.next()?.split_ascii_whitespace();
    let bytes = parts.next()?.parse::<u64>().ok()?.checked_mul(1024)?;
    (parts.next() == Some("kB") && parts.next().is_none() && rows.next().is_none()).then_some(bytes)
}

pub(super) fn parse_meminfo(text: &str) -> Option<(u64, u64)> {
    let total = memory_bytes(text, "MemTotal")?;
    let available = memory_bytes(text, "MemAvailable")?;
    (total != 0 && available <= total).then_some((total, available))
}

pub(super) fn verify_launch_sample(mem: &str, psi: &str) -> Result<(), String> {
    let (total, available) = parse_meminfo(mem).ok_or("invalid guest memory sample")?;
    let swap = memory_bytes(mem, "SwapTotal").ok_or("missing swap capacity")?;
    let free = memory_bytes(mem, "SwapFree").ok_or("missing swap headroom")?;
    let full = parse_psi_full_avg10(psi).ok_or("missing guest pressure")?;
    if available < memory_policy::control_reserve_bytes(total)
        || full >= 10.0
        || free > swap
        || (swap > 0 && free == 0)
    {
        return Err("guest pressure changed during admission, retry after recovery".into());
    }
    Ok(())
}

/// Recheck local pressure at the process boundary. The authorized ledger
/// and boot lease can still be fresh while other workloads consume RAM.
pub(crate) fn verify_guest_launch() -> Result<(), String> {
    let start = Instant::now();
    let mem = fs::read_to_string("/proc/meminfo").map_err(|e| e.to_string())?;
    let psi = fs::read_to_string("/proc/pressure/memory").map_err(|e| e.to_string())?;
    verify_launch_sample(&mem, &psi)?;
    if start.elapsed() >= Duration::from_millis(SAMPLE_DELAY_GUARDED_MS) {
        return Err("guest pressure sample expired before launch".into());
    }
    Ok(())
}

pub(crate) fn parse_psi_full_avg10(text: &str) -> Option<f64> {
    let mut full_rows = 0;
    let mut result = None;
    for line in text.lines().filter(|line| line.starts_with("full ")) {
        full_rows += 1;
        let mut avg10_count = 0;
        for field in line.split_whitespace() {
            let Some(value) = field.strip_prefix("avg10=") else {
                continue;
            };
            avg10_count += 1;
            let value = value.parse::<f64>().ok()?;
            if !value.is_finite() || !(0.0..=100.0).contains(&value) {
                return None;
            }
            result = Some(value);
        }
        if avg10_count != 1 {
            return None;
        }
    }
    if full_rows == 1 { result } else { None }
}

pub(super) fn publish_at(
    path: &Path,
    decision: &SupervisorDecision,
    action_results: &[SupervisorActionResult],
    daemon_instance_id: Option<&str>,
    supervisor_identity: &OwnerIdentity,
    written_at_unix_ms: u64,
) -> Result<(), String> {
    let parent = path.parent().ok_or("supervisor state parent missing")?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let temporary = parent.join(format!(".supervisor-{}.tmp", std::process::id()));
    let value = serde_json::json!({
        "schema_version": 3,
        "control_state": decision.state,
        "healthy_samples": decision.healthy_samples,
        "cache_recovery_samples": decision.cache_recovery_samples,
        "action_results": action_results,
        "daemon_instance_id": daemon_instance_id,
        "supervisor_identity": supervisor_identity,
        "written_at_unix_ms": written_at_unix_ms,
    });
    fs::write(&temporary, format!("{value}\n")).map_err(|error| error.to_string())?;
    fs::rename(temporary, path).map_err(|error| error.to_string())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_decision_with(
    state_path: &Path,
    ledger_root: &Path,
    decision: &SupervisorDecision,
    action_paths: &ActionPaths<'_>,
    runner: &dyn UnitActionRunner,
    supervisor_identity: &OwnerIdentity,
    written_at_unix_ms: u64,
) -> Result<Vec<SupervisorActionResult>, String> {
    if decision.state == SupervisorState::Healthy {
        let action_results = execute_actions_with(decision, action_paths, runner, || {
            Err("CloseAdmission is invalid in a healthy decision".into())
        });
        publish_at(
            state_path,
            decision,
            &action_results,
            action_paths.daemon_instance_id,
            supervisor_identity,
            written_at_unix_ms,
        )?;
        match workload::publish_admission_state_at_with_transient_retry(
            ledger_root,
            supervisor_identity,
            decision.state.as_str(),
            written_at_unix_ms,
        ) {
            Ok(()) => {}
            Err(detail) if ledger_failure_ends_control_plane(&detail) => {
                return Err(detail);
            }
            // Transient busy while reopening. The published control state is
            // already `HEALTHY` (gate 1), the previous admission record stays
            // as it was — fail-closed when it said closed — and a stale open
            // record is refused by the 15 s evidence-age bound. The next
            // sample re-publishes; ending the process here would only
            // crash-loop systemd over a lock another actor is about to drop.
            Err(_) => {}
        }
        return Ok(action_results);
    }

    // Close admission exactly when its action is executed. A refusal remains
    // that action's definitive typed result; a legacy thaw can still run
    // and every outcome is published in execution order.
    //
    // A transient ledger lock contention is retried here rather than treated
    // as fatal: a supervisor that exits on `EWOULDBLOCK` crash-loops under
    // ordinary reservation churn. The retry is bounded and only matches the
    // busy signature, so a still-busy lock after the budget is recorded as
    // this action's definitive failure — never as a synthetic success. What
    // that recorded failure must not do is end the control plane: see
    // `ledger_failure_ends_control_plane`.
    let action_results = execute_actions_with(decision, action_paths, runner, || {
        workload::publish_admission_state_at_with_transient_retry(
            ledger_root,
            supervisor_identity,
            decision.state.as_str(),
            written_at_unix_ms,
        )
    });
    publish_at(
        state_path,
        decision,
        &action_results,
        action_paths.daemon_instance_id,
        supervisor_identity,
        written_at_unix_ms,
    )
    .map_err(|state| format!("definitive state publication failed after actions: {state}"))?;
    if let Some(close) = action_results.iter().find(|result| {
        result.action == SupervisorAction::CloseAdmission
            && result.status == SupervisorActionStatus::Failed
    }) {
        let detail = close
            .error
            .as_deref()
            .unwrap_or("canonical admission close failed without an error detail");
        if ledger_failure_ends_control_plane(detail) {
            return Err(format!(
                "admission close failed after pressure actions were recorded: {detail}"
            ));
        }
        // Transient busy past the intra-action budget. It is already
        // published above as this action's definitive `failed` result, so
        // nothing is concealed and nothing is reported as a synthetic
        // success. Admission is already closed by the published non-HEALTHY
        // control state — the first admission gate refuses on it — and the
        // next sample re-issues CloseAdmission while the state is still
        // Guarded, Critical or Emergency. Terminating here would only let
        // systemd restart the process into a fresh `Healthy` default and
        // undo the very close that just failed to persist.
    }
    Ok(action_results)
}

pub(super) fn collect_sample(previous: Instant) -> Result<PressureSample, String> {
    let meminfo = fs::read_to_string("/proc/meminfo").map_err(|error| error.to_string())?;
    let pressure =
        fs::read_to_string("/proc/pressure/memory").map_err(|error| error.to_string())?;
    let (total, available) = parse_meminfo(&meminfo).ok_or("invalid /proc/meminfo")?;
    Ok(PressureSample {
        memory_available_bytes: available,
        control_reserve_bytes: memory_policy::control_reserve_bytes(total),
        psi_full_avg10: parse_psi_full_avg10(&pressure).ok_or("invalid memory PSI")?,
        sample_delay_ms: previous.elapsed().as_millis().saturating_sub(1_000) as u64,
    })
}

pub(super) fn run_cycle_with<F>(
    runtime: &Path,
    ledger_root: &Path,
    state_path: &Path,
    supervisor: &mut Supervisor,
    supervisor_identity: &OwnerIdentity,
    runner: &dyn UnitActionRunner,
    sample: F,
) -> Result<(), String>
where
    F: FnOnce() -> Result<(PressureSample, u64), String>,
{
    let (sample, written_at_unix_ms) = sample()?;
    let mut decision = supervisor.observe(sample);
    let daemon_instance_id = current_daemon_instance_at(runtime, written_at_unix_ms).ok();
    let action_paths = ActionPaths::new(runtime, daemon_instance_id.as_deref());
    if action_paths.needs_thaw() {
        decision.actions.push(SupervisorAction::ThawDiscardable);
    }
    apply_decision_with(
        state_path,
        ledger_root,
        &decision,
        &action_paths,
        runner,
        supervisor_identity,
        written_at_unix_ms,
    )
    .map(|_| ())
}

pub fn run(args: &[String]) -> Result<(), String> {
    run_at(
        args,
        Path::new("/run/ramshared"),
        &SystemUnitActionRunner,
        collect_sample,
        crate::budget_observer::start,
    )
}

pub(super) fn run_at<T>(
    args: &[String],
    runtime: &Path,
    runner: &dyn UnitActionRunner,
    mut sample_at: impl FnMut(Instant) -> Result<PressureSample, String>,
    start_observer: impl FnOnce() -> Result<T, String>,
) -> Result<(), String> {
    let once = match args {
        [] => false,
        [option] if option == "--once" => true,
        _ => return Err("usage: ramshared supervise [--once]".into()),
    };
    let _budget_observer = if once {
        None
    } else {
        match start_observer() {
            Ok(observer) => Some(observer),
            Err(error) => {
                eprintln!("[ramshared] Off budget observer unavailable: {error}");
                None
            }
        }
    };
    let state_path = runtime.join("supervisor-state.json");
    let ledger_root = runtime.join("admission");
    let mut previous = Instant::now();
    let mut supervisor = Supervisor::resuming_from_prior_state(&state_path, unix_time_ms()?);
    let supervisor_identity = OwnerIdentity::current()?;
    loop {
        run_cycle_with(
            runtime,
            &ledger_root,
            &state_path,
            &mut supervisor,
            &supervisor_identity,
            runner,
            || {
                let sample = sample_at(previous)?;
                previous = Instant::now();
                let written_at_unix_ms = unix_time_ms()?;
                Ok((sample, written_at_unix_ms))
            },
        )?;
        if once {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}
