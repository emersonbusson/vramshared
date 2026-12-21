// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/stress/campaign.rs
//! Bounded multi-round stress campaign and ownership for the Top benchmark.

mod evidence;
mod linux;

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub(super) use evidence::Reading;
pub(crate) use evidence::{Comparison, Context, HostMemoryContext, Receipt, Sample};

pub(crate) const MIB: u64 = 1024 * 1024;
const CHUNK: u64 = 16 * MIB;
const MAX_CHUNKS: usize = 8;
const PASSES: u8 = 8;
const ROUND_SECONDS: u64 = 50;
const MEASURE_SECONDS: u64 = 4;
const MAX_BATCH_TIME: Duration = Duration::from_secs(2);
pub(crate) const DEFAULT_ROUNDS: u8 = 3;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mode {
    #[default]
    Tiers,
    Resident,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Preflight,
    Ramp,
    Measure,
    Release,
    Recover,
}

impl Phase {
    pub(crate) fn marker(self) -> char {
        match self {
            Self::Preflight => 'B',
            Self::Ramp => 'R',
            Self::Measure => 'M',
            Self::Release => 'L',
            Self::Recover => 'C',
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Complete,
    Cancelled,
    Refused,
    Halted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Profile {
    rounds: u8,
    pub(crate) mode: Mode,
}

impl Profile {
    pub(crate) fn new(rounds: u8, mode: Mode) -> Self {
        Self {
            rounds: rounds.clamp(1, 5),
            mode,
        }
    }

    pub(crate) fn seconds(self) -> u64 {
        u64::from(self.rounds) * ROUND_SECONDS
    }

    pub(crate) fn rounds(self) -> u8 {
        self.rounds
    }
}

#[derive(Default)]
pub(crate) struct Progress {
    pub(crate) round: u8,
    pub(crate) phase: Option<Phase>,
    pub(crate) offered_bytes: u64,
    pub(crate) samples: Vec<Sample>,
}

#[derive(Default)]
struct Control {
    cancelled: Mutex<bool>,
    wake: Condvar,
    progress: Mutex<Progress>,
}

impl Control {
    fn cancel(&self) {
        let mut cancelled = self
            .cancelled
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !*cancelled {
            *cancelled = true;
            self.wake.notify_all();
        }
    }

    fn cancelled(&self) -> bool {
        *self
            .cancelled
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn wait(&self, deadline: Instant) {
        let state = self
            .cancelled
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _result = self.wake.wait_timeout_while(
            state,
            deadline.saturating_duration_since(Instant::now()),
            |cancelled| !*cancelled,
        );
    }
}

pub(crate) struct Finished {
    pub(crate) receipt: Receipt,
    pub(crate) archive: Result<PathBuf, String>,
    pub(crate) comparison: Option<Result<Comparison, &'static str>>,
}

pub(crate) struct Session {
    started: Instant,
    control: Arc<Control>,
    worker: Option<JoinHandle<Finished>>,
}

impl Session {
    pub(crate) fn start(
        profile: Profile,
        context: Context,
        baseline: Option<PathBuf>,
    ) -> Result<Self, String> {
        Self::spawn(move |control, started| {
            linux::run(control, started, profile, context, baseline)
        })
    }

    fn spawn(
        run: impl FnOnce(&Control, Instant) -> Finished + Send + 'static,
    ) -> Result<Self, String> {
        let started = Instant::now();
        let control = Arc::new(Control::default());
        let thread_control = Arc::clone(&control);
        let worker = thread::Builder::new()
            .name("ramshared-benchmark".into())
            .spawn(move || run(&thread_control, started))
            .map_err(|error| error.to_string())?;
        Ok(Self {
            started,
            control,
            worker: Some(worker),
        })
    }

    pub(crate) fn cancel(&self) {
        self.control.cancel();
    }

    pub(crate) fn cancelling(&self) -> bool {
        self.control.cancelled()
    }

    pub(crate) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub(crate) fn progress(&self, read: impl FnOnce(&Progress)) {
        if let Ok(progress) = self.control.progress.try_lock() {
            read(&progress);
        }
    }

    pub(crate) fn poll(&mut self) -> Option<Result<Finished, String>> {
        if !self.worker.as_ref()?.is_finished() {
            return None;
        }
        self.worker.take().map(|worker| {
            worker
                .join()
                .map_err(|_| "benchmark worker panicked".into())
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.control.cancel();
            let _ = worker.join();
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
struct Work {
    verified_bytes: u64,
    nonresident_bytes: Option<u64>,
    latency_ms: f64,
}

trait Environment {
    type Chunk;

    fn available(&mut self, admission: bool) -> Result<u64, String>;
    fn reading(&mut self) -> Reading;
    fn allocate(&mut self, index: usize) -> Result<Self::Chunk, String>;
    fn advise(&mut self, chunk: &mut Self::Chunk) -> Result<u64, String>;
    fn verify(&mut self, chunk: &Self::Chunk, index: usize) -> Result<(), String>;
    fn wait(&mut self, control: &Control, deadline: Instant) {
        control.wait(deadline);
    }
}

struct Run<'a, E> {
    control: &'a Control,
    started: Instant,
    env: E,
    receipt: Receipt,
    round: u8,
}

impl<E: Environment> Run<'_, E> {
    fn check(&mut self, required_bytes: u64, admission: bool) -> Result<u64, String> {
        if self.control.cancelled() {
            return Err("cancelled by operator".into());
        }
        let ceiling = self.env.available(admission)?;
        if self.control.cancelled() {
            return Err("cancelled by operator".into());
        }
        if ceiling < required_bytes {
            return Err("memory reserve would be crossed".into());
        }
        Ok(ceiling)
    }

    fn sample(&mut self, phase: Phase, work: Option<Work>) {
        let sample = Sample::new(
            self.started.elapsed(),
            self.round,
            phase,
            self.env.reading(),
            work,
        );
        self.receipt.samples.push(sample);
        let mut progress = self
            .control
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        progress.round = self.round;
        progress.phase = Some(phase);
        progress.offered_bytes = self.receipt.offered_bytes;
        progress.samples.push(sample);
    }

    fn wait(&mut self, deadline: Instant) {
        self.env.wait(self.control, deadline);
    }

    fn pass(&mut self, chunks: &mut [E::Chunk], round_deadline: Instant) -> Result<(), String> {
        let mut work = Work::default();
        let result = (|| {
            if self.receipt.profile.mode == Mode::Tiers {
                // Stage eviction before refaulting to observe the high point
                // of the owned footprint and let normal swap policy route it.
                for chunk in chunks.iter_mut() {
                    let started = self.check_batch(round_deadline)?;
                    let bytes = self.env.advise(chunk)?;
                    work.nonresident_bytes = Some(work.nonresident_bytes.unwrap_or(0) + bytes);
                    check_batch_duration(started)?;
                }
                self.sample(Phase::Measure, None);
            }
            for (index, chunk) in chunks.iter().enumerate() {
                let started = self.check_batch(round_deadline)?;
                self.env.verify(chunk, index)?;
                work.verified_bytes += CHUNK;
                work.latency_ms += started.elapsed().as_secs_f64() * 1_000.0;
                check_batch_duration(started)?;
            }
            Ok(())
        })();
        if work.verified_bytes > 0 || work.nonresident_bytes.is_some() {
            self.sample(Phase::Measure, Some(work));
        }
        result
    }

    fn check_batch(&mut self, deadline: Instant) -> Result<Instant, String> {
        self.check(CHUNK, false)?;
        let now = Instant::now();
        if now >= deadline {
            return Err("measurement window exhausted".into());
        }
        Ok(now)
    }

    fn round(&mut self, chunk_count: usize) -> Result<(), String> {
        let start = Instant::now();
        self.check(self.receipt.offered_bytes, true)?;
        self.sample(Phase::Preflight, None);
        let mut chunks = Vec::with_capacity(chunk_count);
        let measured = (|| {
            for index in 0..chunk_count {
                self.wait(start + Duration::from_secs(index as u64));
                self.check(CHUNK, false)?;
                chunks.push(self.env.allocate(index)?);
                self.sample(Phase::Ramp, None);
            }
            for pass in 0..PASSES {
                let at = start
                    + Duration::from_secs(MAX_CHUNKS as u64 + u64::from(pass) * MEASURE_SECONDS);
                self.wait(at);
                self.pass(&mut chunks, at + Duration::from_secs(MEASURE_SECONDS))?;
            }
            Ok::<(), String>(())
        })();
        drop(chunks);
        self.sample(Phase::Release, None);
        measured?;
        for tick in [42, 44, 46, 48, ROUND_SECONDS] {
            self.wait(start + Duration::from_secs(tick));
            self.check(1, false)?;
            self.sample(Phase::Recover, None);
        }
        Ok(())
    }

    fn execute(&mut self) -> Result<(), String> {
        let ceiling = self.check(CHUNK * 4, true)?;
        // Spend at most one quarter of the observed reserve surplus. The
        // selected envelope is held fixed for later rounds and comparisons.
        let count = ((ceiling / 4 / CHUNK) as usize).min(MAX_CHUNKS);
        self.receipt.offered_bytes = count as u64 * CHUNK;
        for round in 1..=self.receipt.profile.rounds {
            self.round = round;
            self.round(count)?;
            self.receipt.completed_rounds += 1;
        }
        Ok(())
    }
}

fn check_batch_duration(started: Instant) -> Result<(), String> {
    if started.elapsed() > MAX_BATCH_TIME {
        return Err("test-page batch exceeded the latency limit".into());
    }
    Ok(())
}

fn execute<E: Environment>(
    control: &Control,
    started: Instant,
    profile: Profile,
    context: Context,
    env: E,
) -> Receipt {
    let mut run = Run {
        control,
        started,
        env,
        receipt: Receipt::new(profile, context),
        round: 0,
    };
    if let Err(reason) = run.execute() {
        run.receipt.outcome = if control.cancelled() {
            Outcome::Cancelled
        } else if run.receipt.samples.is_empty() {
            Outcome::Refused
        } else {
            Outcome::Halted
        };
        run.receipt.reason = Some(reason);
    }
    run.receipt.elapsed_ms = evidence::elapsed_ms(started.elapsed());
    run.receipt
}

#[cfg(test)]
pub(crate) mod tests;
