// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/stress/campaign/evidence.rs
//! Campaign receipts and matched-run comparison.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{MIB, Mode, Outcome, PASSES, Phase, Profile, Work};

const SCHEMA: u32 = 2;

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub(crate) struct Context {
    pub(crate) version: String,
    pub(crate) revision: String,
    pub(crate) tree_state: String,
    pub(crate) executable_sha256: Option<String>,
    pub(crate) kernel: String,
    pub(crate) platform: String,
    pub(crate) machine_fingerprint: Option<String>,
    pub(crate) architecture: String,
    pub(crate) cpu: Option<String>,
    pub(crate) gpu: Option<ramshared_vram::GpuAdapterIdentity>,
    pub(crate) guest_bytes: Option<u64>,
    #[serde(default)]
    pub(crate) host_memory: Option<HostMemoryContext>,
    pub(crate) tiers: Vec<(String, u64, i32)>,
    pub(crate) effective_cache_mode: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub(crate) struct HostMemoryContext {
    pub(crate) total_bytes: u64,
    pub(crate) available_bytes: u64,
    pub(crate) commit_total_bytes: u64,
    pub(crate) commit_limit_bytes: u64,
}

impl HostMemoryContext {
    fn is_valid(self) -> bool {
        self.total_bytes > 0
            && self.available_bytes <= self.total_bytes
            && self.commit_limit_bytes > 0
            && self.commit_total_bytes <= self.commit_limit_bytes
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub(in crate::stress) struct Reading {
    pub(super) memory_psi_full_pct: Option<f64>,
    pub(super) ram_available_bytes: Option<u64>,
    #[serde(default)]
    pub(super) host_ram_available_bytes: Option<u64>,
    #[serde(default)]
    pub(super) host_commit_available_bytes: Option<u64>,
    pub(super) zram_used_bytes: Option<u64>,
    pub(super) vram_used_bytes: Option<u64>,
    pub(super) fallback_swap_used_bytes: Option<u64>,
    pub(super) zram_io_bytes: Option<u64>,
    pub(super) vram_cache_hits: Option<u64>,
    pub(super) origin_reads: Option<u64>,
    pub(super) origin_written_bytes: Option<u64>,
    pub(super) fallback_block_io_bytes: Option<u64>,
    pub(super) kernel_stall_total_us: Option<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub(crate) struct Sample {
    pub(crate) elapsed_ms: u64,
    pub(crate) round: u8,
    pub(crate) phase: Phase,
    #[serde(flatten)]
    reading: Reading,
    work: Option<Work>,
}

pub(super) fn elapsed_ms(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

impl Sample {
    pub(super) fn new(
        elapsed: Duration,
        round: u8,
        phase: Phase,
        reading: Reading,
        work: Option<Work>,
    ) -> Self {
        Self {
            elapsed_ms: elapsed_ms(elapsed),
            round,
            phase,
            reading,
            work,
        }
    }

    pub(crate) fn pressure_pct(&self) -> Option<f64> {
        self.reading.memory_psi_full_pct
    }
    pub(crate) fn ram_mib(&self) -> Option<f64> {
        as_mib(self.reading.ram_available_bytes)
    }
    pub(crate) fn zram_mib(&self) -> Option<f64> {
        as_mib(self.reading.zram_used_bytes)
    }
    pub(crate) fn vram_mib(&self) -> Option<f64> {
        as_mib(self.reading.vram_used_bytes)
    }
    pub(crate) fn ssd_mib(&self) -> Option<f64> {
        as_mib(self.reading.fallback_swap_used_bytes)
    }
    pub(crate) fn latency_ms(&self) -> Option<f64> {
        self.work.map(|work| work.latency_ms)
    }

    #[cfg(test)]
    pub(super) fn with_host_headroom(mut self, ram_available: u64, commit_available: u64) -> Self {
        self.reading.host_ram_available_bytes = Some(ram_available);
        self.reading.host_commit_available_bytes = Some(commit_available);
        self
    }

    pub(crate) fn verified_mib_per_sec(&self) -> Option<f64> {
        let work = self.work?;
        (work.latency_ms > 0.0)
            .then(|| work.verified_bytes as f64 * 1_000.0 / (MIB as f64 * work.latency_ms))
    }

    fn rate(
        &self,
        previous: Option<&Self>,
        counter: impl Fn(&Reading) -> Option<u64>,
    ) -> Option<f64> {
        let previous = previous?;
        if previous.round != self.round || previous.phase != self.phase {
            return None;
        }
        let elapsed_ms = self.elapsed_ms.checked_sub(previous.elapsed_ms)?;
        if elapsed_ms == 0 {
            return None;
        }
        let delta = counter(&self.reading)?.checked_sub(counter(&previous.reading)?)?;
        Some(delta as f64 * 1_000.0 / elapsed_ms as f64)
    }

    pub(crate) fn zram_mib_per_sec(&self, previous: Option<&Self>) -> Option<f64> {
        self.rate(previous, |reading| reading.zram_io_bytes)
            .map(|rate| rate / MIB as f64)
    }

    pub(crate) fn vram_hits_per_sec(&self, previous: Option<&Self>) -> Option<f64> {
        self.rate(previous, |reading| reading.vram_cache_hits)
    }

    pub(crate) fn origin_reads_per_sec(&self, previous: Option<&Self>) -> Option<f64> {
        self.rate(previous, |reading| reading.origin_reads)
    }

    pub(crate) fn origin_write_mib_per_sec(&self, previous: Option<&Self>) -> Option<f64> {
        self.rate(previous, |reading| reading.origin_written_bytes)
            .map(|rate| rate / MIB as f64)
    }

    pub(crate) fn ssd_mib_per_sec(&self, previous: Option<&Self>) -> Option<f64> {
        self.rate(previous, |reading| reading.fallback_block_io_bytes)
            .map(|rate| rate / MIB as f64)
    }

    pub(crate) fn stall_ms_per_sec(&self, previous: Option<&Self>) -> Option<f64> {
        self.rate(previous, |reading| reading.kernel_stall_total_us)
            .map(|rate| rate / 1_000.0)
    }
}

fn as_mib(bytes: Option<u64>) -> Option<f64> {
    bytes.map(|bytes| bytes as f64 / MIB as f64)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct TierActivity {
    pub(crate) zram: bool,
    pub(crate) vram: bool,
    pub(crate) fallback_ssd: bool,
}

impl TierActivity {
    fn all(self) -> bool {
        self.zram && self.vram && self.fallback_ssd
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Receipt {
    schema: u32,
    pub(crate) profile: Profile,
    pub(crate) context: Context,
    pub(crate) outcome: Outcome,
    pub(crate) reason: Option<String>,
    pub(crate) elapsed_ms: u64,
    pub(crate) offered_bytes: u64,
    pub(crate) completed_rounds: u8,
    pub(crate) samples: Vec<Sample>,
    pub(crate) kernel_fault_delta: Option<u64>,
    pub(crate) hung_task_delta: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Comparison {
    pub(crate) throughput_delta_pct: f64,
    pub(crate) p99_delta_pct: f64,
}

impl Receipt {
    pub(super) fn new(profile: Profile, context: Context) -> Self {
        Self {
            schema: SCHEMA,
            profile,
            context,
            outcome: Outcome::Complete,
            reason: None,
            elapsed_ms: 0,
            offered_bytes: 0,
            completed_rounds: 0,
            samples: Vec::new(),
            kernel_fault_delta: None,
            hung_task_delta: None,
        }
    }

    pub(crate) fn activity(&self, round: Option<u8>) -> TierActivity {
        let mut seen = TierActivity::default();
        for window in self.samples.windows(2) {
            let [previous, now] = window else { continue };
            if now.phase != Phase::Measure || round.is_some_and(|round| now.round != round) {
                continue;
            }
            seen.zram |= now
                .zram_mib_per_sec(Some(previous))
                .is_some_and(|rate| rate > 0.0);
            seen.vram |= now
                .vram_hits_per_sec(Some(previous))
                .is_some_and(|rate| rate > 0.0);
            // `/proc/swaps` occupancy is the portable proof of fallback
            // swap activity. A regular swapfile has no `/sys/class/block/*/stat`
            // counter, so block I/O throughput remains optional evidence.
            seen.fallback_ssd |= now
                .reading
                .fallback_swap_used_bytes
                .zip(previous.reading.fallback_swap_used_bytes)
                .is_some_and(|(current, before)| current > before);
        }
        seen
    }

    pub(crate) fn performance(&self) -> Option<(f64, f64, f64)> {
        let work: Vec<_> = self
            .samples
            .iter()
            .filter(|sample| sample.phase == Phase::Measure)
            .filter_map(|sample| sample.work)
            .collect();
        let latency: Vec<_> = work.iter().map(|work| work.latency_ms).collect();
        let millis = latency.iter().sum::<f64>();
        let bytes = work.iter().try_fold(0u64, |total, measurement| {
            total.checked_add(measurement.verified_bytes)
        })?;
        if bytes == 0 || !millis.is_finite() || millis <= 0.0 {
            return None;
        }
        let (_, p50, _, p99, _) = super::super::measure::compute_latency_percentiles(&latency);
        Some((bytes as f64 * 1_000.0 / (MIB as f64 * millis), p50, p99))
    }

    fn comparable(&self) -> bool {
        self.schema == SCHEMA
            && self.outcome == Outcome::Complete
            && (3..=5).contains(&self.profile.rounds)
            && self.completed_rounds == self.profile.rounds
            && self.offered_bytes > 0
            && self.offered_bytes <= super::CHUNK * super::MAX_CHUNKS as u64
            && self.kernel_fault_delta == Some(0)
            && self.hung_task_delta == Some(0)
            && self.context.cpu.is_some()
            && self.context.guest_bytes.is_some()
            && self.host_evidence_complete()
            && self.context.machine_fingerprint.is_some()
            && self.context.executable_sha256.is_some()
            && !self.context.kernel.is_empty()
            && self.samples.len() <= 5 * 32
            && self.samples.iter().all(|sample| {
                (1..=self.profile.rounds).contains(&sample.round)
                    && (sample.work.is_none() || sample.phase == Phase::Measure)
            })
            && self
                .samples
                .windows(2)
                .all(|pair| pair[0].elapsed_ms <= pair[1].elapsed_ms)
            && (1..=self.profile.rounds).all(|round| self.round_is_comparable(round))
    }

    fn host_evidence_complete(&self) -> bool {
        let Some(host) = self.context.host_memory else {
            return !self.context.requires_host_memory();
        };
        if !host.is_valid() {
            return false;
        }
        !self.context.requires_host_memory()
            || self
                .samples
                .iter()
                .filter(|sample| sample.phase == Phase::Measure)
                .all(|sample| {
                    sample
                        .reading
                        .host_ram_available_bytes
                        .is_some_and(|available| available <= host.total_bytes)
                        && sample
                            .reading
                            .host_commit_available_bytes
                            .is_some_and(|available| available <= host.commit_limit_bytes)
                })
    }

    fn round_is_comparable(&self, round: u8) -> bool {
        let measurements: Vec<_> = self
            .samples
            .iter()
            .filter(|sample| sample.round == round && sample.phase == Phase::Measure)
            .filter_map(|sample| sample.work)
            .collect();
        measurements.len() == usize::from(PASSES)
            && measurements.iter().all(|work| {
                work.verified_bytes == self.offered_bytes
                    && work.latency_ms.is_finite()
                    && work.latency_ms > 0.0
            })
            && (self.profile.mode == Mode::Resident
                || (self.activity(Some(round)).all()
                    && measurements
                        .iter()
                        .any(|work| work.nonresident_bytes.is_some_and(|bytes| bytes > 0))))
    }

    pub(super) fn compare(&self, reference: &Self) -> Result<Comparison, &'static str> {
        let context = &self.context;
        let baseline = &reference.context;
        if self.profile != reference.profile
            || self.offered_bytes != reference.offered_bytes
            || context.kernel != baseline.kernel
            || context.platform != baseline.platform
            || context.machine_fingerprint != baseline.machine_fingerprint
            || context.architecture != baseline.architecture
            || context.cpu != baseline.cpu
            || context.gpu != baseline.gpu
            || context.guest_bytes != baseline.guest_bytes
            || !context.host_memory_matches(baseline)
            || context.tiers != baseline.tiers
            || context.effective_cache_mode != baseline.effective_cache_mode
        {
            return Err("campaign workload or machine differs from the reference");
        }
        if !self.comparable() || !reference.comparable() {
            return Err("comparison needs matching complete rounds and measured evidence");
        }
        let (throughput, _, p99) = self.performance().ok_or("measured work missing")?;
        let (reference_throughput, _, reference_p99) =
            reference.performance().ok_or("reference work missing")?;
        if reference_p99 <= 0.0 {
            return Err("reference latency missing");
        }
        Ok(Comparison {
            throughput_delta_pct: (throughput / reference_throughput - 1.0) * 100.0,
            p99_delta_pct: (p99 / reference_p99 - 1.0) * 100.0,
        })
    }
}

impl Context {
    fn requires_host_memory(&self) -> bool {
        matches!(self.platform.as_str(), "wsl2" | "hyperv")
    }

    fn host_memory_matches(&self, other: &Self) -> bool {
        match (self.host_memory, other.host_memory) {
            (Some(current), Some(reference)) => {
                current.total_bytes == reference.total_bytes
                    && current.commit_limit_bytes == reference.commit_limit_bytes
            }
            (None, None) => !self.requires_host_memory() && !other.requires_host_memory(),
            _ => false,
        }
    }
}
