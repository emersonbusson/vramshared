// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/continuity.rs
//! Keep cross-host calls off the local sampler. One pending value replaces
//! its predecessor. Neither submission nor shutdown waits for an I/O owner.
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(super) struct Lane<T> {
    slot: Arc<Mutex<Option<T>>>,
    wake: mpsc::SyncSender<()>,
    worker: JoinHandle<()>,
}

impl<T: Send + 'static> Lane<T> {
    pub(super) fn start(
        name: &str,
        mut consume: impl FnMut(T) + Send + 'static,
    ) -> std::io::Result<Self> {
        let slot = Arc::new(Mutex::new(None));
        let pending = Arc::downgrade(&slot);
        // An I/O callback may use park internally. A private notification
        // channel keeps that callback from consuming the next wakeup.
        let (wake, ready) = mpsc::sync_channel(1);
        let worker = thread::Builder::new().name(name.into()).spawn(move || {
            while ready.recv().is_ok() {
                let item = pending.upgrade().and_then(|slot| slot.lock().ok()?.take());
                let Some(item) = item else { break };
                consume(item);
            }
        })?;
        Ok(Self { slot, wake, worker })
    }

    pub(super) fn finished(&self) -> bool {
        self.worker.is_finished()
    }

    pub(super) fn submit(&self, item: T) -> bool {
        if self.finished() {
            return false;
        }
        let Ok(mut pending) = self.slot.try_lock() else {
            return false;
        };
        // The first item owns the notification until the worker takes it.
        // Replacements reuse that notification, even during a long stall.
        if pending.replace(item).is_some() {
            return true;
        }
        self.wake.try_send(()).is_ok()
    }
}

pub(super) struct Probe<T>(Lane<(Instant, mpsc::SyncSender<T>)>);

struct Pending<T> {
    deadline: Instant,
    reply: mpsc::Receiver<T>,
}

impl<T> Pending<T> {
    fn receive(self) -> Option<T> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        let result = self.reply.recv_timeout(remaining).ok()?;
        (Instant::now() < self.deadline).then_some(result)
    }
}

impl<T: Send + 'static> Probe<T> {
    pub(super) fn start(mut read: impl FnMut() -> T + Send + 'static) -> std::io::Result<Self> {
        Lane::start(
            "rs-status",
            move |(deadline, reply): (Instant, mpsc::SyncSender<T>)| {
                if Instant::now() < deadline {
                    let _ = reply.send(read());
                }
            },
        )
        .map(Self)
    }

    pub(super) fn finished(&self) -> bool {
        self.0.finished()
    }

    pub(super) fn sample(&self, budget: Duration) -> Option<T> {
        self.request(Instant::now().checked_add(budget)?)?.receive()
    }

    fn request(&self, deadline: Instant) -> Option<Pending<T>> {
        // Each request has a private reply channel. An old completion can
        // never be mistaken for the next sample, even after a long stall.
        let (tx, rx) = mpsc::sync_channel(1);
        if !self.0.submit((deadline, tx)) {
            return None;
        }
        Some(Pending {
            deadline,
            reply: rx,
        })
    }
}

/// Start one external read while the terminal is waiting for its next frame.
/// Local counters remain independent even if the shared filesystem blocks.
pub(super) struct FrameProbe<T> {
    owner: Option<Probe<T>>,
    pending: Option<Pending<T>>,
    read: fn() -> T,
}

impl<T: Send + 'static> FrameProbe<T> {
    pub(super) fn new(read: fn() -> T) -> Self {
        Self {
            owner: None,
            pending: None,
            read,
        }
    }

    pub(super) fn prepare(&mut self, tick: Instant) {
        if self.pending.is_some()
            || tick.saturating_duration_since(Instant::now()) > Duration::from_millis(800)
        {
            return;
        }
        if self.owner.as_ref().is_none_or(Probe::finished) {
            self.owner = Probe::start(self.read).ok();
        }
        // At most one input polling interval past the target frame time.
        self.pending = self
            .owner
            .as_ref()
            .and_then(|owner| owner.request(tick.checked_add(Duration::from_millis(100))?));
    }

    pub(super) fn take(&mut self) -> Option<T> {
        let now = Instant::now();
        self.prepare(now);
        let mut pending = self.pending.take()?;
        pending.deadline = pending.deadline.min(now + Duration::from_millis(100));
        pending.receive()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    const WAIT: Duration = Duration::from_secs(2);

    #[test]
    fn terminal_prefetch_keeps_one_owner_and_discards_late_status() -> std::io::Result<()> {
        let (started, ready) = mpsc::channel();
        let (release, hold) = mpsc::channel();
        let mut n = 0;
        let mut probe = FrameProbe::new(|| 0);
        probe.owner = Some(Probe::start(move || {
            n += 1;
            if n == 1 {
                let _ = started.send(());
                let _ = hold.recv_timeout(WAIT);
            }
            n
        })?);
        probe.prepare(Instant::now() + WAIT);
        assert!(probe.pending.is_none());
        let tick = Instant::now() + Duration::from_millis(150);
        probe.prepare(tick);
        ready.recv_timeout(WAIT).unwrap();
        let deadline = probe.pending.as_ref().unwrap().deadline;
        probe.prepare(Instant::now());
        assert_eq!(probe.pending.as_ref().unwrap().deadline, deadline);
        assert_eq!(probe.take(), None);
        release.send(()).unwrap();
        assert_eq!(probe.take(), Some(2));
        Ok(())
    }

    #[test]
    fn stalled_publisher_retains_only_latest_and_never_blocks_drop() -> std::io::Result<()> {
        let (seen, reports) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let lane = Lane::start("fixture", move |n| {
            let _ = seen.send(n);
            let _ = wait.recv_timeout(WAIT);
        })?;
        assert!(lane.submit(1));
        assert_eq!(reports.recv_timeout(WAIT), Ok(1));
        for n in 2..=142 {
            assert!(lane.submit(n));
        }
        release.send(()).unwrap();
        assert_eq!(reports.recv_timeout(WAIT), Ok(142));
        let start = Instant::now();
        drop(lane);
        assert!(start.elapsed() < WAIT / 2);
        drop(release);
        assert_eq!(
            reports.recv_timeout(WAIT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        Ok(())
    }

    #[test]
    fn timed_out_status_never_satisfies_a_later_request() -> std::io::Result<()> {
        let (started, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let mut calls = 0;
        let probe = Probe::start(move || {
            calls += 1;
            if calls == 1 {
                let _ = started.send(());
                let _ = wait.recv_timeout(WAIT);
            }
            calls
        })?;
        assert_eq!(probe.sample(Duration::from_millis(100)), None);
        ready.recv_timeout(WAIT).unwrap();
        assert_eq!(probe.sample(Duration::from_millis(20)), None);
        release.send(()).unwrap();
        assert_eq!(probe.sample(WAIT), Some(2));
        assert_eq!(probe.sample(Duration::MAX), None);
        assert!(!probe.finished());
        Ok(())
    }

    #[test]
    fn an_owner_that_exited_cannot_accept_more_work() -> std::io::Result<()> {
        let lane = Lane::start("fixture", |_| {})?;
        // A notification without any pending data is an invalid owner state.
        lane.wake.try_send(()).unwrap();
        let start = Instant::now();
        while !lane.finished() {
            assert!(start.elapsed() < WAIT);
            thread::yield_now();
        }
        assert!(!lane.submit(7));
        Ok(())
    }

    #[test]
    fn a_contended_slot_cannot_hold_the_sampler() -> std::io::Result<()> {
        let probe = Probe::start(|| 1)?;
        let held = probe.0.slot.lock().unwrap();
        assert_eq!(probe.sample(WAIT), None);
        drop(held);
        assert_eq!(probe.sample(WAIT), Some(1));
        Ok(())
    }

    #[test]
    fn expired_pending_request_skips_reader_callback() -> std::io::Result<()> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (started, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let invocations = Arc::new(AtomicUsize::new(0));
        let invocations_bg = Arc::clone(&invocations);
        let probe = Probe::start(move || {
            let n = invocations_bg.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                let _ = started.send(());
                let _ = wait.recv_timeout(WAIT);
            }
            n
        })?;
        // Hold the worker inside call #1 while queuing a second request that expires in-slot.
        assert_eq!(probe.sample(Duration::from_millis(40)), None);
        ready.recv_timeout(WAIT).unwrap();
        assert_eq!(probe.sample(Duration::from_millis(15)), None);
        // Release call #1 and wait for the worker to drain the already-expired second slot
        // before submitting a fresh positive control.
        release.send(()).unwrap();
        let drain_start = Instant::now();
        while probe.0.slot.lock().unwrap().is_some() {
            assert!(drain_start.elapsed() < WAIT);
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(probe.sample(WAIT), Some(2));
        assert_eq!(invocations.load(Ordering::SeqCst), 2);
        Ok(())
    }
}
