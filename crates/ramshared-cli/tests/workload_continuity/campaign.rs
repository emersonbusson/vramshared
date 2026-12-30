// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/tests/workload_continuity/campaign.rs
//! Paired loaded cells only. A passing comparison cannot qualify storage,
//! installation, or the separate native and idle controls.

use super::{Cost, FACTOR, Measurement, Pair, Plan, Verdict, lower_rank, witness};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
enum Platform {
    Wsl,
    CiGuest,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
enum Placement {
    External,
    Managed,
    Mixed,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Cell {
    platform: Platform,
    placement: Placement,
    warm: bool,
}

fn required() -> impl Iterator<Item = Cell> {
    [Platform::Wsl, Platform::CiGuest]
        .into_iter()
        .flat_map(|platform| {
            [Placement::External, Placement::Managed, Placement::Mixed]
                .into_iter()
                .flat_map(move |placement| {
                    [false, true].map(|warm| Cell {
                        platform,
                        placement,
                        warm,
                    })
                })
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Design {
    run: String,
    plan: Plan,
    // The smallest predeclared success probability over the independent pilot.
    pilot_run: String,
    pilot_successes: u32,
    pilot_pairs: u32,
    additional_comparisons: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Capture {
    run: String,
    cells: Vec<(Cell, Vec<Pair>)>,
}

impl Design {
    fn powered(&self, comparisons: usize) -> bool {
        if self.pilot_run.trim().is_empty()
            || self.pilot_run == self.run
            || self.pilot_pairs == 0
            || self.pilot_successes > self.pilot_pairs
        {
            return false;
        }
        let Some(k) = lower_rank(self.plan.runs, comparisons) else {
            return false;
        };
        // Sum the probability of at most k-1 misses. This planning check
        // never substitutes a pilot observation into the integer verdict.
        let p = f64::from(self.pilot_successes) / f64::from(self.pilot_pairs);
        let mut tail = vec![0.0; k];
        tail[0] = 1.0;
        for _ in 0..self.plan.runs {
            for j in (1..k).rev() {
                tail[j] = tail[j] * p + tail[j - 1] * (1.0 - p);
            }
            tail[0] *= p;
        }
        tail.iter().sum::<f64>() >= 0.90
    }

    fn evaluate(&self, capture: &Capture) -> Verdict {
        use Verdict::*;
        if self.run.trim().is_empty() || capture.run != self.run {
            return Unverified;
        }
        if capture
            .cells
            .iter()
            .flat_map(|c| &c.1)
            .any(|p| p.incident || p.outputs != self.plan.outputs)
        {
            return NotMet;
        }
        let Some(m) = required()
            .count()
            .checked_mul(self.plan.costs.len())
            .and_then(|n| n.checked_add(self.additional_comparisons))
        else {
            return Unverified;
        };
        if !capture.cells.iter().map(|c| c.0).eq(required())
            || ![1, 2, 3, 4]
                .iter()
                .all(|&channel| self.plan.costs.contains(&Cost::Response(channel)))
        {
            return Unverified;
        }
        let mut verdict = if self.powered(m) { Met } else { Unverified };
        for (_, pairs) in &capture.cells {
            match self.plan.evaluate_family(pairs, m, FACTOR, false) {
                NotMet => return NotMet,
                Unverified => verdict = Unverified,
                Met => {}
            }
        }
        verdict
    }
}

#[test]
#[ignore = "requires independent paired loaded cells and the frozen comparison family"]
fn observed_loaded_cells_meet_every_bound() -> Result<(), Box<dyn std::error::Error>> {
    let design: Design = witness::capture("RAMSHARED_LAB_DESIGN")?;
    let capture = witness::capture("RAMSHARED_LAB_PAIRS")?;
    assert_eq!(design.evaluate(&capture), Verdict::Met);
    Ok(())
}

#[test]
fn whole_family_rejects_missing_cells_and_unpowered_trials() {
    use Cost::*;
    use Verdict::*;
    let mut design = Design {
        run: "paired".into(),
        plan: Plan {
            workload: 37,
            outputs: 12,
            runs: 12,
            costs: vec![
                Elapsed,
                Cpu,
                ResidentByteTime,
                Response(1),
                Response(2),
                Response(3),
                Response(4),
            ],
        },
        pilot_run: "pilot".into(),
        pilot_pairs: 1000,
        pilot_successes: 999,
        additional_comparisons: 1,
    };
    let pairs: Vec<_> = (0..design.plan.runs)
        .map(|ordinal| Pair {
            ordinal,
            workload: 37,
            outputs: 12,
            incident: false,
            samples: design
                .plan
                .costs
                .iter()
                .map(|&cost| {
                    let candidate = if cost == ResidentByteTime {
                        1u128 << 74
                    } else {
                        10
                    };
                    Measurement {
                        cost,
                        baseline: FACTOR * candidate,
                        candidate,
                        uncertainty: 0,
                    }
                })
                .collect(),
        })
        .collect();
    let mut capture = Capture {
        run: design.run.clone(),
        cells: required().map(|c| (c, pairs.clone())).collect(),
    };
    assert_eq!(design.evaluate(&capture), Met);
    design.pilot_successes = 900;
    assert_eq!(design.evaluate(&capture), Unverified);
    design.pilot_successes = 999;
    capture.cells.swap(0, 1);
    assert_eq!(design.evaluate(&capture), Unverified);
    capture.cells.swap(0, 1);
    capture.cells[0].1[0].samples[0].baseline -= 1;
    // One cell in isolation would pass. The registered family would not.
    assert_eq!(design.plan.evaluate(&capture.cells[0].1), Met);
    assert_eq!(design.evaluate(&capture), Unverified);
    for pair in &mut capture.cells[11].1 {
        pair.samples[3].baseline -= 1;
    }
    assert_eq!(design.evaluate(&capture), NotMet);
    capture.cells.pop();
    assert_eq!(design.evaluate(&capture), Unverified);
    capture.cells[1].1[0].incident = true;
    assert_eq!(design.evaluate(&capture), NotMet);
    let mut m = pairs[0].samples[2];
    m.baseline = m.candidate;
    assert_eq!(m.bounds(1, false), Some((true, false)));
    assert_eq!(m.bounds(1, true), Some((false, true)));
    m.candidate = u128::MAX;
    assert_eq!(m.bounds(FACTOR, false), None);
}

// Fixed ready order and durations. The external unit runs independently
// throughout the replay and never enters the reservation queue.
#[derive(Debug, Default)]
struct Replay {
    starts: Vec<(usize, u64)>,
    completed: Vec<usize>,
    in_flight: usize,
    refusal_ticks: u64,
    external: usize,
}

fn replay(placement: Placement, paced: bool, deadline: u64) -> Replay {
    use super::{Dispatcher, Window};
    let mut result = Replay::default();
    let owned = match placement {
        Placement::External => 0,
        Placement::Mixed => 2,
        Placement::Managed => 3,
    };
    result.external = 3 - owned;
    let mut queue = Dispatcher {
        epoch: 1,
        workers: 2,
        limits: [4, 4, 8][..owned].to_vec(),
        active: vec![false; owned],
        next: 0,
        ramp: 0,
        last_tick: None,
        deadline,
    };
    for tick in 0..=deadline {
        for &(ordinal, start) in &result.starts {
            if tick == start + 3 {
                assert!(queue.finish(1, ordinal));
                result.completed.push(ordinal);
            }
        }
        let healthy = tick != 1;
        if !paced && healthy {
            queue.ramp = queue.workers;
        }
        while queue.next < owned {
            let held = queue
                .active
                .iter()
                .zip(&queue.limits)
                .filter_map(|(active, &limit)| active.then_some(limit))
                .sum();
            let window = Window {
                epoch: 1,
                tick,
                ceiling: 12,
                held,
                healthy,
                fresh: true,
                authorized: true,
            };
            let Some(offer) = queue.offer(window) else {
                result.refusal_ticks += 1;
                break;
            };
            assert!(queue.acknowledge(offer, window));
            result.starts.push((offer.ordinal, tick));
        }
    }
    result.in_flight = queue.active.iter().filter(|&&x| x).count();
    result
}

#[test]
fn admission_and_pacing_record_queue_delay_without_claiming_external_work() {
    for placement in [Placement::External, Placement::Managed, Placement::Mixed] {
        let admission = replay(placement, false, 10);
        let paced = replay(placement, true, 10);
        assert_eq!(admission.completed, paced.completed);
        assert_eq!(paced.completed.len() + paced.external, 3);
        assert_eq!(paced.in_flight + admission.in_flight, 0);
        assert!(paced.starts.iter().all(|&(_, start)| start != 1));
        if placement == Placement::External {
            assert!(paced.starts.is_empty() && admission.starts.is_empty());
            assert_eq!(paced.refusal_ticks, 0);
        } else {
            assert_eq!(admission.starts[1], (1, 0));
            assert_eq!(paced.starts[1], (1, 3));
            assert!(paced.refusal_ticks > 0);
        }
    }
    let cutoff = replay(Placement::Managed, true, 2);
    assert_eq!(cutoff.starts, [(0, 0)]);
    assert_eq!(cutoff.in_flight, 1);
    assert!(cutoff.completed.is_empty());
}
