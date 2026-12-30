// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/tests/workload_continuity.rs
//! Private lab controls. Passing the synthetic controls does not qualify an installation.

#[path = "workload_continuity/witness.rs"]
mod witness;

#[path = "workload_continuity/campaign.rs"]
mod campaign;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Met,
    NotMet,
    Unverified,
}

const FACTOR: u128 = 60;

// Return the largest one-based rank whose exact lower binomial tail fits
// the simultaneous error budget. Overflow cannot produce a passing rank.
fn lower_rank(runs: usize, comparisons: usize) -> Option<usize> {
    if runs < 3 || comparisons == 0 {
        return None;
    }
    let trials = 1u128.checked_shl(runs.try_into().ok()?)?;
    let allowance = trials / 20 / comparisons as u128;
    let mut term = 1u128;
    let mut tail = term;
    let mut k = 0;
    while tail <= allowance {
        term = term.checked_mul((runs - k) as u128)? / (k + 1) as u128;
        tail = tail.checked_add(term)?;
        k += 1;
    }
    (k > 0).then_some(k)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize)]
enum Cost {
    #[serde(rename = "elapsed_ns")]
    Elapsed,
    #[serde(rename = "cpu_ns")]
    Cpu,
    #[serde(rename = "resident_byte_ns")]
    ResidentByteTime,
    #[serde(rename = "response_ns")]
    Response(u32),
}

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Measurement {
    cost: Cost,
    baseline: u128,
    candidate: u128,
    uncertainty: u128,
}

impl Measurement {
    // A resident byte-nanosecond integral can exceed u64 in an ordinary
    // build. Preserve its native units and refuse unrepresentable margins.
    fn bounds(self, factor: u128, strict: bool) -> Option<(bool, bool)> {
        let e = self.uncertainty;
        if self.baseline <= e || self.candidate <= e {
            return None;
        }
        let low = self.baseline - e;
        let high = self.baseline.checked_add(e)?;
        let worst = factor.checked_mul(self.candidate.checked_add(e)?)?;
        let best = factor.checked_mul(self.candidate - e)?;
        Some((
            low > worst || (!strict && low == worst),
            high < best || (strict && high == best),
        ))
    }
}

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    ordinal: usize,
    workload: u64,
    outputs: u64,
    incident: bool,
    samples: Vec<Measurement>,
}

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    workload: u64,
    outputs: u64,
    runs: usize,
    costs: Vec<Cost>,
}

impl Plan {
    fn evaluate(&self, pairs: &[Pair]) -> Verdict {
        self.evaluate_family(pairs, self.costs.len(), FACTOR, false)
    }

    fn evaluate_family(
        &self,
        pairs: &[Pair],
        comparisons: usize,
        factor: u128,
        strict: bool,
    ) -> Verdict {
        use Cost::*;
        use Verdict::*;
        if pairs
            .iter()
            .any(|p| p.incident || p.outputs != self.outputs)
        {
            return NotMet;
        }
        if comparisons < self.costs.len()
            || !matches!(factor, 1 | FACTOR)
            || self.runs != pairs.len()
            || !self.costs.starts_with(&[Elapsed, Cpu, ResidentByteTime])
            || self.costs.len() < 4
            || self.costs[3..]
                .iter()
                .enumerate()
                .any(|(i, c)| !matches!(c, Response(_)) || self.costs[3..3 + i].contains(c))
            || pairs.iter().enumerate().any(|(i, p)| {
                p.ordinal != i
                    || p.workload != self.workload
                    || !p
                        .samples
                        .iter()
                        .map(|s| s.cost)
                        .eq(self.costs.iter().copied())
            })
        {
            return Unverified;
        }
        let Some(k) = lower_rank(self.runs, comparisons) else {
            return Unverified;
        };
        let mut result = Met;
        for i in 0..self.costs.len() {
            let mut margins = Vec::with_capacity(self.runs);
            for sample in pairs.iter().map(|p| p.samples[i]) {
                let Some(bounds) = sample.bounds(factor, strict) else {
                    result = Unverified;
                    break;
                };
                margins.push(bounds);
            }
            if margins.len() != self.runs {
                continue;
            }
            if margins.iter().filter(|(_, missed)| *missed).count() >= self.runs.div_ceil(2) {
                return NotMet;
            }
            if margins.iter().filter(|(meets, _)| !meets).count() >= k {
                result = Unverified;
            }
        }
        result
    }
}

#[test]
fn joint_goal_requires_every_axis_and_identical_work() {
    use Cost::*;
    use Verdict::*;
    assert_eq!(lower_rank(3, 1), None);
    assert_eq!(lower_rank(8, 4), Some(1));
    assert_eq!(lower_rank(10, 4), Some(2));
    assert_eq!(lower_rank(128, 4), None);
    let mut plan = Plan {
        workload: 17,
        outputs: 29,
        runs: 10,
        costs: vec![Elapsed, Cpu, ResidentByteTime, Response(1)],
    };
    let mut pairs: Vec<_> = (0..plan.runs)
        .map(|ordinal| Pair {
            ordinal,
            workload: 17,
            outputs: 29,
            incident: false,
            samples: plan
                .costs
                .iter()
                .map(|&cost| Measurement {
                    cost,
                    baseline: 600,
                    candidate: 10,
                    uncertainty: 0,
                })
                .collect(),
        })
        .collect();
    assert_eq!(plan.evaluate(&pairs), Met);
    assert_eq!(plan.evaluate(&[]), Unverified);
    assert_eq!(plan.evaluate(&pairs[..9]), Unverified);
    for i in 0..4 {
        for (n, expected) in [(2, Unverified), (5, NotMet), (10, NotMet), (0, Met)] {
            for pair in &mut pairs {
                pair.samples[i].baseline = if pair.ordinal < n { 599 } else { 600 };
            }
            assert_eq!(plan.evaluate(&pairs), expected);
        }
    }
    pairs[0].samples[0].candidate = 0;
    assert_eq!(plan.evaluate(&pairs), Unverified);
    pairs[0].incident = true;
    assert_eq!(plan.evaluate(&pairs), NotMet);
    pairs[0].incident = false;
    pairs[0].samples[0].candidate = 10;
    pairs[0].outputs = 28;
    assert_eq!(plan.evaluate(&pairs), NotMet);
    pairs[0].outputs = 29;
    pairs.swap(0, 1);
    assert_eq!(plan.evaluate(&pairs), Unverified);
    pairs.swap(0, 1);
    for p in &mut pairs {
        p.samples[0].uncertainty = 1;
    }
    assert_eq!(plan.evaluate(&pairs), Unverified);
    pairs[0].samples.pop();
    assert_eq!(plan.evaluate(&pairs), Unverified);
    plan.costs.truncate(1);
    for p in &mut pairs {
        p.samples.truncate(1);
    }
    assert_eq!(plan.evaluate(&pairs), Unverified);
}

const PERIOD_MS: u64 = 100;
const DEADLINE_MS: u64 = 250;

#[derive(Debug, Default, PartialEq, Eq)]
struct Delay {
    missed: usize,
    overdue_ms: u64,
    worst_ms: u64,
}

// Times originate at a single independent observer. Never subtract a guest
// clock from a host clock. End the union at the last observed response.
fn response_trace(count: usize, replies: &[(usize, u64)], end_ms: u64) -> Option<Delay> {
    if count == 0 || count > 1_000_000 || replies.len() > count {
        return None;
    }
    let mut replies = replies.iter().copied().peekable();
    let mut result = Delay::default();
    let mut previous = 0;
    let mut covered = 0;
    for seq in 0..count {
        let due = seq as u64 * PERIOD_MS;
        let reply = replies.next_if(|(id, _)| *id == seq);
        let at = reply.map_or(end_ms, |(_, time)| time);
        if at < due || at > end_ms || (reply.is_some() && at < previous) {
            return None;
        }
        if reply.is_some() {
            previous = at;
        }
        result.worst_ms = result.worst_ms.max(at - due);
        if reply.is_none() || at > due + DEADLINE_MS {
            result.missed += 1;
            let begin = covered.max(due + DEADLINE_MS);
            result.overdue_ms += at.saturating_sub(begin);
            covered = covered.max(at);
        }
    }
    replies.next().is_none().then_some(result)
}

#[test]
fn scheduled_probe_counts_overlaps_and_final_silence() {
    assert_eq!(
        response_trace(3, &[(0, 500), (1, 520), (2, 530)], 650),
        Some(Delay {
            missed: 3,
            overdue_ms: 280,
            worst_ms: 500
        })
    );
    assert_eq!(
        response_trace(3, &[(0, 250), (1, 350), (2, 450)], 450),
        Some(Delay {
            worst_ms: 250,
            ..Delay::default()
        })
    );
    assert_eq!(
        response_trace(1, &[(0, 251)], 251),
        Some(Delay {
            missed: 1,
            overdue_ms: 1,
            worst_ms: 251
        })
    );
    for (end, overdue_ms) in [(430, 0), (600, 150)] {
        assert_eq!(
            response_trace(3, &[(0, 250), (1, 350)], end),
            Some(Delay {
                missed: 1,
                overdue_ms,
                worst_ms: (end - 200).max(250)
            })
        );
    }
    assert!(response_trace(2, &[(0, 110), (0, 111)], 500).is_none());
    assert!(response_trace(2, &[(1, 160), (0, 170)], 500).is_none());
    assert!(response_trace(2, &[(0, 120), (1, 110)], 500).is_none());
    assert!(response_trace(2, &[(0, 20), (1, 80)], 500).is_none());
    assert!(response_trace(0, &[], 500).is_none());
}

// Isolated replay of a finite build graph. A slot permits an offer only.
// The real launch boundary remains the existing serialized reservation owner.
#[derive(Clone, Copy)]
struct Window {
    epoch: u64,
    tick: u64,
    ceiling: u64,
    held: u64,
    healthy: bool,
    fresh: bool,
    authorized: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Offer {
    epoch: u64,
    ordinal: usize,
    tick: u64,
}

struct Dispatcher {
    epoch: u64,
    workers: usize,
    limits: Vec<u64>,
    active: Vec<bool>,
    next: usize,
    ramp: usize,
    last_tick: Option<u64>,
    deadline: u64,
}

impl Dispatcher {
    fn offer(&mut self, window: Window) -> Option<Offer> {
        if self.last_tick.is_some_and(|tick| window.tick < tick) {
            self.ramp = 0;
            return None;
        }
        let advanced = self.last_tick != Some(window.tick);
        self.last_tick = Some(window.tick);
        if !window.healthy
            || !window.fresh
            || !window.authorized
            || window.epoch != self.epoch
            || window.tick >= self.deadline
        {
            self.ramp = 0;
            return None;
        }
        if advanced {
            self.ramp = self.ramp.saturating_add(1).min(self.workers);
        }
        let unit = *self.limits.get(self.next)?;
        let free = self
            .ramp
            .saturating_sub(self.active.iter().filter(|&&x| x).count());
        let affordable = window.ceiling.checked_sub(window.held)?.checked_div(unit)?;
        let slots = free
            .min(self.limits.len() - self.next)
            .min(usize::try_from(affordable).ok()?);
        (slots > 0).then_some(Offer {
            epoch: self.epoch,
            ordinal: self.next,
            tick: window.tick,
        })
    }

    fn acknowledge(&mut self, offered: Offer, current: Window) -> bool {
        if self.offer(current) != Some(offered) {
            return false;
        }
        self.active[self.next] = true;
        self.next += 1;
        true
    }

    fn finish(&mut self, epoch: u64, ordinal: usize) -> bool {
        epoch == self.epoch && self.active.get_mut(ordinal).is_some_and(std::mem::take)
    }
}

#[test]
fn shadow_dispatch_preserves_inflight_units_and_recovers() {
    let mut queue = Dispatcher {
        epoch: 7,
        workers: 2,
        limits: vec![4, 4, 8],
        active: vec![false; 3],
        next: 0,
        ramp: 0,
        last_tick: None,
        deadline: 10,
    };
    let mut live = Window {
        epoch: 7,
        tick: 1,
        ceiling: 12,
        held: 0,
        healthy: true,
        fresh: true,
        authorized: true,
    };
    let Some(first) = queue.offer(live) else {
        panic!("eligible unit must be offered")
    };
    assert_eq!(queue.next, 0);
    assert!(queue.acknowledge(first, live));
    live.held = 4;
    assert!(!queue.acknowledge(first, live));
    assert_eq!(queue.offer(live), None);
    live.tick += 1;
    let Some(second) = queue.offer(live) else {
        panic!("second slot must open")
    };
    assert!(!queue.acknowledge(second, Window { held: 10, ..live }));
    assert!(!queue.acknowledge(
        second,
        Window {
            healthy: false,
            ..live
        }
    ));
    for invalid in [
        Window {
            fresh: false,
            ..live
        },
        Window {
            authorized: false,
            ..live
        },
        Window { epoch: 8, ..live },
        Window { tick: 1, ..live },
    ] {
        assert_eq!(queue.offer(invalid), None);
        assert_eq!(queue.active, [true, false, false]);
    }
    live.tick = 3;
    assert_eq!(queue.offer(live), None);
    assert!(!queue.finish(8, 0));
    assert!(queue.finish(7, 0));
    assert!(!queue.finish(7, 0));
    live.held = 0;
    assert!(!queue.acknowledge(second, live));
    let Some(renewed) = queue.offer(live) else {
        panic!("second unit must resume")
    };
    assert!(queue.acknowledge(renewed, live));
    live.tick = 4;
    live.held = 4;
    assert_eq!(queue.offer(Window { held: 5, ..live }), None);
    assert_eq!(queue.offer(Window { held: 13, ..live }), None);
    queue.limits[2] = 0;
    assert_eq!(queue.offer(live), None);
    queue.limits[2] = 8;
    let Some(last) = queue.offer(live) else {
        panic!("exact remaining budget must fit")
    };
    assert!(queue.acknowledge(last, live));
    assert_eq!(queue.offer(Window { tick: 10, ..live }), None);
    assert_eq!(queue.active, [false, true, true]);
    assert!(queue.finish(7, 1) && queue.finish(7, 2));
    assert_eq!(queue.offer(live), None);

    // A refused tick also advances the watermark. Old observations or a
    // second evaluation of that tick cannot reopen the queue.
    let mut paused = Dispatcher {
        limits: vec![1],
        active: vec![false],
        next: 0,
        ramp: 0,
        last_tick: None,
        ..queue
    };
    assert_eq!(
        paused.offer(Window {
            fresh: false,
            ..live
        }),
        None
    );
    assert_eq!(paused.offer(Window { tick: 3, ..live }), None);
    assert_eq!(paused.offer(live), None);
    assert!(paused.offer(Window { tick: 5, ..live }).is_some());
}

#[test]
#[ignore = "requires the independent installed Windows/WSL lab capture"]
fn installed_journey_requires_responsive_sessions_and_verified_recovery()
-> Result<(), Box<dyn std::error::Error>> {
    let trace: witness::Journey = witness::capture("RAMSHARED_LAB_JOURNEY")?;
    let plan = witness::capture("RAMSHARED_LAB_MANIFEST")?;
    assert!(
        trace.acceptable(&plan),
        "incomplete journey or continuity failure"
    );
    Ok(())
}

#[test]
#[ignore = "requires passive out-of-guest service and terminal observations"]
fn services_progress_without_terminal_clients() -> Result<(), Box<dyn std::error::Error>> {
    let trace: witness::Quiet = witness::capture("RAMSHARED_LAB_QUIET")?;
    let plan = witness::capture("RAMSHARED_LAB_MANIFEST")?;
    assert!(
        trace.acceptable(&plan),
        "missing service progress or failed reopen"
    );
    Ok(())
}
