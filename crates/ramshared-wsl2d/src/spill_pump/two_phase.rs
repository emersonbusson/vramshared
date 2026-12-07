// SPDX-License-Identifier: GPL-2.0-only
// Author: Emerson Busson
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

    pub(super) fn step(
        &mut self,
        config: &PumpConfig,
        policy: &PumpPolicy,
        write: WriteFn<'_>,
        read_counter: ReadCounterFn<'_>,
        now: NowFn<'_>,
    ) -> (TickOutcome, Option<PumpCycleSample>) {
        let Some(zram_device) = config.target() else {
            // If the zram target vanished or was rebound, start a fresh aging
            // epoch once a backing-bound zram appears again.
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

        match self.state {
            TwoPhaseState::Inactive => (
                TickOutcome {
                    writeback: WritebackOutcome::ProactiveUnavailable,
                    written: 0,
                    idle_fallback: true,
                },
                None,
            ),
            TwoPhaseState::MarkNext => {
                self.mark_and_drain_huge(&zram_device, config, policy, write, read_counter, now)
            }
            TwoPhaseState::Aging {
                marked_at,
                huge_drained,
            } => {
                let elapsed = now().saturating_sub(marked_at);
                if elapsed >= Duration::from_secs(config.idle_seconds) {
                    let recomp_written = try_recompress_idle_pages(config, &zram_device, write);
                    self.state = TwoPhaseState::DrainingIdle;
                    let (mut outcome, sample) =
                        self.drain_idle(&zram_device, config, policy, write, read_counter, now);
                    outcome.written = outcome.written.saturating_add(recomp_written);
                    (outcome, sample)
                } else if !huge_drained {
                    let (outcome, sample, done) =
                        run_huge_cycle(&zram_device, config, policy, 0, write, read_counter, now);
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
                self.drain_idle(&zram_device, config, policy, write, read_counter, now)
            }
        }
    }

    fn mark_and_drain_huge(
        &mut self,
        zram_device: &str,
        config: &PumpConfig,
        policy: &PumpPolicy,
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
        let (outcome, sample, done) =
            run_huge_cycle(zram_device, config, policy, 1, write, read_counter, now);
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

fn run_huge_cycle(
    zram_device: &str,
    config: &PumpConfig,
    policy: &PumpPolicy,
    prior_written: usize,
    write: WriteFn<'_>,
    read_counter: ReadCounterFn<'_>,
    now: NowFn<'_>,
) -> (TickOutcome, Option<PumpCycleSample>, bool) {
    let budget_written = match arm_bounded_budget(zram_device, config.budget_pages, write) {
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
        config.budget_pages,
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
/// `huge` pages before aged `idle` pages under one shared per-tick budget.
///
/// Order contract:
/// 1. `idle = <idle_seconds>` (if refused, returns `ProactiveUnavailable` so
///    the runner activates the two-phase aging fallback).
/// 2. `writeback_limit = <budget_pages>` (bounds both triggers together).
/// 3. `writeback = huge` (tolerating `EINVAL`; stopping immediately on `EIO`
///    budget exhaustion or any non-`EINVAL` tier error).
/// 4. `writeback = idle` (only if `huge` left budget remaining).
pub(super) fn tick_direct_huge_and_idle(
    config: &PumpConfig,
    policy: &PumpPolicy,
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
    let plan = super::plan(&zram_device, config.budget_pages, config.idle_seconds);
    let counter_path = plan.path(&zram_device, "bd_stat");
    let mut written = 0usize;
    for step in &plan.steps {
        if step.attribute == "writeback" {
            written =
                written.saturating_add(try_recompress_idle_pages(config, &zram_device, write));
            let before = read_counter(&counter_path);
            let started = now();
            let wb_path = plan.path(&zram_device, step.attribute);
            let huge_res = write(&wb_path, "huge");
            let huge_outcome = classify_writeback(&huge_res);
            let (final_outcome, step_writes) = match huge_outcome {
                WritebackOutcome::BudgetExhausted => (WritebackOutcome::BudgetExhausted, 1),
                WritebackOutcome::Failed(ref msg) if is_unsupported_mode_error(msg) => {
                    let idle_res = write(&wb_path, &step.value);
                    (classify_writeback(&idle_res), 2)
                }
                WritebackOutcome::Failed(msg) => (WritebackOutcome::Failed(msg), 1),
                WritebackOutcome::Completed => {
                    let idle_res = write(&wb_path, &step.value);
                    (classify_writeback(&idle_res), 2)
                }
                other => (other, 1),
            };
            let elapsed = now().saturating_sub(started);
            let after = read_counter(&counter_path);
            let sample = measure_cycle(
                before,
                after,
                elapsed,
                config.budget_pages,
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

#[cfg(test)]
mod tests;
