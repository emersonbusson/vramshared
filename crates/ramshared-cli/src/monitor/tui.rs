// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/tui.rs
//! Interactive ratatui event loop and update re-exec handling.

mod benchmark;
mod handoff;
mod input;
mod update_wake;

use super::*;
use ratatui::buffer::CellDiffOption;

// A terminal can lose a write without sending a resize or a focus event.
// Bound the lifetime of stale cells independently of the sampling interval.
const REPAINT_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
struct FaultSample {
    faults: Option<(u64, u64)>,
    refaults: Option<u64>,
}

impl FaultSample {
    fn read(cp: &ControlPlaneObservation) -> Self {
        Self {
            faults: cp.pgfault_total.zip(cp.pgmajfault_total),
            refaults: cp.workingset_refault_anon,
        }
    }

    fn rates_since(self, previous: Self, seconds: f64, cp: &mut ControlPlaneObservation) {
        let rate = |delta: u64| (delta as f64 / seconds) as u64;
        let pair = self
            .faults
            .zip(previous.faults)
            .and_then(|((total, major), (t, m))| {
                let all = total.checked_sub(t)?;
                let hard = major.checked_sub(m)?;
                (hard <= all).then(|| (rate(all), rate(hard)))
            });
        (cp.pgfault_per_sec, cp.pgmajfault_per_sec) = pair.unzip();
        cp.workingset_refault_anon_per_sec = self
            .refaults
            .zip(previous.refaults)
            .and_then(|(current, before)| current.checked_sub(before))
            .map(rate);
    }
}

#[cfg(test)]
#[test]
fn fault_windows_distinguish_idle_missing_and_reset_counters() {
    let mut cp = ControlPlaneObservation {
        pgfault_total: Some(100),
        pgmajfault_total: Some(25),
        workingset_refault_anon: Some(15),
        ..Default::default()
    };
    let first = FaultSample::read(&cp);
    cp.pgfault_total = Some(130);
    cp.pgmajfault_total = Some(35);
    cp.workingset_refault_anon = Some(33);
    let next = FaultSample::read(&cp);
    next.rates_since(first, 2.0, &mut cp);
    assert_eq!(
        (cp.pgfault_per_sec, cp.pgmajfault_per_sec),
        (Some(15), Some(5))
    );
    assert_eq!(cp.workingset_refault_anon_per_sec, Some(9));
    first.rates_since(next, 2.0, &mut cp);
    assert_eq!((cp.pgfault_per_sec, cp.pgmajfault_per_sec), (None, None));
    assert_eq!(cp.workingset_refault_anon_per_sec, None);
    cp.workingset_refault_anon = None;
    let missing = FaultSample::read(&cp);
    next.rates_since(missing, 1.0, &mut cp);
    assert_eq!(cp.pgmajfault_per_sec, Some(0));
    assert_eq!(cp.workingset_refault_anon_per_sec, None);
    next.rates_since(next, 1.0, &mut cp);
    assert_eq!(cp.workingset_refault_anon_per_sec, Some(0));
}
#[cfg(all(unix, test))]
pub(super) use handoff::reexec_command;
pub(super) use handoff::{
    TuiHandoffState, exec_restarted_process, leave_raw_mode_for_handoff, read_handoff_env,
};

#[cfg(test)]
pub(super) fn should_exit_tui(event_opt: Option<Event>) -> bool {
    if let Some(Event::Key(key)) = event_opt {
        key.kind == KeyEventKind::Press
            && (matches!(key.code, KeyCode::Char('q'))
                || (key.code == KeyCode::Char('c')
                    && key.modifiers.contains(KeyModifiers::CONTROL)))
    } else {
        false
    }
}

pub(super) fn run_tui(options: &MonitorOptions) -> Result<(), MonitorError> {
    let process_origin = current_process_install_origin();
    let mut identity_cache = InstallationIdentityCache::default();
    let mut allow_reexec = true;
    let mut runtime_notice = None;
    let mut active_handoff = read_handoff_env();
    update_wake::notify(process_origin, active_handoff.is_some());

    let mut live_runtime = LiveTuiRuntime::new();
    loop {
        // Both sides of an in-place restart share the same alternate screen.
        // Reopen raw input and measure the viewport without entering it twice.
        let mut terminal = if active_handoff.is_some() || !allow_reexec {
            ratatui::init_with_options(ratatui::TerminalOptions {
                viewport: ratatui::Viewport::Fullscreen,
            })
        } else {
            ratatui::init()
        };
        let result = tui_loop_with_handoff(
            &mut terminal,
            options,
            process_origin,
            allow_reexec,
            runtime_notice.as_deref(),
            &mut identity_cache,
            IDENTITY_REFRESH_INTERVAL,
            &mut live_runtime,
            &mut active_handoff,
        );

        match result {
            Ok(TuiExit::UserRequested) => {
                drop(live_runtime);
                ratatui::restore();
                return Ok(());
            }
            Err(error) => {
                drop(live_runtime);
                ratatui::restore();
                return Err(error);
            }
            Ok(TuiExit::Restart(executable)) => {
                // Stop any in-flight host WDDM probe before replacing the process.
                live_runtime.stop_background_pollers();
                // Keep the alternate screen active across in-place `exec` so an
                // update never flashes the user's shell scrollback.
                leave_raw_mode_for_handoff();
                let previous_release = current_release_version();
                let carried = active_handoff.take();
                match exec_restarted_process(
                    &executable,
                    previous_release.as_deref(),
                    carried.as_ref(),
                ) {
                    Ok(()) => unreachable!("exec replaces the process on success"),
                    Err(error) => {
                        allow_reexec = false;
                        active_handoff = carried;
                        runtime_notice = Some(format!(
                            "Update restart failed; continuing this process: {error}"
                        ));
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum TuiExit {
    UserRequested,
    Restart(PathBuf),
}

/// The three OS-facing seams [`tui_loop`] refreshes through.
///
/// Production wires crossterm events, live host collection and the install
/// identity probe ([`LiveTuiRuntime`]). Tests script all three so the
/// display-honesty rules the loop holds are reachable without a terminal or a
/// live host — the same injection boundary `WorkerProcessControl` is in the
/// daemon supervisor. The loop's draw, publish and timing bounds do not move.
pub(super) trait TuiRuntime {
    /// The next input event, or `None` when `wait` elapses with none.
    fn next_event(&mut self, wait: Duration) -> Option<Event>;
    /// One host observation for this refresh.
    fn observe(&mut self, benchmark_evidence: &Path) -> Result<Observation, MonitorError>;
    fn prepare_status(&mut self, _tick: Instant) {}
    /// Scripted terminals must never overwrite a live session's flight file.
    fn publish_frame(&self, _observation: &mut Observation) {}
    /// Install identity and the restart target for this frame.
    fn metadata(
        &mut self,
        identity_cache: &mut InstallationIdentityCache,
        process_origin: ProcessInstallOrigin,
        allow_reexec: bool,
        runtime_notice: Option<&str>,
    ) -> DashboardMetadata;
    /// Instant non-blocking read of the latest fresh read-only Windows host WDDM sample.
    fn host_wddm_gpu(&self) -> Option<dashboard::host_wddm_gpu::HostWddmGpuSample> {
        None
    }
}

/// Production seams: crossterm, local observations, bounded status reads,
/// [`DashboardMetadata::current`], and an optional read-only background host
/// WDDM GPU poller for WSL2 hosts without a live VRAM worker.
pub(super) struct LiveTuiRuntime {
    status: continuity::FrameProbe<Result<ExternalStatus, MonitorError>>,
    identity: Option<continuity::Probe<DashboardMetadata>>,
    host_wddm: Option<dashboard::host_wddm_gpu::HostWddmGpuPoller>,
}

impl LiveTuiRuntime {
    fn new() -> Self {
        let detected = dashboard::gpu_status::observe_detected_gpu_once();
        Self {
            status: continuity::FrameProbe::new(read_external_status),
            identity: None,
            host_wddm: dashboard::host_wddm_gpu::HostWddmGpuPoller::start_if_applicable(
                detected.as_ref(),
            ),
        }
    }

    fn stop_background_pollers(&mut self) {
        // A failed handoff resumes with re-exec disabled and a new notice.
        self.identity = None;
        self.host_wddm = None;
    }
}

impl TuiRuntime for LiveTuiRuntime {
    fn next_event(&mut self, wait: Duration) -> Option<Event> {
        if event::poll(wait).unwrap_or(false) {
            event::read().ok()
        } else {
            None
        }
    }

    fn prepare_status(&mut self, tick: Instant) {
        self.status.prepare(tick);
    }

    fn observe(&mut self, benchmark_evidence: &Path) -> Result<Observation, MonitorError> {
        let status = self.status.take().and_then(Result::ok);
        Ok(collect_local(benchmark_evidence, status))
    }

    fn publish_frame(&self, observation: &mut Observation) {
        if let Ok(line) = serde_json::to_string(&*observation) {
            publish_flight_sample(observation, flight_sample_dir().as_deref(), &line);
        }
    }

    fn metadata(
        &mut self,
        identity_cache: &mut InstallationIdentityCache,
        process_origin: ProcessInstallOrigin,
        allow_reexec: bool,
        runtime_notice: Option<&str>,
    ) -> DashboardMetadata {
        // Reading and verifying executables can stall on a shared mount.
        // The worker keeps the cache across refreshes. Each response is
        // scoped to this request, including its permission to re-exec.
        let starting = self.identity.is_none();
        if self
            .identity
            .as_ref()
            .is_none_or(continuity::Probe::finished)
        {
            let mut cache = std::mem::take(identity_cache);
            let notice = runtime_notice.map(str::to_owned);
            self.identity = continuity::Probe::start(move || {
                DashboardMetadata::current(
                    &mut cache,
                    process_origin,
                    allow_reexec,
                    notice.as_deref(),
                )
            })
            .ok();
        }
        // The worker remains idle through first paint. Hashing an image on
        // another thread still competes with the terminal for a CPU quota.
        let mut metadata = if starting {
            pending_identity(runtime_notice)
        } else {
            identity_for_frame(self.identity.as_ref(), runtime_notice)
        };
        if metadata.release_installed.is_none() {
            metadata.detected_gpu = dashboard::gpu_status::observe_detected_gpu_once();
        }
        if self.host_wddm.is_none() {
            self.host_wddm = dashboard::host_wddm_gpu::HostWddmGpuPoller::start_if_applicable(
                metadata.detected_gpu.as_ref(),
            );
        }
        metadata
    }

    fn host_wddm_gpu(&self) -> Option<dashboard::host_wddm_gpu::HostWddmGpuSample> {
        self.host_wddm
            .as_ref()
            .and_then(dashboard::host_wddm_gpu::HostWddmGpuPoller::latest_fresh)
    }
}

fn pending_identity(runtime_notice: Option<&str>) -> DashboardMetadata {
    use crate::installed_image::{BUILD_GIT_SHA, BUILD_TREE_STATE, format_build_identity};
    DashboardMetadata {
        version_line: "RamShared CLI · checking installation".into(),
        running_line: format_build_identity(
            env!("CARGO_PKG_VERSION"),
            BUILD_GIT_SHA,
            BUILD_TREE_STATE,
        ),
        install_lines: Vec::new(),
        restart_executable: None,
        runtime_notice: runtime_notice.map(str::to_owned),
        update_notice: None,
        release_installed: None,
        detected_gpu: None,
        host_wddm_gpu: None,
    }
}

fn identity_for_frame(
    probe: Option<&continuity::Probe<DashboardMetadata>>,
    notice: Option<&str>,
) -> DashboardMetadata {
    probe
        .and_then(|reader| reader.sample(Duration::from_millis(16)))
        .unwrap_or_else(|| pending_identity(notice))
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)] // explicit seam boundary keeps the loop testable
pub(super) fn tui_loop<B: Backend>(
    terminal: &mut Terminal<B>,
    options: &MonitorOptions,
    process_origin: ProcessInstallOrigin,
    allow_reexec: bool,
    runtime_notice: Option<&str>,
    identity_cache: &mut InstallationIdentityCache,
    identity_refresh_interval: Duration,
    runtime: &mut dyn TuiRuntime,
) -> Result<TuiExit, MonitorError> {
    let mut handoff = None;
    tui_loop_with_handoff(
        terminal,
        options,
        process_origin,
        allow_reexec,
        runtime_notice,
        identity_cache,
        identity_refresh_interval,
        runtime,
        &mut handoff,
    )
}

#[allow(clippy::too_many_arguments)] // explicit seam boundary preserves seamless re-exec UI state
pub(super) fn tui_loop_with_handoff<B: Backend>(
    terminal: &mut Terminal<B>,
    options: &MonitorOptions,
    process_origin: ProcessInstallOrigin,
    allow_reexec: bool,
    runtime_notice: Option<&str>,
    identity_cache: &mut InstallationIdentityCache,
    identity_refresh_interval: Duration,
    runtime: &mut dyn TuiRuntime,
    handoff_state: &mut Option<TuiHandoffState>,
) -> Result<TuiExit, MonitorError> {
    let mut dashboard_metadata =
        runtime.metadata(identity_cache, process_origin, allow_reexec, runtime_notice);
    let mut next_identity_refresh = Instant::now();
    if dashboard_metadata.release_installed.is_some() {
        next_identity_refresh += identity_refresh_interval;
    }
    let history_limit = ((options.history_seconds * MILLIS_PER_SECOND) / options.interval_ms)
        .clamp(HISTORY_MIN_SAMPLES, HISTORY_MAX_SAMPLES) as usize;
    let mut ui = handoff_state
        .take()
        .unwrap_or_else(|| TuiHandoffState::with_language(options.language));
    ui.history.trim(history_limit);
    let interval = Duration::from_millis(options.interval_ms);
    let benchmark_evidence = options.benchmark_evidence_path();
    let started = Instant::now();
    let mut next_repaint = started;
    // Keep local counters visible during a transient cascade read failure.
    // Missing external fields stay unavailable until a complete refresh.
    let initial = runtime.observe(&benchmark_evidence);
    let measured = initial.is_ok();
    let mut observation = initial.unwrap_or_else(|_| collect_local(&benchmark_evidence, None));
    let mut benchmark = benchmark::Benchmark::default();
    let mut exit_after_benchmark = false;
    let mut last_successful_sample = Instant::now();
    let mut next_sample = started;
    let mut initial_age_ms = observation.sample_age_ms;
    let mut last_io_sample = None;
    let mut last_faults_sample = FaultSample::read(&observation.control_plane);
    let mut first_frame = true;

    loop {
        let tick = if first_frame { started } else { Instant::now() };
        if tick >= next_sample {
            // Fold the first measurement through the normal peak and history
            // path. It has no predecessor and cannot produce a rate.
            let refreshed = if first_frame {
                measured
            } else if let Ok(next) = runtime.observe(&benchmark_evidence) {
                observation = next;
                last_successful_sample = Instant::now();
                initial_age_ms = observation.sample_age_ms;
                true
            } else {
                false
            };
            if refreshed {
                let now = Instant::now();
                if let Some((
                    last_rb,
                    last_wb,
                    last_z_rb,
                    last_z_wb,
                    last_v_rb,
                    last_v_wb,
                    last_d_rb,
                    last_d_wb,
                    last_t,
                )) = last_io_sample
                {
                    let dt = now.duration_since(last_t).as_secs_f64();
                    let (min_dt, max_dt) = rate_window_secs(options.interval_ms);
                    if (min_dt..=max_dt).contains(&dt) {
                        ui.rate_windows += 1;
                        let divisor = dt * 1_048_576.0;
                        let swap_r = (observation
                            .control_plane
                            .swap_read_bytes
                            .saturating_sub(last_rb) as f64)
                            / divisor;
                        let swap_w = (observation
                            .control_plane
                            .swap_write_bytes
                            .saturating_sub(last_wb) as f64)
                            / divisor;
                        let z_r = (observation
                            .control_plane
                            .zram_io
                            .read_bytes
                            .saturating_sub(last_z_rb) as f64)
                            / divisor;
                        let z_w = (observation
                            .control_plane
                            .zram_io
                            .write_bytes
                            .saturating_sub(last_z_wb) as f64)
                            / divisor;
                        let v_r = (observation
                            .control_plane
                            .vram_io
                            .read_bytes
                            .saturating_sub(last_v_rb) as f64)
                            / divisor;
                        let v_w = (observation
                            .control_plane
                            .vram_io
                            .write_bytes
                            .saturating_sub(last_v_wb) as f64)
                            / divisor;
                        let d_r = (observation
                            .control_plane
                            .disk_io
                            .read_bytes
                            .saturating_sub(last_d_rb) as f64)
                            / divisor;
                        let d_w = (observation
                            .control_plane
                            .disk_io
                            .write_bytes
                            .saturating_sub(last_d_wb) as f64)
                            / divisor;

                        let cp = &mut observation.control_plane;
                        cp.swap_read_mbs = Some(swap_r);
                        cp.swap_write_mbs = Some(swap_w);
                        cp.zram_io.read_mbs = Some(z_r);
                        cp.zram_io.write_mbs = Some(z_w);
                        cp.vram_io.read_mbs = Some(v_r);
                        cp.vram_io.write_mbs = Some(v_w);
                        cp.disk_io.read_mbs = Some(d_r);
                        cp.disk_io.write_mbs = Some(d_w);

                        let total_swap_speed = swap_r + swap_w;
                        ui.swap_peak_mbs = ui.swap_peak_mbs.max(total_swap_speed);
                        ui.swap_read_peak_mbs = ui.swap_read_peak_mbs.max(swap_r);
                        ui.swap_write_peak_mbs = ui.swap_write_peak_mbs.max(swap_w);

                        ui.zram_acc.record(z_r, z_w);
                        ui.zram_acc.apply_to_plane_io(&mut cp.zram_io);

                        ui.vram_acc.record(v_r, v_w);
                        ui.vram_acc.apply_to_plane_io(&mut cp.vram_io);

                        ui.disk_acc.record(d_r, d_w);
                        ui.disk_acc.apply_to_plane_io(&mut cp.disk_io);

                        FaultSample::read(cp).rates_since(last_faults_sample, dt, cp);
                    }
                }

                if let Some(tiers) = observation.value("tiers").and_then(Value::as_object) {
                    // The peak is a maximum over exact KiB samples — the unit
                    // the wire carries. Converting each sample to whole MiB
                    // before the comparison would round them all first, and
                    // the maximum of rounded samples is not the rounded
                    // maximum. The MiB an operator reads is a publish
                    // conversion at the render boundary, never this fold.
                    //
                    // A tier that published no `used_kib` contributes no
                    // sample. Folding that hole into `0` would drag the peak
                    // down to a number nobody measured, which is the same
                    // defect the usage face refuses on the row itself.
                    for (name, peak) in [
                        ("zram", &mut ui.zram_peak_used_kib),
                        ("vram", &mut ui.vram_peak_used_kib),
                        ("disk", &mut ui.disk_peak_used_kib),
                    ] {
                        if let Some(used_kib) = tiers
                            .get(name)
                            .and_then(Value::as_object)
                            .and_then(|t| t.get("used_kib"))
                            .and_then(Value::as_u64)
                        {
                            *peak = Some(peak.map_or(used_kib, |p| p.max(used_kib)));
                        }
                    }
                }

                let cp = &mut observation.control_plane;
                cp.rate_windows = ui.rate_windows;
                // Swap-plane peaks are maxima over the accepted windows. With
                // no window they are an empty maximum and publish `null`, so
                // the first frame of a run never claims an idle nobody
                // observed. A later refused window keeps the peak a previous
                // one produced: the locals only grow inside an accepted window.
                if ui.rate_windows > 0 {
                    cp.swap_peak_mbs = Some(ui.swap_peak_mbs);
                    cp.swap_read_peak_mbs = Some(ui.swap_read_peak_mbs);
                    cp.swap_write_peak_mbs = Some(ui.swap_write_peak_mbs);
                } else {
                    cp.swap_peak_mbs = None;
                    cp.swap_read_peak_mbs = None;
                    cp.swap_write_peak_mbs = None;
                }
                cp.zram_peak_used_kib = ui.zram_peak_used_kib;
                cp.vram_peak_used_kib = ui.vram_peak_used_kib;
                cp.disk_peak_used_kib = ui.disk_peak_used_kib;
                ui.zram_acc.apply_to_plane_io(&mut cp.zram_io);
                ui.vram_acc.apply_to_plane_io(&mut cp.vram_io);
                ui.disk_acc.apply_to_plane_io(&mut cp.disk_io);

                update_tier_latencies(cp, ui.zram_acc.count, ui.vram_acc.count, ui.disk_acc.count);

                last_io_sample = Some((
                    cp.swap_read_bytes,
                    cp.swap_write_bytes,
                    cp.zram_io.read_bytes,
                    cp.zram_io.write_bytes,
                    cp.vram_io.read_bytes,
                    cp.vram_io.write_bytes,
                    cp.disk_io.read_bytes,
                    cp.disk_io.write_bytes,
                    now,
                ));
                // An absent pair is not a sample, so it clears rather than
                // keeps the previous one. Keeping it would let the next real
                // frame difference across a gap its `dt` does not span: the
                // delta would cover two windows while the divisor named one.
                last_faults_sample = FaultSample::read(cp);
                runtime.publish_frame(&mut observation);
                // Every series holds measured fills only. A frame that
                // carried no reading for a series takes no sample in it:
                // pushing a `0` there would claim a measurement of emptiness
                // nobody made. See [`DashHistory`].
                ui.history.push_observation(&observation);
                ui.history.trim(history_limit);
            } else {
                mark_observation_refresh_failed(&mut observation, last_successful_sample.elapsed());
            }
            next_sample = sample_deadline(tick, Instant::now(), interval);
        }
        runtime.prepare_status(next_sample);
        observation.sample_age_ms = frame_age_ms(initial_age_ms, last_successful_sample.elapsed());
        // Draw a pending transition before refreshing it. A failed draw
        // cannot authorize a restart and the next attempt must revalidate.
        let defer_identity = first_frame
            && (dashboard_metadata.release_installed.is_none()
                || dashboard_metadata.restart_executable.is_some());
        if !defer_identity && Instant::now() >= next_identity_refresh {
            let pending = dashboard_metadata.release_installed.is_none();
            dashboard_metadata =
                runtime.metadata(identity_cache, process_origin, allow_reexec, runtime_notice);
            if pending && dashboard_metadata.release_installed.is_some() {
                next_repaint = Instant::now();
            }
            next_identity_refresh = Instant::now() + identity_refresh_interval;
        }
        // The same `history` this loop fills above: a fresh
        // `DashHistory::default()` here kept every chart at `not measured`
        // forever, with the series filled and never read.
        benchmark.poll();
        if exit_after_benchmark && !benchmark.owns_work() {
            return Ok(TuiExit::UserRequested);
        }
        dashboard_metadata.host_wddm_gpu = runtime.host_wddm_gpu();
        let draw = draw_frame(terminal, Instant::now(), &mut next_repaint, |frame| {
            if benchmark.visible {
                benchmark.draw(frame, ui.language);
            } else {
                let benchmark_status = benchmark.background_status(ui.language);
                dashboard::draw(
                    frame,
                    &observation,
                    &ui.history,
                    &dashboard_metadata,
                    ui.language,
                    ui.screen,
                );
                if let Some(status) = benchmark_status.as_deref() {
                    benchmark::draw_background_status(frame, status);
                }
            }
        });
        // Only the latest successfully drawn frame can authorize a handoff.
        // An intervening timeout also discards a previously deferred target.
        first_frame = false;
        if draw.is_err() {
            dashboard_metadata.restart_executable = None;
            next_identity_refresh = Instant::now();
            next_repaint = next_identity_refresh;
        } else if benchmark.allows_restart()
            && let Some(executable) = dashboard_metadata.restart_executable.take()
        {
            *handoff_state = Some(ui);
            return Ok(TuiExit::Restart(executable));
        }

        let wait = next_sample
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(100));
        let event = runtime.next_event(wait);
        if matches!(event, Some(Event::Resize(..) | Event::FocusGained))
            || matches!(event, Some(Event::Key(key)) if key.kind == KeyEventKind::Press
                && key.code == KeyCode::Char('r') && key.modifiers.is_empty() && !benchmark.visible)
        {
            next_repaint = Instant::now();
        }
        if let Some(Event::Key(key)) = event
            && key.kind == KeyEventKind::Press
            && !exit_after_benchmark
            && input::requests_exit(key, &mut ui, &mut benchmark, &observation, options)
        {
            if !benchmark.owns_work() {
                return Ok(TuiExit::UserRequested);
            }
            benchmark.cancel();
            benchmark.visible = true;
            exit_after_benchmark = true;
        }
    }
}

fn draw_frame<B: Backend>(
    terminal: &mut Terminal<B>,
    now: Instant,
    next_repaint: &mut Instant,
    render: impl FnOnce(&mut ratatui::Frame<'_>),
) -> Result<(), B::Error> {
    let repaint = now >= *next_repaint;
    terminal.draw(|frame| {
        // A failed flush can leave a partially rendered buffer behind.
        if repaint {
            frame.buffer_mut().reset();
        }
        render(frame);
        if repaint {
            // Overwrite even unchanged spaces in place. Clearing the visible
            // screen first would flash a blank frame on every recovery.
            for cell in &mut frame.buffer_mut().content {
                if cell.diff_option == CellDiffOption::None {
                    cell.set_diff_option(CellDiffOption::AlwaysUpdate);
                }
            }
        }
    })?;
    if repaint {
        *next_repaint = now + REPAINT_INTERVAL;
    }
    Ok(())
}

fn sample_deadline(tick: Instant, finished: Instant, interval: Duration) -> Instant {
    // Count collection against the interval. Leave time for input after
    // an overrun instead of replaying missed ticks in a tight loop.
    let deadline = tick + interval;
    if deadline > finished {
        deadline
    } else {
        finished + interval.min(Duration::from_millis(100))
    }
}

fn frame_age_ms(initial_age_ms: u64, elapsed: Duration) -> u64 {
    initial_age_ms.saturating_add(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod timing_tests {
    use super::*;

    #[test]
    fn idle_repaint_repairs_labels_and_spaces() -> Result<(), std::convert::Infallible> {
        use ratatui::backend::TestBackend;
        use ratatui::buffer::Cell;

        let mut terminal = Terminal::new(TestBackend::new(125, 44))?;
        let start = Instant::now();
        let mut deadline = start;
        let render = |frame: &mut ratatui::Frame<'_>| {
            frame.render_widget("RamShared CLI", frame.area());
        };
        draw_frame(&mut terminal, start, &mut deadline, render)?;
        let expected = terminal.backend().buffer().clone();
        draw_frame(&mut terminal, start, &mut deadline, render)?;

        // Corrupt both a stable label and a space outside it, behind the
        // renderer's back. Ordinary incremental updates cannot see this.
        let ghost = Cell::new("X");
        terminal
            .backend_mut()
            .draw([(0, 0, &ghost), (124, 43, &ghost)].into_iter())?;
        let due = start + Duration::from_secs(5);
        draw_frame(
            &mut terminal,
            due - Duration::from_millis(1),
            &mut deadline,
            render,
        )?;
        assert_eq!(terminal.backend().buffer()[(0, 0)], ghost);
        assert_eq!(deadline, due);

        draw_frame(&mut terminal, due, &mut deadline, render)?;
        assert_eq!(terminal.backend().buffer(), &expected);
        assert_eq!(deadline, due + REPAINT_INTERVAL);
        Ok(())
    }

    #[test]
    fn late_identity_cannot_restart_or_block_input() -> std::io::Result<()> {
        use std::sync::mpsc;
        let (release, resume) = mpsc::channel();
        let (started, wait) = mpsc::channel();
        let mut first = true;
        let probe = continuity::Probe::start(move || {
            let mut metadata = pending_identity(None);
            if std::mem::take(&mut first) {
                let _ = started.send(());
                let _ = resume.recv_timeout(Duration::from_secs(3));
                metadata.restart_executable = Some("expired".into());
            } else {
                metadata.release_installed = Some(true);
            }
            metadata
        })?;
        let before = Instant::now();
        let pending = identity_for_frame(Some(&probe), Some("retry"));
        assert!(before.elapsed() < Duration::from_secs(1));
        assert!(wait.recv_timeout(Duration::from_secs(1)).is_ok());
        assert!(pending.restart_executable.is_none() && pending.release_installed.is_none());
        assert_eq!(pending.runtime_notice.as_deref(), Some("retry"));
        assert!(release.send(()).is_ok());
        let fresh = probe.sample(Duration::from_secs(2));
        assert!(
            fresh.is_some_and(
                |m| m.release_installed == Some(true) && m.restart_executable.is_none()
            )
        );
        assert!(identity_for_frame(None, None).release_installed.is_none());
        Ok(())
    }

    #[test]
    fn refresh_budget_includes_collection_and_never_spins_after_a_stall() {
        let start = Instant::now();
        let interval = Duration::from_secs(1);
        let end = start + Duration::from_millis(476);
        assert_eq!(sample_deadline(start, end, interval), start + interval);
        let late = start + 4 * interval;
        assert_eq!(
            sample_deadline(start, late, interval),
            late + Duration::from_millis(100)
        );
    }

    #[test]
    fn sample_age_retains_collection_time_across_redraws() {
        assert_eq!(frame_age_ms(98, Duration::ZERO), 98);
        assert_eq!(frame_age_ms(98, Duration::from_millis(75)), 173);
        assert_eq!(frame_age_ms(98, Duration::MAX), u64::MAX);
    }

    #[test]
    fn live_tui_runtime_starts_identity_pending_and_stops_pollers_cleanly()
    -> Result<(), MonitorError> {
        let mut runtime = LiveTuiRuntime::new();
        runtime.prepare_status(Instant::now());
        let evidence = std::env::temp_dir().join("ramshared-live-tui-missing-evidence.json");
        let obs = runtime.observe(&evidence)?;
        assert!(obs.epoch_ms > 0);
        let mut cache = InstallationIdentityCache::default();
        let first = runtime.metadata(
            &mut cache,
            ProcessInstallOrigin::Direct,
            false,
            Some("init-notice"),
        );
        assert!(first.release_installed.is_none());
        assert_eq!(first.runtime_notice.as_deref(), Some("init-notice"));
        let _second = runtime.metadata(&mut cache, ProcessInstallOrigin::Direct, false, None);
        let _ = runtime.host_wddm_gpu();
        runtime.stop_background_pollers();
        assert!(runtime.host_wddm_gpu().is_none());
        Ok(())
    }
}
