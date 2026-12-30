// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/stress/waves.rs
//! Configurable multi-wave fill-and-drain stress profiles, entropy-controlled
//! page generation, cryptographic SHA-256 readback verification, and post-wave
//! drain settlement.

use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use super::budget::CacheSample;
use super::format::{append_telemetry_log, compute_telemetry_reading};
use super::host::{StressPsi, stress_psi_sample};
use super::measure::{fold_gpu_cache_run_telemetry, fold_peak_zram_compression, published_mib};
use super::model::WaveSummary;
use super::phase_ramp::{RunExecutionContext, StressRunState};
use super::runner::StressEnvironment;
use super::{StressOptions, TierCapacityStats};

pub(super) const STRESS_PAGE_BYTES: usize = 4096;
const STRESS_PAGE_MAGIC: u64 = 0x5241_4D53_4852_4456;
const STRESS_COMPRESSIBLE_BODY_END: usize = 1408;

/// Stamp a 4 KiB page with an exact integrity signature and ~2.9:1 compressible body.
pub(super) fn fill_deterministic_compressible_page(
    page: &mut [u8],
    chunk_index: usize,
    page_index: usize,
) {
    if page.len() < STRESS_PAGE_BYTES {
        return;
    }
    let key = ((chunk_index as u64) << 32) | (page_index as u64);
    let tag = STRESS_PAGE_MAGIC ^ key;
    let check = tag.rotate_left(17) ^ 0xA5A5_A5A5_5A5A_5A5A;
    page[0..8].copy_from_slice(&tag.to_le_bytes());
    page[8..16].copy_from_slice(&(chunk_index as u64).to_le_bytes());
    page[16..24].copy_from_slice(&(page_index as u64).to_le_bytes());
    page[24..32].copy_from_slice(&check.to_le_bytes());
    const TEMPLATE: &[u8; 64] = b"RAMSHARED-CUDA-PTX-LZ4-COMPRESSIBLE-SWAP-TIER-VERIFICATION-BLOCK";
    let salt = ((chunk_index ^ page_index) & 0x0F) as u8;
    let mut off = 32;
    while off + TEMPLATE.len() <= STRESS_COMPRESSIBLE_BODY_END {
        page[off..off + TEMPLATE.len()].copy_from_slice(TEMPLATE);
        page[off] ^= salt;
        off += TEMPLATE.len();
    }
}

/// Verify deterministic page signatures across sampled pages of one chunk (`(verified, mismatches)`).
pub(super) fn verify_sampled_chunk_pages(
    chunk: &[u8],
    chunk_index: usize,
    page_stride: usize,
) -> (usize, usize) {
    let page_count = chunk.len() / STRESS_PAGE_BYTES;
    if page_count == 0 {
        return (0, 0);
    }
    let step = page_stride.max(1);
    let mut verified = 0usize;
    let mut mismatches = 0usize;
    for page_index in (0..page_count).step_by(step) {
        let start = page_index * STRESS_PAGE_BYTES;
        let page = &chunk[start..start + STRESS_PAGE_BYTES];
        let key = ((chunk_index as u64) << 32) | (page_index as u64);
        let expected_tag = STRESS_PAGE_MAGIC ^ key;
        let expected_check = expected_tag.rotate_left(17) ^ 0xA5A5_A5A5_5A5A_5A5A;
        let tag = u64::from_le_bytes(page[0..8].try_into().unwrap_or_default());
        let c_idx = u64::from_le_bytes(page[8..16].try_into().unwrap_or_default());
        let p_idx = u64::from_le_bytes(page[16..24].try_into().unwrap_or_default());
        let check = u64::from_le_bytes(page[24..32].try_into().unwrap_or_default());
        verified += 1;
        if tag != expected_tag
            || c_idx != chunk_index as u64
            || p_idx != page_index as u64
            || check != expected_check
            || page[32] != (b'R' ^ ((chunk_index ^ page_index) & 0x0F) as u8)
        {
            mismatches += 1;
        }
    }
    (verified, mismatches)
}

/// Workload entropy profile controlling Tier 1 compression ratio and Tier 2
/// incompressible (`huge`) spill rate during stress runs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EntropyProfile {
    /// Legacy ~2.9:1 structured compressible payload across all pages.
    #[default]
    Compressible,
    /// 50% compressible + 25% medium-entropy + 25% incompressible (`huge`) pages.
    Mixed,
    /// 40% structured compressible + 30% sparse/zero-heavy + 30% incompressible (`huge`) pages.
    Realistic,
}

impl EntropyProfile {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "compressible" => Ok(Self::Compressible),
            "mixed" => Ok(Self::Mixed),
            "realistic" => Ok(Self::Realistic),
            other => Err(format!(
                "invalid --entropy-profile `{other}` (expected compressible, mixed, or realistic)"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compressible => "compressible",
            Self::Mixed => "mixed",
            Self::Realistic => "realistic",
        }
    }
}

/// Deterministic xorshift64* stream for high-entropy incompressible pages.
fn fill_incompressible_tail(page: &mut [u8], seed: u64, start_offset: usize) {
    let mut state = seed | 1;
    let mut off = start_offset;
    while off + 8 <= page.len() {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let word = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
        page[off..off + 8].copy_from_slice(&word.to_le_bytes());
        off += 8;
    }
    while off < page.len() {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        page[off] = (state & 0xFF) as u8;
        off += 1;
    }
}

/// Populate the deterministic 33-byte header shared by all entropy profiles so
/// `verify_sampled_chunk_pages` stays valid across every profile.
fn write_page_header(page: &mut [u8], chunk_index: usize, page_index: usize) {
    let key = ((chunk_index as u64) << 32) | (page_index as u64);
    let tag = STRESS_PAGE_MAGIC ^ key;
    let check = tag.rotate_left(17) ^ 0xA5A5_A5A5_5A5A_5A5A;
    page[0..8].copy_from_slice(&tag.to_le_bytes());
    page[8..16].copy_from_slice(&(chunk_index as u64).to_le_bytes());
    page[16..24].copy_from_slice(&(page_index as u64).to_le_bytes());
    page[24..32].copy_from_slice(&check.to_le_bytes());
    page[32] = b'R' ^ ((chunk_index ^ page_index) & 0x0F) as u8;
}

/// Fill one 4 KiB stress page according to the selected [`EntropyProfile`].
pub(super) fn fill_page_for_profile(
    page: &mut [u8],
    profile: EntropyProfile,
    wave_index: u64,
    chunk_index: usize,
    page_index: usize,
) {
    if page.len() < STRESS_PAGE_BYTES {
        return;
    }
    let seed = (wave_index.wrapping_add(1) << 48)
        ^ ((chunk_index as u64) << 24)
        ^ (page_index as u64)
        ^ 0x9E37_79B9_7F4A_7C15;
    match profile {
        EntropyProfile::Compressible => {
            fill_deterministic_compressible_page(page, chunk_index, page_index);
        }
        EntropyProfile::Mixed => match page_index % 4 {
            0 => {
                write_page_header(page, chunk_index, page_index);
                fill_incompressible_tail(page, seed, 33);
            }
            1 => {
                fill_deterministic_compressible_page(page, chunk_index, page_index);
                fill_incompressible_tail(page, seed ^ 0xA5A5_5A5A, 2048);
            }
            _ => {
                fill_deterministic_compressible_page(page, chunk_index, page_index);
            }
        },
        EntropyProfile::Realistic => match page_index % 10 {
            0..=2 => {
                // 30% incompressible: produces zram huge_pages to drive Tier 2 spill.
                write_page_header(page, chunk_index, page_index);
                fill_incompressible_tail(page, seed, 33);
            }
            3..=5 => {
                // 30% sparse/zero-heavy heap pages (~7:1 compression).
                page.fill(0);
                write_page_header(page, chunk_index, page_index);
                const SPARSE_TOKEN: &[u8; 32] = b"RAMSHARED-HEAP-METADATA-RECORD--";
                let mut off = 64;
                while off + SPARSE_TOKEN.len() <= 512 {
                    page[off..off + SPARSE_TOKEN.len()].copy_from_slice(SPARSE_TOKEN);
                    off += SPARSE_TOKEN.len();
                }
            }
            _ => {
                // 40% structured compressible pages (~3:1 compression).
                fill_deterministic_compressible_page(page, chunk_index, page_index);
            }
        },
    }
}

/// Compute a full SHA-256 digest over one stress chunk.
pub(super) fn chunk_sha256(chunk: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(chunk);
    hasher.finalize().into()
}

/// Read back and verify every allocated chunk's SHA-256 digest while dropping
/// each chunk immediately after hashing so readback RSS stays bounded to one
/// chunk instead of faulting an entire multi-GiB wave back into RAM at once.
///
/// Returns `(chunks_verified, bytes_verified, mismatches)`.
pub(super) fn verify_and_drop_chunks_sha256(
    chunks: &mut Vec<Vec<u8>>,
    expected_digests: &[[u8; 32]],
) -> (u64, u64, u64) {
    let chunk_count = chunks.len();
    let expected_count = expected_digests.len();
    let count = chunk_count.min(expected_count);
    let mut bytes_verified = 0u64;
    let mut mismatches = 0u64;
    for (idx, chunk) in chunks.drain(..).enumerate() {
        if idx < count {
            let actual = chunk_sha256(&chunk);
            bytes_verified = bytes_verified.saturating_add(chunk.len() as u64);
            if actual != expected_digests[idx] {
                mismatches = mismatches.saturating_add(1);
            }
        }
        drop(chunk);
    }
    if chunk_count != expected_count {
        mismatches = mismatches.saturating_add(chunk_count.abs_diff(expected_count) as u64);
    }
    (count as u64, bytes_verified, mismatches)
}

/// Read back every allocated chunk end-to-end and verify its SHA-256 digest.
///
/// Returns `(chunks_verified, bytes_verified, mismatches)`.
#[cfg(test)]
pub(super) fn verify_all_chunks_sha256(
    chunks: &[Vec<u8>],
    expected_digests: &[[u8; 32]],
) -> (u64, u64, u64) {
    let count = chunks.len().min(expected_digests.len());
    let mut bytes_verified = 0u64;
    let mut mismatches = 0u64;
    for idx in 0..count {
        let actual = chunk_sha256(&chunks[idx]);
        bytes_verified = bytes_verified.saturating_add(chunks[idx].len() as u64);
        if actual != expected_digests[idx] {
            mismatches = mismatches.saturating_add(1);
        }
    }
    if chunks.len() != expected_digests.len() {
        mismatches =
            mismatches.saturating_add(chunks.len().abs_diff(expected_digests.len()) as u64);
    }
    (count as u64, bytes_verified, mismatches)
}

/// Whether Tier 2 reached its percentage target in either swap or writeback posture.
pub(super) fn tier2_target_met(
    cap2_pct: Option<u64>,
    cache_sample: Option<CacheSample>,
    target_pct: u64,
) -> bool {
    if let Some(pct) = cap2_pct {
        return pct >= target_pct;
    }
    cache_sample.is_some_and(|sample| {
        sample.target_kib > 0
            && sample.cached_kib.saturating_mul(100) / sample.target_kib >= target_pct
    })
}

/// Per-wave soak target when running multiple fill-and-drain waves within a
/// configured `--duration-sec` wall-clock campaign.
pub(super) fn wave_duration_target_sec(opts: &StressOptions) -> Option<u64> {
    let total_sec = opts.duration_sec?;
    if opts.waves <= 1 {
        return Some(total_sec);
    }
    let total_drain = opts.waves.saturating_mul(opts.drain_sec);
    let active_total = total_sec.saturating_sub(total_drain);
    let per_wave = active_total / opts.waves;
    Some(per_wave.max(opts.hold_sec.max(1)))
}

/// Observe post-wave swap drain and RAM recovery for `drain_sec` seconds,
/// recording telemetry samples on the down-slope.
pub(super) fn run_wave_drain<E: StressEnvironment>(
    ctx: &RunExecutionContext<'_>,
    environment: &E,
    state: &mut StressRunState,
    wave_number: u64,
    drain_sec: u64,
) -> (Option<u64>, Option<u64>) {
    if drain_sec == 0 {
        let free_mb = environment
            .read_mem_info()
            .map(|m| published_mib(m.avail_kib));
        let swap_mb = environment.read_swap_tiers().map(|t| t.total_mb());
        return (swap_mb, free_mb);
    }
    if !ctx.opts.json {
        println!(
            " 🔽 WAVE #{wave_number} DRAIN & RECLAIM SETTLE ({drain_sec}s observing tiers descending...)"
        );
    }
    let drain_end = Instant::now() + Duration::from_secs(drain_sec);
    let mut last_swap_mb = None;
    let mut last_free_mb = None;
    while Instant::now() < drain_end && !ctx.term_signal.load(Ordering::Relaxed) {
        ctx.last_heartbeat.store(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            Ordering::Relaxed,
        );
        let free_kib = environment.read_mem_info().map(|m| m.avail_kib);
        last_free_mb = free_kib.map(published_mib);
        let swap_sample = environment
            .read_swap_tiers()
            .zip(environment.read_swap_tier_capacities());
        let (tiers, (cap1, cap2, cap3)) = match swap_sample {
            Some(sample) => (Some(sample.0), sample.1),
            None => (
                None,
                (
                    TierCapacityStats::default(),
                    TierCapacityStats::default(),
                    TierCapacityStats::default(),
                ),
            ),
        };
        last_swap_mb = tiers.map(|t| t.total_mb());
        fold_peak_zram_compression(
            &mut state.peak_zram_compression,
            environment.read_zram_compression(),
        );
        fold_gpu_cache_run_telemetry(
            &mut state.peak_gpu_cache,
            environment.read_gpu_cache_telemetry(),
        );
        let psi_full = match stress_psi_sample(environment.read_psi_full(), ctx.required_psi) {
            StressPsi::Measured(v) => Some(v),
            StressPsi::Uninformed | StressPsi::Invalid => None,
        };
        let lat_ms = environment.probe_allocation_latency_ms();
        let reading =
            compute_telemetry_reading(lat_ms, psi_full, 0, ctx.ram_total_mb, last_swap_mb)
                .with_tier_pcts(cap1.pct(), cap2.pct(), cap3.pct());
        state.readings_count += 1;
        append_telemetry_log(&ctx.opts.telemetry_log, &reading);

        let now = Instant::now();
        let dt = now.duration_since(state.prev_sample_time).as_secs_f64();
        if state.rates.advance_io(environment.read_tier_disk_io(), dt) {
            state.prev_sample_time = now;
        }
        let remaining = drain_end.saturating_duration_since(Instant::now());
        thread::sleep(remaining.min(Duration::from_millis(500)));
    }
    (last_swap_mb, last_free_mb)
}

/// Complete one wave: run full SHA-256 readback verification over every chunk,
/// drop the wave's buffers, wait out the drain settle window, and return the
/// typed [`WaveSummary`] plus buffer-drop duration.
#[allow(clippy::too_many_arguments)]
pub(super) fn finalize_wave_and_drain<E: StressEnvironment>(
    ctx: &RunExecutionContext<'_>,
    environment: &E,
    state: &mut StressRunState,
    wave_number: u64,
    wave_start: Instant,
    wave_allocated_mb: u64,
    drain_sec: u64,
) -> (WaveSummary, Duration) {
    let t_drop = Instant::now();
    let (chunks_verified, bytes_verified, mismatches, unpaired) = match ctx.chunks.lock() {
        Ok(mut guard) => {
            let unpaired = guard.len().abs_diff(state.chunk_digests.len()) as u64;
            let (verified, bytes, failures) =
                verify_and_drop_chunks_sha256(&mut guard, &state.chunk_digests);
            (verified, bytes, failures, unpaired)
        }
        Err(_) => {
            state.safety_halt = true;
            state.fatal_halt = true;
            eprintln!("[stress] safety_halt: readback buffer lock poisoned");
            let missing = state.chunk_digests.len() as u64;
            (0, 0, missing, missing)
        }
    };
    state.sha256_chunks_verified = state.sha256_chunks_verified.saturating_add(chunks_verified);
    state.sha256_bytes_verified = state.sha256_bytes_verified.saturating_add(bytes_verified);
    state.sha256_mismatches = state.sha256_mismatches.saturating_add(mismatches);
    if mismatches > 0 {
        eprintln!(
            "[stress] safety_halt: sha256_mismatch (wave={wave_number} bad={} verified={chunks_verified} unpaired={unpaired})",
            mismatches.saturating_sub(unpaired)
        );
        state.safety_halt = true;
        state.fatal_halt = true;
    }

    state.chunk_digests.clear();
    let drop_duration = t_drop.elapsed();

    let (post_drain_swap_mb, post_drain_free_ram_mb) =
        run_wave_drain(ctx, environment, state, wave_number, drain_sec);

    let summary = WaveSummary {
        wave: wave_number,
        peak_allocated_mb: wave_allocated_mb,
        peak_zram_mb: state.peak_zram.published_mib(),
        peak_vram_cache_mb: (state.physical_cache_samples > 0)
            .then(|| published_mib(state.peak_physical_vram_kib)),
        peak_ssd_mb: state.peak_ssd.published_mib(),
        post_drain_swap_mb,
        post_drain_free_ram_mb,
        sha256_chunks_verified: chunks_verified,
        sha256_bytes_verified: bytes_verified,
        sha256_mismatches: mismatches,
        unpaired_chunks: Some(unpaired),
        elapsed_sec: (wave_start.elapsed().as_secs_f64() * 100.0).round() / 100.0,
    };
    (summary, drop_duration)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn wave_entropy_profiles_round_trip_and_detect_single_bit_flip() {
        assert_eq!(
            EntropyProfile::parse("compressible"),
            Ok(EntropyProfile::Compressible)
        );
        assert_eq!(EntropyProfile::parse("MIXED"), Ok(EntropyProfile::Mixed));
        assert_eq!(
            EntropyProfile::parse("realistic"),
            Ok(EntropyProfile::Realistic)
        );
        assert!(EntropyProfile::parse("unknown").is_err());

        for profile in [
            EntropyProfile::Compressible,
            EntropyProfile::Mixed,
            EntropyProfile::Realistic,
        ] {
            let mut chunk = vec![0u8; 16 * STRESS_PAGE_BYTES];
            for (page_idx, page) in chunk
                .as_chunks_mut::<STRESS_PAGE_BYTES>()
                .0
                .iter_mut()
                .enumerate()
            {
                fill_page_for_profile(page, profile, 1, 0, page_idx);
            }
            let (verified_pages, bad_pages) = verify_sampled_chunk_pages(&chunk, 0, 1);
            assert_eq!(verified_pages, 16);
            assert_eq!(bad_pages, 0);

            let digest = chunk_sha256(&chunk);
            let chunks = vec![chunk.clone()];
            let digests = vec![digest];
            assert_eq!(
                verify_all_chunks_sha256(&chunks, &digests),
                (1, (16 * STRESS_PAGE_BYTES) as u64, 0)
            );

            // Refusal: a single flipped bit anywhere in the chunk must be caught.
            let mut tampered = chunk;
            tampered[STRESS_PAGE_BYTES * 3 + 2049] ^= 0x01;
            let (_, _, mismatches) = verify_all_chunks_sha256(&[tampered], &digests);
            assert_eq!(mismatches, 1);
        }
    }

    #[test]
    fn verify_and_drop_chunks_sha256_streams_drops_and_detects_corruption() {
        let mut c0 = vec![0x11u8; 4 * STRESS_PAGE_BYTES];
        let c1 = vec![0x22u8; 4 * STRESS_PAGE_BYTES];
        let d0 = chunk_sha256(&c0);
        let d1 = chunk_sha256(&c1);

        // Legitimate: verifies both chunks and drains the Vec to empty.
        let mut live = vec![c0.clone(), c1.clone()];
        let (verified, bytes, mismatches) = verify_and_drop_chunks_sha256(&mut live, &[d0, d1]);
        assert_eq!(verified, 2);
        assert_eq!(bytes, (8 * STRESS_PAGE_BYTES) as u64);
        assert_eq!(mismatches, 0);
        assert!(live.is_empty(), "streaming verifier must drop every chunk");

        // Refusal 1: single-bit flip increments mismatches while still draining.
        c0[STRESS_PAGE_BYTES + 7] ^= 0x80;
        let mut corrupted = vec![c0.clone(), c1.clone()];
        let (verified_bad, _, mismatches_bad) =
            verify_and_drop_chunks_sha256(&mut corrupted, &[d0, d1]);
        assert_eq!(verified_bad, 2);
        assert_eq!(mismatches_bad, 1);
        assert!(corrupted.is_empty());

        // Refusal 2: chunk/digest count divergence increments mismatches and drains.
        let mut extra = vec![c1];
        let (verified_div, _, mismatches_div) =
            verify_and_drop_chunks_sha256(&mut extra, &[d1, d0]);
        assert_eq!(verified_div, 1);
        assert_eq!(mismatches_div, 1);
        assert!(extra.is_empty());
    }

    #[test]
    fn wave_duration_and_writeback_tier2_target_behave_deterministically() {
        let mut opts = StressOptions {
            duration_sec: Some(210),
            waves: 3,
            drain_sec: 15,
            ..StressOptions::default()
        };
        // 210 - (3 * 15) = 165 active seconds -> 55s per wave.
        assert_eq!(wave_duration_target_sec(&opts), Some(55));

        opts.waves = 1;
        assert_eq!(wave_duration_target_sec(&opts), Some(210));

        let sample = CacheSample {
            cached_kib: 512 * 1024,
            target_kib: 1024 * 1024,
            at_target: false,
        };
        assert!(tier2_target_met(None, Some(sample), 50));
        assert!(!tier2_target_met(None, Some(sample), 51));
        assert!(tier2_target_met(Some(80), None, 75));
        assert!(!tier2_target_met(Some(70), None, 75));
    }

    #[test]
    fn parse_stress_args_validates_wave_drain_and_entropy_flags() {
        let ok = super::super::parse_stress_args(&[
            "--waves".into(),
            "3".into(),
            "--drain-sec".into(),
            "15".into(),
            "--entropy-profile".into(),
            "realistic".into(),
        ])
        .unwrap();
        assert_eq!(ok.waves, 3);
        assert_eq!(ok.drain_sec, 15);
        assert_eq!(ok.entropy_profile, EntropyProfile::Realistic);

        // Multi-wave run defaults to 10 s drain settle unless explicitly overridden.
        let default_drain =
            super::super::parse_stress_args(&["--waves".into(), "2".into()]).unwrap();
        assert_eq!(default_drain.drain_sec, 10);

        let zero_drain = super::super::parse_stress_args(&[
            "--waves".into(),
            "2".into(),
            "--drain-sec".into(),
            "0".into(),
        ])
        .unwrap();
        assert_eq!(zero_drain.drain_sec, 0);

        assert!(super::super::parse_stress_args(&["--waves".into(), "0".into()]).is_err());
        assert!(super::super::parse_stress_args(&["--waves".into(), "101".into()]).is_err());
        assert!(super::super::parse_stress_args(&["--drain-sec".into(), "601".into()]).is_err());
        assert!(
            super::super::parse_stress_args(&["--entropy-profile".into(), "invalid".into()])
                .is_err()
        );
    }

    struct DrainMockEnv {
        stop_after_first_probe: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl StressEnvironment for DrainMockEnv {
        fn read_mem_info(&self) -> Option<super::super::MemInfoKib> {
            Some(super::super::MemInfoKib {
                total_kib: 8 * 1024 * 1024,
                avail_kib: 4 * 1024 * 1024,
            })
        }

        fn read_swap_tiers(&self) -> Option<super::super::SwapTiersKib> {
            Some(super::super::SwapTiersKib {
                zram_kib: 512 * 1024,
                vram_kib: 0,
                ssd_kib: 256 * 1024,
            })
        }

        fn read_swap_tier_capacities(
            &self,
        ) -> Option<(TierCapacityStats, TierCapacityStats, TierCapacityStats)> {
            Some((
                TierCapacityStats {
                    total_kib: 1024 * 1024,
                    used_kib: 512 * 1024,
                },
                TierCapacityStats::default(),
                TierCapacityStats {
                    total_kib: 1024 * 1024,
                    used_kib: 256 * 1024,
                },
            ))
        }

        fn read_psi_full(&self) -> Option<f64> {
            Some(0.25)
        }

        fn probe_allocation_latency_ms(&self) -> f64 {
            self.stop_after_first_probe.store(true, Ordering::Relaxed);
            0.4
        }

        fn read_tier_disk_total_bytes(&self) -> (u64, u64, u64) {
            (4096, 0, 4096)
        }

        fn read_zram_compression(&self) -> Option<crate::zram_compression::ZramCompression> {
            None
        }
    }

    #[test]
    fn finalize_wave_and_drain_verifies_streams_and_samples_downslope() {
        use std::sync::{Arc, Mutex, atomic::AtomicBool, atomic::AtomicU64};

        let opts = StressOptions {
            json: true,
            ..StressOptions::default()
        };
        let term = Arc::new(AtomicBool::new(false));
        let hb = Arc::new(AtomicU64::new(0));
        let mut chunk = vec![0u8; 2 * STRESS_PAGE_BYTES];
        fill_page_for_profile(
            &mut chunk[..STRESS_PAGE_BYTES],
            EntropyProfile::Mixed,
            1,
            0,
            0,
        );
        let digest = chunk_sha256(&chunk);
        let chunks = Arc::new(Mutex::new(vec![chunk]));

        let ctx = RunExecutionContext {
            opts: &opts,
            qualification_opts: &opts,
            cascade_mode: false,
            writeback_posture: false,
            required_psi: false,
            ram_total_kib: 8 * 1024 * 1024,
            ram_total_mb: Some(8192),
            initial_ssd_used_kib: Some(0),
            term_signal: &term,
            last_heartbeat: &hb,
            chunks: &chunks,
            run_start: Instant::now(),
            wave_index: 1,
            wave_duration_sec: Some(5),
        };
        let env = DrainMockEnv {
            stop_after_first_probe: Arc::clone(&term),
        };
        let mut state = StressRunState::new((0, 0, 0));
        state.chunk_digests.push(digest);

        // Legitimate: verifies SHA-256 while draining chunk Vec and records downslope sample.
        let (summary, _) =
            finalize_wave_and_drain(&ctx, &env, &mut state, 1, Instant::now(), 16, 1);
        assert_eq!(summary.sha256_chunks_verified, 1);
        assert_eq!(summary.sha256_mismatches, 0);
        assert_eq!(summary.post_drain_swap_mb, Some(768));
        assert_eq!(summary.post_drain_free_ram_mb, Some(4096));
        assert!(state.readings_count >= 1);
        assert!(!state.safety_halt);
        assert!(chunks.lock().unwrap().is_empty());

        // Refusal: corrupted digest triggers fatal safety_halt even with drain_sec=0.
        chunks.lock().unwrap().push(vec![0xAAu8; STRESS_PAGE_BYTES]);
        state.chunk_digests.push([0u8; 32]);
        let (bad_summary, _) =
            finalize_wave_and_drain(&ctx, &env, &mut state, 2, Instant::now(), 16, 0);
        assert_eq!(bad_summary.sha256_mismatches, 1);
        assert_eq!(bad_summary.unpaired_chunks, Some(0));
        assert!(state.safety_halt);
        assert!(state.fatal_halt);

        // A watchdog release before readback cannot be reported as a verified bit flip.
        state.safety_halt = false;
        state.fatal_halt = false;
        state.chunk_digests.push(digest);
        let (missing, _) =
            finalize_wave_and_drain(&ctx, &env, &mut state, 3, Instant::now(), 16, 0);
        assert_eq!(missing.sha256_chunks_verified, 0);
        assert_eq!(missing.sha256_mismatches, 1);
        assert_eq!(missing.unpaired_chunks, Some(1));
        let mut record = serde_json::to_value(&missing).unwrap();
        assert_eq!(record["unpaired_chunks"], 1);
        record.as_object_mut().unwrap().remove("unpaired_chunks");
        assert_eq!(
            serde_json::from_value::<WaveSummary>(record)
                .unwrap()
                .unpaired_chunks,
            None
        );
        assert!(state.safety_halt);
        assert!(state.fatal_halt);
    }
}
