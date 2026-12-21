// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/stress/campaign/tests.rs
#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};

use super::*;

#[derive(Default)]
struct Fixture {
    check_count: usize,
    fail_on_check: Option<usize>,
    missing_on_sample: Option<usize>,
    sample_count: usize,
    allocations: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
    ceiling: Option<u64>,
}

struct Chunk(Arc<AtomicUsize>);

impl Drop for Chunk {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

impl Environment for Fixture {
    type Chunk = Chunk;
    fn available(&mut self, _: bool) -> Result<u64, String> {
        self.check_count += 1;
        if self.fail_on_check == Some(self.check_count) {
            return Err("pressure observation lost".into());
        }
        Ok(self.ceiling.unwrap_or(CHUNK * 4))
    }

    fn reading(&mut self) -> Reading {
        self.sample_count += 1;
        Reading {
            memory_psi_full_pct: (self.missing_on_sample != Some(self.sample_count)).then_some(0.0),
            ..Reading::default()
        }
    }

    fn allocate(&mut self, _: usize) -> Result<Chunk, String> {
        self.allocations.fetch_add(1, Ordering::Relaxed);
        Ok(Chunk(self.drops.clone()))
    }

    fn advise(&mut self, _: &mut Chunk) -> Result<u64, String> {
        Ok(CHUNK / 2)
    }

    fn verify(&mut self, _: &Chunk, _: usize) -> Result<(), String> {
        Ok(())
    }

    fn wait(&mut self, _: &Control, _: Instant) {}
}

#[test]
fn campaign_phases_measure_three_rounds_and_retain_gaps() {
    let receipt = execute(
        &Control::default(),
        Instant::now(),
        Profile::new(3, Mode::Tiers),
        Context::default(),
        Fixture {
            missing_on_sample: Some(2),
            ..Fixture::default()
        },
    );
    assert_eq!(receipt.outcome, Outcome::Complete);
    assert_eq!(receipt.completed_rounds, 3);
    assert_eq!(receipt.offered_bytes, CHUNK);
    assert_eq!(receipt.samples[0].phase, Phase::Preflight);
    assert_eq!(receipt.samples[1].phase, Phase::Ramp);
    assert_eq!(receipt.samples[1].pressure_pct(), None);
    assert_eq!(receipt.samples[2].phase, Phase::Measure);
    assert_eq!(receipt.samples[2].pressure_pct(), Some(0.0));
    let phases: Vec<_> = receipt.samples.iter().map(|sample| sample.phase).collect();
    assert_eq!(
        phases
            .iter()
            .filter(|phase| **phase == Phase::Measure)
            .count(),
        48
    );
    assert_eq!(
        phases
            .iter()
            .filter(|phase| **phase == Phase::Release)
            .count(),
        3
    );
    assert_eq!(phases.last(), Some(&Phase::Recover));
    assert!(!receipt.activity(None).vram);
    assert_eq!(Profile::new(0, Mode::Resident).seconds(), 50);
    assert_eq!(Profile::new(8, Mode::Resident).seconds(), 250);
}

#[test]
fn fallback_swapfile_activity_uses_occupancy_when_block_io_is_unavailable() {
    let mut receipt = Receipt::new(Profile::new(3, Mode::Tiers), Context::default());
    receipt.samples.push(Sample::new(
        Duration::from_secs(1),
        1,
        Phase::Measure,
        Reading {
            fallback_swap_used_bytes: Some(0),
            fallback_block_io_bytes: None,
            ..Reading::default()
        },
        None,
    ));
    receipt.samples.push(Sample::new(
        Duration::from_secs(2),
        1,
        Phase::Measure,
        Reading {
            fallback_swap_used_bytes: Some(MIB),
            fallback_block_io_bytes: None,
            ..Reading::default()
        },
        None,
    ));

    assert!(receipt.activity(Some(1)).fallback_ssd);
    assert_eq!(
        receipt.samples[1].ssd_mib_per_sec(Some(&receipt.samples[0])),
        None
    );
}

#[test]
fn campaign_pressure_halts_only_its_own_work() {
    let allocations = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let fixture = |ceiling, fail_on_check| Fixture {
        fail_on_check,
        allocations: allocations.clone(),
        drops: drops.clone(),
        ceiling: Some(ceiling),
        ..Fixture::default()
    };
    let control = Control::default();
    let profile = Profile::new(3, Mode::Tiers);
    let run = |fixture| {
        execute(
            &control,
            Instant::now(),
            profile,
            Context::default(),
            fixture,
        )
    };
    assert_eq!(run(fixture(CHUNK * 4 - 1, None)).outcome, Outcome::Refused);
    assert_eq!(allocations.load(Ordering::Relaxed), 0);
    let halted = run(fixture(CHUNK * 8, Some(4)));
    assert_eq!(halted.outcome, Outcome::Halted);
    assert_eq!(halted.reason.as_deref(), Some("pressure observation lost"));
    assert_eq!(halted.samples.last().unwrap().phase, Phase::Release);
    assert_eq!(halted.completed_rounds, 0);
    assert_eq!(allocations.load(Ordering::Relaxed), 1);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert_eq!(run(fixture(CHUNK * 8, None)).outcome, Outcome::Complete);
    assert_eq!(allocations.load(Ordering::Relaxed), 7);
    assert_eq!(drops.load(Ordering::Relaxed), 7);
}

pub(crate) fn comparison_receipt(mode: Mode, duration_ms: f64) -> Receipt {
    let mut receipt = Receipt::new(
        Profile::new(3, mode),
        Context {
            cpu: Some("CPU fixture".into()),
            kernel: "kernel fixture".into(),
            machine_fingerprint: Some("machine fixture".into()),
            executable_sha256: Some("binary fixture".into()),
            guest_bytes: Some(8 * 1024 * MIB),
            ..Context::default()
        },
    );
    receipt.offered_bytes = CHUNK;
    receipt.completed_rounds = 3;
    receipt.kernel_fault_delta = Some(0);
    receipt.hung_task_delta = Some(0);
    for round in 1..=3 {
        for pass in 0..PASSES {
            let interval = Duration::from_secs(u64::from(round) * 50 + u64::from(pass) * 4);
            receipt.samples.push(Sample::new(
                interval,
                round,
                Phase::Measure,
                Reading {
                    memory_psi_full_pct: (pass != 4).then_some(f64::from(pass) / 3.0),
                    ram_available_bytes: Some(128 * MIB),
                    host_ram_available_bytes: None,
                    host_commit_available_bytes: None,
                    zram_used_bytes: Some(u64::from(pass) * MIB),
                    vram_used_bytes: Some(u64::from(pass) * MIB),
                    fallback_swap_used_bytes: Some(u64::from(pass) * MIB),
                    zram_io_bytes: Some(u64::from(pass) * MIB),
                    vram_cache_hits: Some(u64::from(pass)),
                    origin_reads: Some(u64::from(pass)),
                    origin_written_bytes: Some(u64::from(pass) * MIB),
                    fallback_block_io_bytes: Some(u64::from(pass) * MIB),
                    kernel_stall_total_us: Some(u64::from(pass) * 512),
                },
                Some(Work {
                    verified_bytes: CHUNK,
                    nonresident_bytes: Some(CHUNK),
                    latency_ms: duration_ms,
                }),
            ));
        }
    }
    receipt
}

#[test]
fn campaign_comparison_refuses_different_load_or_tier_evidence() {
    let mut reference = comparison_receipt(Mode::Tiers, 10.0);
    reference.context.effective_cache_mode = Some("independent".into());
    let mut changed = comparison_receipt(Mode::Tiers, 5.0);
    changed.context.effective_cache_mode = Some("independent".into());
    changed.context.executable_sha256 = Some("next binary".into());
    let comparison = changed.compare(&reference).unwrap();
    assert_eq!(comparison.throughput_delta_pct, 100.0);
    assert_eq!(comparison.p99_delta_pct, -50.0);

    let mut different_cache_mode = comparison_receipt(Mode::Tiers, 5.0);
    different_cache_mode.context.effective_cache_mode = Some("pooled_origin_only".into());
    different_cache_mode.context.executable_sha256 = reference.context.executable_sha256.clone();
    assert!(
        different_cache_mode
            .compare(&reference)
            .unwrap_err()
            .contains("differs")
    );

    changed.offered_bytes *= 2;
    assert!(changed.compare(&reference).unwrap_err().contains("differs"));
    changed.offered_bytes /= 2;
    changed.samples[0] = Sample::new(
        Duration::from_secs(50),
        1,
        Phase::Measure,
        Reading::default(),
        None,
    );
    assert!(
        changed
            .compare(&reference)
            .unwrap_err()
            .contains("complete")
    );
    assert!(
        changed.samples[1]
            .zram_mib_per_sec(changed.samples.first())
            .is_none()
    );
    let mut no_gpu_activity = comparison_receipt(Mode::Tiers, 5.0);
    for sample in &mut no_gpu_activity.samples {
        let reading = Reading {
            origin_reads: Some(sample.elapsed_ms),
            ..Reading::default()
        };
        *sample = Sample::new(
            Duration::from_millis(sample.elapsed_ms),
            sample.round,
            sample.phase,
            reading,
            Some(Work {
                verified_bytes: CHUNK,
                nonresident_bytes: Some(CHUNK),
                latency_ms: 5.0,
            }),
        );
    }
    assert!(no_gpu_activity.compare(&reference).is_err());
    let resident = comparison_receipt(Mode::Resident, 5.0);
    assert!(resident.compare(&resident).is_ok());
    assert!(resident.compare(&reference).is_err());
}

#[test]
fn hyperv_comparison_requires_and_matches_host_memory_evidence() {
    let mut reference = comparison_receipt(Mode::Tiers, 10.0);
    reference.context.platform = "hyperv".into();
    reference.context.host_memory = Some(HostMemoryContext {
        total_bytes: 32 * 1024 * MIB,
        available_bytes: 12 * 1024 * MIB,
        commit_total_bytes: 24 * 1024 * MIB,
        commit_limit_bytes: 64 * 1024 * MIB,
    });
    reference.samples = reference
        .samples
        .into_iter()
        .map(|sample| sample.with_host_headroom(12 * 1024 * MIB, 40 * 1024 * MIB))
        .collect();

    let mut missing = comparison_receipt(Mode::Tiers, 5.0);
    missing.context.platform = "hyperv".into();
    assert!(missing.compare(&reference).is_err());

    let mut matched = comparison_receipt(Mode::Tiers, 5.0);
    matched.context = reference.context.clone();
    matched.samples = matched
        .samples
        .into_iter()
        .map(|sample| sample.with_host_headroom(11 * 1024 * MIB, 39 * 1024 * MIB))
        .collect();
    assert!(matched.compare(&reference).is_ok());

    let mut invalid_headroom = comparison_receipt(Mode::Tiers, 5.0);
    invalid_headroom.context = reference.context.clone();
    invalid_headroom.samples = invalid_headroom
        .samples
        .into_iter()
        .map(|sample| sample.with_host_headroom(33 * 1024 * MIB, 39 * 1024 * MIB))
        .collect();
    assert!(invalid_headroom.compare(&reference).is_err());

    matched
        .context
        .host_memory
        .as_mut()
        .unwrap()
        .commit_limit_bytes += MIB;
    assert!(matched.compare(&reference).unwrap_err().contains("differs"));
}

#[test]
fn schema_one_receipts_are_not_comparable_with_host_evidence_schema() {
    let current = comparison_receipt(Mode::Tiers, 5.0);
    let mut legacy_json = serde_json::to_value(&current).unwrap();
    legacy_json["schema"] = serde_json::json!(1);
    let legacy: Receipt = serde_json::from_value(legacy_json).unwrap();

    assert!(
        legacy
            .compare(&current)
            .unwrap_err()
            .contains("complete rounds")
    );
}

pub(crate) fn held_session() -> (Session, Receiver<()>, std::sync::mpsc::SyncSender<()>) {
    let (cancelled, observed) = sync_channel(1);
    let (release, ready) = sync_channel(1);
    let session = Session::spawn(move |control, _| {
        let mut receipt = comparison_receipt(Mode::Tiers, 5.0);
        {
            let mut progress = control.progress.lock().unwrap();
            progress.phase = Some(Phase::Measure);
            progress.round = 3;
            progress.samples.clone_from(&receipt.samples);
        }
        control.wait(Instant::now() + Duration::from_secs(3));
        assert!(control.cancelled());
        cancelled.send(()).unwrap();
        ready.recv_timeout(Duration::from_secs(3)).unwrap();
        receipt.outcome = Outcome::Cancelled;
        Finished {
            receipt,
            archive: Ok("/fixture/receipt.json".into()),
            comparison: None,
        }
    })
    .unwrap();
    (session, observed, release)
}

#[test]
fn campaign_cancel_replays_once_and_waits_for_cleanup() {
    let (mut session, cancelled, release) = held_session();
    session.cancel();
    session.cancel();
    cancelled.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(session.poll().is_none());
    assert!(session.cancelling());
    release.send(()).unwrap();
    let worker = session.worker.take().unwrap();
    assert_eq!(worker.join().unwrap().receipt.outcome, Outcome::Cancelled);
    assert!(session.poll().is_none());
}
