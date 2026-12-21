// SPDX-License-Identifier: GPL-2.0-only
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-wsl2d/src/spill_pump/two_phase.rs
//! Bounded two-phase zram idle aging and incompressible (`huge`) writeback
//! fallback for Linux kernels built without `CONFIG_ZRAM_TRACK_ENTRY_ACTIME`.
//!
//! Safety invariant: writing `idle = all` marks every stored page idle, so the
//! pump **never** triggers `writeback = idle` on the same tick. It waits a full
//! `idle_seconds` window during which kernel reads/writes automatically clear
//! `ZRAM_IDLE` on hot working-set pages, then drains only the genuinely cold
//! pages that remained untouched, bounded per tick by `writeback_limit_enable=1`
//! and `writeback_limit=budget_pages`.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::psi_gate::PumpAllowance;
use super::{
    PumpConfig, PumpCycleSample, PumpPolicy, TickOutcome, WritebackOutcome, classify_writeback,
    measure_cycle,
};

const RECOMPRESS_ATTR: &str = "recompress";
/// Recompress aged idle pages >= 2 KiB compressed with the armed secondary
/// compressor (`zstd`, priority=1) before spilling to NBD/SSD.
const RECOMPRESS_IDLE_THRESHOLD_SPEC: &str = "type=idle threshold=2048";
const RECOMPRESS_IDLE_FALLBACK_SPEC: &str = "type=idle";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TwoPhaseState {
    Inactive,
    MarkNext,
    Aging {
        marked_at: Duration,
        huge_drained: bool,
    },
    DrainingIdle,
}

#[derive(Clone, Debug)]
pub(super) struct TwoPhasePump {
    state: TwoPhaseState,
}

pub(super) type WriteFn<'a> = &'a mut dyn FnMut(&Path, &str) -> io::Result<String>;
pub(super) type ReadCounterFn<'a> = &'a dyn Fn(&Path) -> Option<u64>;
pub(super) type NowFn<'a> = &'a mut dyn FnMut() -> Duration;

impl TwoPhasePump {
    pub(super) fn inactive() -> Self {
        Self {
            state: TwoPhaseState::Inactive,
        }
    }

    pub(super) fn is_active(&self) -> bool {
        self.state != TwoPhaseState::Inactive
    }

    pub(super) fn activate(&mut self) {
        if self.state == TwoPhaseState::Inactive {
            self.state = TwoPhaseState::MarkNext;
        }
    }

    #[cfg(test)]
    pub(super) fn state(&self) -> TwoPhaseState {
        self.state
    }

    #[cfg(test)]
    pub(super) fn step(
        &mut self,
        config: &PumpConfig,
        policy: &PumpPolicy,
        write: WriteFn<'_>,
        read_counter: ReadCounterFn<'_>,
        now: NowFn<'_>,
    ) -> (TickOutcome, Option<PumpCycleSample>) {
        let allowance = PumpAllowance {
            allow_recompress: true,
            allow_idle_drain: true,
            urgent_pages: config.budget_pages,
        };
        self.step_gated(config, policy, allowance, write, read_counter, now)
    }

    pub(super) fn step_gated(
        &mut self,
        config: &PumpConfig,
        policy: &PumpPolicy,
        allowance: PumpAllowance,
        write: WriteFn<'_>,
        read_counter: ReadCounterFn<'_>,
        now: NowFn<'_>,
    ) -> (TickOutcome, Option<PumpCycleSample>) {
        let Some(zram_device) = config.target() else {
            self.state = TwoPhaseState::MarkNext;
            return (
                TickOutcome {
                    writeback: WritebackOutcome::NoTarget,
                    written: 0,
                    idle_fallback: true,
                },
                None,
            );
        };

        let huge_budget = if allowance.allow_idle_drain {
            config.budget_pages
        } else {
            config.budget_pages.min(allowance.urgent_pages)
        };
        match self.state {
            TwoPhaseState::Inactive => (
                TickOutcome {
                    writeback: WritebackOutcome::ProactiveUnavailable,
                    written: 0,
                    idle_fallback: true,
                },
                None,
            ),
            TwoPhaseState::MarkNext => self.mark_and_drain_huge(
                &zram_device,
                config,
                policy,
                huge_budget,
                write,
                read_counter,
                now,
            ),
            TwoPhaseState::Aging {
                marked_at,
                huge_drained,
            } => {
                let elapsed = now().saturating_sub(marked_at);
                if elapsed >= Duration::from_secs(config.idle_seconds) {
                    if !allowance.allow_recompress && !allowance.allow_idle_drain {
                        return (
                            TickOutcome {
                                writeback: WritebackOutcome::Completed,
                                written: 0,
                                idle_fallback: true,
                            },
                            None,
                        );
                    }
                    let recomp_written = if allowance.allow_recompress {
                        try_recompress_idle_pages(config, &zram_device, write)
                    } else {
                        0
                    };
                    if !allowance.allow_idle_drain {
                        return (
                            TickOutcome {
                                writeback: WritebackOutcome::Completed,
                                written: recomp_written,
                                idle_fallback: true,
                            },
                            None,
                        );
                    }
                    self.state = TwoPhaseState::DrainingIdle;
                    let (mut outcome, sample) =
                        self.drain_idle(&zram_device, config, policy, write, read_counter, now);
                    outcome.written = outcome.written.saturating_add(recomp_written);
                    (outcome, sample)
                } else if !huge_drained {
                    if huge_budget == 0 {
                        return (
                            TickOutcome {
                                writeback: WritebackOutcome::Completed,
                                written: 0,
                                idle_fallback: true,
                            },
                            None,
                        );
                    }
                    let (outcome, sample, done) = run_huge_cycle(
                        &zram_device,
                        config,
                        policy,
                        huge_budget,
                        0,
                        write,
                        read_counter,
                        now,
                    );
                    if done {
                        self.state = TwoPhaseState::Aging {
                            marked_at,
                            huge_drained: true,
                        };
                    }
                    (outcome, sample)
                } else {
                    (
                        TickOutcome {
                            writeback: WritebackOutcome::Completed,
                            written: 0,
                            idle_fallback: true,
                        },
                        None,
                    )
                }
            }
            TwoPhaseState::DrainingIdle => {
                if !allowance.allow_idle_drain {
                    return (
                        TickOutcome {
                            writeback: WritebackOutcome::Completed,
                            written: 0,
                            idle_fallback: true,
                        },
                        None,
                    );
                }
                self.drain_idle(&zram_device, config, policy, write, read_counter, now)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mark_and_drain_huge(
        &mut self,
        zram_device: &str,
        config: &PumpConfig,
        policy: &PumpPolicy,
        urgent_pages: u64,
        write: WriteFn<'_>,
        read_counter: ReadCounterFn<'_>,
        now: NowFn<'_>,
    ) -> (TickOutcome, Option<PumpCycleSample>) {
        if let Err(error) = write(&sysfs_path(zram_device, "idle"), "all") {
            return (
                TickOutcome {
                    writeback: WritebackOutcome::Failed(format!("idle: {error}")),
                    written: 0,
                    idle_fallback: true,
                },
                None,
            );
        }
        let marked_at = now();
        self.state = TwoPhaseState::Aging {
            marked_at,
            huge_drained: false,
        };
        if urgent_pages == 0 {
            return (
                TickOutcome {
                    writeback: WritebackOutcome::Completed,
                    written: 1,
                    idle_fallback: true,
                },
                None,
            );
        }
        let (outcome, sample, done) = run_huge_cycle(
            zram_device,
            config,
            policy,
            urgent_pages,
            1,
            write,
            read_counter,
            now,
        );
        if done {
            self.state = TwoPhaseState::Aging {
                marked_at,
                huge_drained: true,
            };
        }
        (outcome, sample)
    }

    fn drain_idle(
        &mut self,
        zram_device: &str,
        config: &PumpConfig,
        policy: &PumpPolicy,
        write: WriteFn<'_>,
        read_counter: ReadCounterFn<'_>,
        now: NowFn<'_>,
    ) -> (TickOutcome, Option<PumpCycleSample>) {
        let written = match arm_bounded_budget(zram_device, config.budget_pages, write) {
            Ok(count) => count,
            Err(error) => {
                return (
                    TickOutcome {
                        writeback: WritebackOutcome::Failed(error),
                        written: 0,
                        idle_fallback: true,
                    },
                    None,
                );
            }
        };
        let (outcome, sample) = trigger_writeback(
            zram_device,
            "idle",
            config.budget_pages,
            policy,
            written,
            write,
            read_counter,
            now,
        );
        let wrote_zero = sample.as_ref().is_some_and(|s| s.wrote_kib == Some(0));
        match &outcome.writeback {
            WritebackOutcome::BudgetExhausted if !wrote_zero => {
                // More aged cold pages remain; keep draining on subsequent ticks
                // without re-marking hot pages.
                self.state = TwoPhaseState::DrainingIdle;
            }
            WritebackOutcome::Completed | WritebackOutcome::BudgetExhausted => {
                self.state = TwoPhaseState::MarkNext;
            }
            WritebackOutcome::Failed(_)
            | WritebackOutcome::NoTarget
            | WritebackOutcome::ProactiveUnavailable => {}
        }
        (outcome, sample)
    }
}

fn sysfs_path(zram_device: &str, attribute: &str) -> PathBuf {
    let name = zram_device.rsplit('/').next().unwrap_or(zram_device);
    Path::new("/sys/block").join(name).join(attribute)
}

/// Best-effort cold-page secondary recompression (`CONFIG_ZRAM_MULTI_COMP`).
///
/// Triggered once per aging epoch when the kernel exposes `recompress`,
/// compacting bulky idle `lzo-rle` pages into dense `zstd` inside ZRAM before
/// spilling over NBD/SSD. Never fails the tick if the kernel declines or lacks
/// secondary recompression.
fn try_recompress_idle_pages(config: &PumpConfig, zram_device: &str, write: WriteFn<'_>) -> usize {
    let name = zram_device.rsplit('/').next().unwrap_or(zram_device);
    if !config
        .sys_block_root
        .join(name)
        .join(RECOMPRESS_ATTR)
        .exists()
    {
        return 0;
    }
    let path = sysfs_path(zram_device, RECOMPRESS_ATTR);
    match write(&path, RECOMPRESS_IDLE_THRESHOLD_SPEC) {
        Ok(_) => 1,
        Err(error) if is_unsupported_mode_error(&error.to_string()) => {
            usize::from(write(&path, RECOMPRESS_IDLE_FALLBACK_SPEC).is_ok())
        }
        Err(_) => 0,
    }
}

pub(super) fn enable_writeback_limit(
    zram_device: &str,
    write: WriteFn<'_>,
) -> Result<usize, String> {
    match write(&sysfs_path(zram_device, "writeback_limit_enable"), "1") {
        Ok(_) => Ok(1),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(format!("writeback_limit_enable: {error}")),
    }
}

fn arm_bounded_budget(
    zram_device: &str,
    budget_pages: u64,
    write: WriteFn<'_>,
) -> Result<usize, String> {
    let enabled = enable_writeback_limit(zram_device, write)?;
    let budget = budget_pages.to_string();
    write(&sysfs_path(zram_device, "writeback_limit"), &budget)
        .map_err(|error| format!("writeback_limit: {error}"))?;
    Ok(enabled + 1)
}

#[allow(clippy::too_many_arguments)]
fn trigger_writeback(
    zram_device: &str,
    mode: &str,
    budget_pages: u64,
    policy: &PumpPolicy,
    prior_written: usize,
    write: WriteFn<'_>,
    read_counter: ReadCounterFn<'_>,
    now: NowFn<'_>,
) -> (TickOutcome, Option<PumpCycleSample>) {
    let counter_path = sysfs_path(zram_device, "bd_stat");
    let before = read_counter(&counter_path);
    let started = now();
    let result = write(&sysfs_path(zram_device, "writeback"), mode);
    let elapsed = now().saturating_sub(started);
    let after = read_counter(&counter_path);
    let outcome = classify_writeback(&result);
    let sample = measure_cycle(before, after, elapsed, budget_pages, policy, &outcome);
    (
        TickOutcome {
            writeback: outcome,
            written: prior_written + 1,
            idle_fallback: true,
        },
        sample,
    )
}

fn is_unsupported_mode_error(text: &str) -> bool {
    text.contains("Invalid argument") || text.contains("EINVAL")
}

#[allow(clippy::too_many_arguments)]
fn run_huge_cycle(
    zram_device: &str,
    config: &PumpConfig,
    policy: &PumpPolicy,
    urgent_pages: u64,
    prior_written: usize,
    write: WriteFn<'_>,
    read_counter: ReadCounterFn<'_>,
    now: NowFn<'_>,
) -> (TickOutcome, Option<PumpCycleSample>, bool) {
    let budget_pages = config.budget_pages.min(urgent_pages);
    let budget_written = match arm_bounded_budget(zram_device, budget_pages, write) {
        Ok(count) => count,
        Err(error) => {
            return (
                TickOutcome {
                    writeback: WritebackOutcome::Failed(error),
                    written: prior_written,
                    idle_fallback: true,
                },
                None,
                false,
            );
        }
    };
    let (outcome, sample) = trigger_writeback(
        zram_device,
        "huge",
        budget_pages,
        policy,
        prior_written + budget_written,
        write,
        read_counter,
        now,
    );
    if let WritebackOutcome::Failed(ref msg) = outcome.writeback
        && is_unsupported_mode_error(msg)
    {
        return (
            TickOutcome {
                writeback: WritebackOutcome::Completed,
                written: outcome.written,
                idle_fallback: true,
            },
            None,
            true,
        );
    }
    let wrote_zero = sample.as_ref().is_some_and(|s| s.wrote_kib == Some(0));
    let done = match &outcome.writeback {
        WritebackOutcome::Completed => true,
        WritebackOutcome::BudgetExhausted => wrote_zero,
        _ => false,
    };
    (outcome, sample, done)
}

/// Direct `CONFIG_ZRAM_TRACK_ENTRY_ACTIME` tick that drains incompressible
/// `huge` pages before aged `idle` pages under one shared per-tick budget,
/// gated by the contract requirement memory PSI allowance.
pub(super) fn tick_direct_huge_and_idle_gated(
    config: &PumpConfig,
    policy: &PumpPolicy,
    allowance: PumpAllowance,
    write: WriteFn<'_>,
    read_counter: ReadCounterFn<'_>,
    now: NowFn<'_>,
) -> (TickOutcome, Option<PumpCycleSample>) {
    let Some(zram_device) = config.target() else {
        return (
            TickOutcome {
                writeback: WritebackOutcome::NoTarget,
                written: 0,
                idle_fallback: false,
            },
            None,
        );
    };
    let effective_budget = if allowance.allow_idle_drain {
        config.budget_pages
    } else {
        config.budget_pages.min(allowance.urgent_pages)
    };
    if !allowance.allow_recompress && !allowance.allow_idle_drain && effective_budget == 0 {
        return (
            TickOutcome {
                writeback: WritebackOutcome::Completed,
                written: 0,
                idle_fallback: false,
            },
            None,
        );
    }
    let plan = super::plan(&zram_device, effective_budget.max(1), config.idle_seconds);
    let counter_path = plan.path(&zram_device, "bd_stat");
    let mut written = 0usize;
    for step in &plan.steps {
        if step.attribute == "writeback" {
            if allowance.allow_recompress {
                written =
                    written.saturating_add(try_recompress_idle_pages(config, &zram_device, write));
            }
            let before = read_counter(&counter_path);
            let started = now();
            let wb_path = plan.path(&zram_device, step.attribute);
            let (final_outcome, step_writes) = if allowance.urgent_pages > 0 {
                let huge_res = write(&wb_path, "huge");
                let huge_outcome = classify_writeback(&huge_res);
                match huge_outcome {
                    WritebackOutcome::BudgetExhausted => (WritebackOutcome::BudgetExhausted, 1),
                    WritebackOutcome::Failed(ref msg) if is_unsupported_mode_error(msg) => {
                        if allowance.allow_idle_drain {
                            let idle_res = write(&wb_path, &step.value);
                            (classify_writeback(&idle_res), 2)
                        } else {
                            (WritebackOutcome::Completed, 1)
                        }
                    }
                    WritebackOutcome::Failed(msg) => (WritebackOutcome::Failed(msg), 1),
                    WritebackOutcome::Completed => {
                        if allowance.allow_idle_drain {
                            let idle_res = write(&wb_path, &step.value);
                            (classify_writeback(&idle_res), 2)
                        } else {
                            (WritebackOutcome::Completed, 1)
                        }
                    }
                    other => (other, 1),
                }
            } else if allowance.allow_idle_drain {
                let idle_res = write(&wb_path, &step.value);
                (classify_writeback(&idle_res), 1)
            } else {
                (WritebackOutcome::Completed, 0)
            };
            let elapsed = now().saturating_sub(started);
            let after = read_counter(&counter_path);
            let sample = measure_cycle(
                before,
                after,
                elapsed,
                effective_budget.max(1),
                policy,
                &final_outcome,
            );
            return (
                TickOutcome {
                    writeback: final_outcome,
                    written: written + step_writes,
                    idle_fallback: false,
                },
                sample,
            );
        }
        if let Err(error) = write(&plan.path(&zram_device, step.attribute), &step.value) {
            if step.attribute == "idle" {
                return (
                    TickOutcome {
                        writeback: WritebackOutcome::ProactiveUnavailable,
                        written,
                        idle_fallback: true,
                    },
                    None,
                );
            }
            return (
                TickOutcome {
                    writeback: WritebackOutcome::Failed(format!("{}: {error}", step.attribute)),
                    written,
                    idle_fallback: false,
                },
                None,
            );
        }
        written += 1;
    }
    (
        TickOutcome {
            writeback: WritebackOutcome::Failed("the writeback step was not reached".into()),
            written,
            idle_fallback: false,
        },
        None,
    )
}

impl TwoPhasePump {
    /// Runs one tick across active two-phase mode or direct writeback with PSI gating (`contract requirement`).
    pub(super) fn run_tick_gated(
        &mut self,
        effective: &PumpConfig,
        policy: &PumpPolicy,
        allowance: PumpAllowance,
        write: WriteFn<'_>,
        read_counter: ReadCounterFn<'_>,
        now: NowFn<'_>,
    ) -> (TickOutcome, Option<PumpCycleSample>) {
        if self.is_active() {
            return self.step_gated(effective, policy, allowance, write, read_counter, now);
        }
        if let Some(zdev) = effective.target() {
            let name = zdev.rsplit('/').next().unwrap_or(&zdev);
            if effective
                .sys_block_root
                .join(name)
                .join("writeback_limit_enable")
                .exists()
                && let Err(error) = enable_writeback_limit(&zdev, write)
            {
                return (
                    TickOutcome {
                        writeback: WritebackOutcome::Failed(error),
                        written: 0,
                        idle_fallback: false,
                    },
                    None,
                );
            }
        }
        let (direct_outcome, direct_sample) =
            tick_direct_huge_and_idle_gated(effective, policy, allowance, write, read_counter, now);
        if direct_outcome.writeback == WritebackOutcome::ProactiveUnavailable {
            self.activate();
            self.step_gated(effective, policy, allowance, write, read_counter, now)
        } else {
            (direct_outcome, direct_sample)
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod psi_gate_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::spill_pump::psi_gate::{
        BUDGET_EXPIRY_MS, HEARTBEAT_MIN_MS, PsiObservation, URGENT_BATCH_CAP_PAGES,
        URGENT_REFRESH_MS, decide, decide_timed, parse_memory_psi_full_avg10,
        sample_memory_psi_from,
    };

    #[test]
    fn zero_feel_psi_gate_and_scoped_priority_guard() {
        const {
            assert!(HEARTBEAT_MIN_MS < URGENT_REFRESH_MS && URGENT_REFRESH_MS < BUDGET_EXPIRY_MS);
        }

        // 1. PSI parsing: valid, malformed, NaN, out-of-range, missing file.
        let psi_text = "some avg10=0.40 avg60=0.20 avg300=0.10 total=100\nfull avg10=0.999 avg60=0.10 avg300=0.05 total=50\n";
        assert_eq!(parse_memory_psi_full_avg10(psi_text), Some(0.999));
        assert_eq!(parse_memory_psi_full_avg10("some avg10=0.1\n"), None);
        assert_eq!(parse_memory_psi_full_avg10("full avg10=NaN\n"), None);
        assert_eq!(parse_memory_psi_full_avg10("full avg10=-0.1\n"), None);
        assert_eq!(parse_memory_psi_full_avg10("full avg10=101.0\n"), None);
        assert!(!sample_memory_psi_from(Path::new("/nonexistent/psi/memory")).fresh);

        // 2. Boundary replay: 0.4, 0.999 allow optional; 1.0, 1.2, NaN, None, stale defer BOTH.
        for allowed in [0.0, 0.4, 0.999] {
            let a = decide_timed(PsiObservation::fresh(allowed), 512, Some(2000));
            assert!(a.allow_recompress && a.allow_idle_drain, "psi={allowed}");
            assert_eq!(a.urgent_pages, 100); // floor(2000 * 0.05) = 100 <= 256
        }
        for deferred in [
            PsiObservation::fresh(1.0),
            PsiObservation::fresh(1.2),
            PsiObservation::fresh(f64::NAN),
            PsiObservation::unavailable(),
            PsiObservation::stale(0.1),
        ] {
            let a = decide_timed(deferred, 512, Some(2000));
            assert!(!a.allow_recompress, "deferred={deferred:?}");
            assert!(!a.allow_idle_drain, "deferred={deferred:?}");
            assert_eq!(a.urgent_pages, 100, "urgent relief must stay independent");
        }

        // Grant exhaustion = 0 urgent pages; unknown rate = 1 supervised recovery page; cap = 256.
        assert_eq!(decide(Some(0.2), 0, Some(10_000)).urgent_pages, 0);
        assert_eq!(decide(Some(1.5), 512, None).urgent_pages, 1);
        assert_eq!(
            decide(Some(1.5), 1024, Some(100_000)).urgent_pages,
            URGENT_BATCH_CAP_PAGES
        );

        // 3. Replay through all three dispatches: direct tick, two-phase Aging, two-phase DrainingIdle.
        let tmp = std::env::temp_dir().join(format!("ramshared-psi-t7a-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("zram0")).unwrap();
        std::fs::write(tmp.join("zram0/backing_dev"), "/dev/nbd0\n").unwrap();
        std::fs::write(tmp.join("zram0/recompress"), b"").unwrap();
        let mut cfg = PumpConfig::new("/dev/nbd0");
        cfg.budget_pages = 512;
        cfg.idle_seconds = 10;
        cfg.sys_block_root = tmp.clone();
        let policy = PumpPolicy::default();

        // Dispatch A: tick_direct_huge_and_idle under high PSI (1.2%) defers recompress + idle,
        // while STILL permitting bounded urgent `huge` writeback (AF-07 progress control).
        let mut writes = Vec::new();
        let high_allow = decide_timed(PsiObservation::fresh(1.2), 512, Some(2000));
        let (out, _) = tick_direct_huge_and_idle_gated(
            &cfg,
            &policy,
            high_allow,
            &mut |p, v| {
                writes.push((
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    v.to_string(),
                ));
                Ok(String::new())
            },
            &|_| Some(0),
            &mut || Duration::from_secs(1),
        );
        assert_eq!(out.writeback, WritebackOutcome::Completed);
        assert!(writes.iter().any(|(a, v)| a == "writeback" && v == "huge"));
        assert!(!writes.iter().any(|(a, _)| a == "recompress"));
        assert!(!writes.iter().any(|(a, v)| a == "writeback" && v == "idle"));

        // Dispatch B: TwoPhasePump Aging -> expired under 1.0% defers BOTH recompress and drain_idle,
        // then under 0.4% executes both!
        let mut two = TwoPhasePump::inactive();
        two.activate();
        let mut clock = Duration::from_secs(0);
        let mut tp_writes = Vec::new();
        let _ = two.step_gated(
            &cfg,
            &policy,
            high_allow,
            &mut |p, v| {
                tp_writes.push((
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    v.to_string(),
                ));
                Ok(String::new())
            },
            &|_| Some(0),
            &mut || clock,
        );
        assert!(
            tp_writes
                .iter()
                .any(|(a, v)| a == "writeback_limit" && v == "100")
        );
        assert!(
            tp_writes
                .iter()
                .any(|(a, v)| a == "writeback" && v == "huge")
        );
        clock = Duration::from_secs(20);
        tp_writes.clear();
        let (deferred_out, _) = two.step_gated(
            &cfg,
            &policy,
            decide_timed(PsiObservation::fresh(1.0), 512, Some(2000)),
            &mut |p, v| {
                tp_writes.push((
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    v.to_string(),
                ));
                Ok(String::new())
            },
            &|_| Some(0),
            &mut || clock,
        );
        assert_eq!(deferred_out.written, 0);
        assert!(
            tp_writes.is_empty(),
            "1.0% PSI must defer recompress and idle drain"
        );

        // Now PSI drops to 0.4% -> recompress + idle drain both execute.
        let low_allow = decide_timed(PsiObservation::fresh(0.4), 512, Some(2000));
        let _ = two.step_gated(
            &cfg,
            &policy,
            low_allow,
            &mut |p, v| {
                tp_writes.push((
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    v.to_string(),
                ));
                Ok(String::new())
            },
            &|_| Some(0),
            &mut || clock,
        );
        assert!(tp_writes.iter().any(|(a, _)| a == "recompress"));
        assert!(
            tp_writes
                .iter()
                .any(|(a, v)| a == "writeback" && v == "idle")
        );

        // Dispatch C: DrainingIdle defers when PSI becomes NaN/stale.
        two.state = TwoPhaseState::DrainingIdle;
        tp_writes.clear();
        let (nan_out, _) = two.step_gated(
            &cfg,
            &policy,
            decide_timed(PsiObservation::fresh(f64::NAN), 512, Some(2000)),
            &mut |p, v| {
                tp_writes.push((
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    v.to_string(),
                ));
                Ok(String::new())
            },
            &|_| Some(0),
            &mut || clock,
        );
        assert_eq!(nan_out.written, 0);
        assert!(tp_writes.is_empty());

        // Additional gated-allowance branches across two-phase & direct dispatches:
        // (1) urgent_pages == 0 on MarkNext and Aging(!huge_drained);
        // (2) allow_recompress=true && allow_idle_drain=false;
        // (3) direct path with zero allowance, idle-only, and missing target.
        let mut two_u = TwoPhasePump::inactive();
        two_u.activate();
        let zero_allow = PumpAllowance {
            allow_recompress: false,
            allow_idle_drain: false,
            urgent_pages: 0,
        };
        let (m_out, _) = two_u.step_gated(
            &cfg,
            &policy,
            zero_allow,
            &mut |_, _| Ok(String::new()),
            &|_| Some(0),
            &mut || Duration::from_secs(0),
        );
        assert_eq!(m_out.written, 1);
        let (a_out, _) = two_u.step_gated(
            &cfg,
            &policy,
            zero_allow,
            &mut |_, _| Ok(String::new()),
            &|_| Some(0),
            &mut || Duration::from_secs(1),
        );
        assert_eq!(a_out.written, 0);
        let recomp_only = PumpAllowance {
            allow_recompress: true,
            allow_idle_drain: false,
            urgent_pages: 0,
        };
        let (r_out, _) = two_u.step_gated(
            &cfg,
            &policy,
            recomp_only,
            &mut |_, _| Ok(String::new()),
            &|_| Some(0),
            &mut || Duration::from_secs(20),
        );
        assert_eq!(r_out.written, 1);

        let (dir_zero, _) = tick_direct_huge_and_idle_gated(
            &cfg,
            &policy,
            zero_allow,
            &mut |_, _| Ok(String::new()),
            &|_| Some(0),
            &mut || Duration::from_secs(1),
        );
        assert_eq!(dir_zero.written, 0);
        let idle_only = PumpAllowance {
            allow_recompress: false,
            allow_idle_drain: true,
            urgent_pages: 0,
        };
        let (dir_idle, _) = tick_direct_huge_and_idle_gated(
            &cfg,
            &policy,
            idle_only,
            &mut |_, _| Ok(String::new()),
            &|_| Some(0),
            &mut || Duration::from_secs(1),
        );
        assert_eq!(dir_idle.writeback, WritebackOutcome::Completed);
        let mut no_target_cfg = cfg.clone();
        no_target_cfg.sys_block_root = tmp.join("missing_sys_block");
        let (nt_out, _) = tick_direct_huge_and_idle_gated(
            &no_target_cfg,
            &policy,
            low_allow,
            &mut |_, _| Ok(String::new()),
            &|_| Some(0),
            &mut || Duration::from_secs(1),
        );
        assert_eq!(nt_out.writeback, WritebackOutcome::NoTarget);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
