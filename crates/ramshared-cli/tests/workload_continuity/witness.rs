// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/tests/workload_continuity/witness.rs
//! Offline assertions over independent lab observations. Never launch a
//! guest process inside a quiet window or grant installation authority.

use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

use serde::Deserialize;

use super::{DEADLINE_MS, PERIOD_MS, response_trace};

pub(super) fn capture<T: serde::de::DeserializeOwned>(
    key: &str,
) -> Result<T, Box<dyn std::error::Error>> {
    const CAP: u64 = 8 * 1024 * 1024;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(std::env::var_os(key).ok_or("missing lab capture")?)?;
    let meta = file.metadata()?;
    if !meta.is_file() || !(1..=CAP).contains(&meta.len()) {
        return Err("invalid capture type or size".into());
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(meta.len() as usize)?;
    file.take(CAP + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() {
        return Err("capture changed during read".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    run: String,
    duration_ms: u64,
    expiry_ms: u64,
    refresh_ms: u64,
    checks: Vec<ExpectedCheck>,
    expected_digests: Vec<[u8; 32]>,
    build_digest: [u8; 32],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedCheck {
    name: String,
    deadline_ms: u64,
    digest: [u8; 32],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletedCheck {
    name: String,
    finished_ms: u64,
    digest: [u8; 32],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Quiet {
    run: String,
    // External elapsed time, service start identity, observed publication
    // sequence and open clients. A wall timestamp is not a sequence.
    samples: Vec<(u64, u64, u64, usize)>,
    launch_ms: u64,
    reply_ms: u64,
    dashboard_reply_ms: u64,
    build_digest: [u8; 32],
}

impl Quiet {
    pub(super) fn acceptable(&self, plan: &Manifest) -> bool {
        let (Some(first), Some(last)) = (self.samples.first(), self.samples.last()) else {
            return false;
        };
        !plan.run.trim().is_empty()
            && self.run == plan.run
            && self.build_digest == plan.build_digest
            && plan.expiry_ms > 0
            && first.1 != 0
            && first.3 == 0
            && self.samples.windows(2).all(|p| {
                let [(at, id, beat, _), (next, owner, progress, clients)] = [p[0], p[1]];
                next > at
                    && next - at < plan.expiry_ms
                    && owner == id
                    && progress > beat
                    && clients == 0
            })
            && (last.0 - first.0) / plan.expiry_ms >= 2
            && self.launch_ms >= last.0
            && self.reply_ms >= self.launch_ms
            && self.reply_ms - self.launch_ms <= DEADLINE_MS
            && self.dashboard_reply_ms >= self.launch_ms
            && self.dashboard_reply_ms - self.launch_ms <= DEADLINE_MS
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Channel {
    kind: String,
    initial_id: u64,
    final_id: u64,
    replies: Vec<(usize, u64)>,
}

impl Channel {
    fn responsive(&self, count: usize, end_ms: u64) -> bool {
        let Some(delay) = response_trace(count, &self.replies, end_ms) else {
            return false;
        };
        let complete = self.replies.len() == count;
        let distribution = if complete {
            reply_distribution(&self.replies)
        } else {
            None
        };
        eprintln!(
            "{} replies={}/{} missed={} overdue_ms={} [p50,p95,p99,max,gap]_ms={:?}",
            self.kind,
            self.replies.len(),
            count,
            delay.missed,
            delay.overdue_ms,
            distribution
        );
        self.initial_id != 0
            && self.initial_id == self.final_id
            && delay.missed == 0
            && distribution.is_some()
    }
}

// Nearest ranks of the scheduled delays. A missing reply invalidates the
// distribution. The final field is the largest interval between replies.
fn reply_distribution(replies: &[(usize, u64)]) -> Option<[u64; 5]> {
    let n = replies.len();
    if n == 0 || n > 1_000_000 {
        return None;
    }
    let mut delays = Vec::new();
    delays.try_reserve_exact(n).ok()?;
    let mut gap = 0;
    let mut last = None;
    for (i, &(ordinal, at)) in replies.iter().enumerate() {
        if ordinal != i {
            return None;
        }
        if let Some(previous) = last {
            gap = gap.max(at.checked_sub(previous)?);
        }
        delays.push(at.checked_sub(i as u64 * PERIOD_MS)?);
        last = Some(at);
    }
    delays.sort_unstable();
    let rank = |pct: usize| delays[(n * pct).div_ceil(100) - 1];
    Some([rank(50), rank(95), rank(99), rank(100), gap])
}

#[test]
fn scheduled_tails_preserve_a_single_slow_reply_and_the_worst_gap() {
    let mut replies: Vec<_> = (0..100).map(|i| (i, i as u64 * PERIOD_MS + 5)).collect();
    replies[94].1 += 10;
    replies[98].1 += 30;
    replies[99].1 += 245;
    assert_eq!(reply_distribution(&replies), Some([5, 5, 35, 250, 315]));
    assert_eq!(reply_distribution(&[]), None);
    assert_eq!(reply_distribution(&[(0, 1), (2, 205)]), None);
    assert_eq!(reply_distribution(&[(0, 200), (1, 150)]), None);
    assert_eq!(reply_distribution(&[(0, 10), (1, 99)]), None);
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    at_ms: u64,
    origin_state: String,
    cache_state: String,
    cache_hits: Option<u64>,
    incarnation: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Readback {
    ordinal: usize,
    at_ms: u64,
    digest: [u8; 32],
    // Require an explicit source, including during origin fallback.
    source: ReadSource,
}

#[derive(Deserialize, PartialEq, Eq)]
enum ReadSource {
    Origin,
    Cache(u64),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Journey {
    run: String,
    end_ms: u64,
    channels: Vec<Channel>,
    completed_checks: Vec<CompletedCheck>,
    // Time of a new displayed sample and its originating sequence.
    samples: Vec<(u64, u64)>,
    readbacks: Vec<Readback>,
    // Observer time and the old worker incarnation refused after re-entry.
    stale_refusal: (u64, u64),
    // Before, loss, re-entry, verified post-recovery read.
    frames: [Frame; 4],
    interrupted_checks: usize,
    forced_restarts: usize,
    observer_gaps: usize,
}

impl Journey {
    fn checks_match(&self, plan: &Manifest) -> bool {
        !plan.checks.is_empty()
            && self.completed_checks.len() == plan.checks.len()
            && plan
                .checks
                .iter()
                .zip(&self.completed_checks)
                .all(|(expected, actual)| {
                    !expected.name.trim().is_empty()
                        && expected.name == actual.name
                        && expected.deadline_ms > 0
                        && actual.finished_ms <= expected.deadline_ms.min(plan.duration_ms)
                        && actual.digest == expected.digest
                })
    }

    fn recovery_matches(&self, plan: &Manifest) -> bool {
        let [before, lost, restored, after] = &self.frames;
        let (Some(old), Some(new)) = (before.incarnation, restored.incarnation) else {
            return false;
        };
        let Some(last) = self.readbacks.last() else {
            return false;
        };
        let (refused_at, refused) = self.stale_refusal;
        if old == new
            || after.incarnation != Some(new)
            || refused != old
            || !(restored.at_ms..=last.at_ms).contains(&refused_at)
            || last.at_ms > after.at_ms
            || last.source != ReadSource::Cache(new)
            || self.readbacks.len() != plan.expected_digests.len()
            || self.readbacks.windows(2).any(|r| r[0].at_ms > r[1].at_ms)
        {
            return false;
        }
        let mut counts = [0usize; 3];
        for (index, read) in self.readbacks.iter().enumerate() {
            if read.ordinal != index
                || read.digest != plan.expected_digests[index]
                || read.at_ms < before.at_ms
            {
                return false;
            }
            let phase = if read.at_ms < lost.at_ms {
                0
            } else if read.at_ms < restored.at_ms {
                1
            } else {
                2
            };
            if let ReadSource::Cache(owner) = read.source
                && [Some(old), None, Some(new)][phase] != Some(owner)
            {
                return false;
            }
            counts[phase] += 1;
        }
        counts[0] >= 1 && counts[1] >= 1 && counts[2] >= 2
    }

    pub(super) fn acceptable(&self, plan: &Manifest) -> bool {
        let Ok(count) = usize::try_from(plan.duration_ms.div_ceil(PERIOD_MS)) else {
            return false;
        };
        let Some(max_age) = plan.refresh_ms.checked_add(DEADLINE_MS) else {
            return false;
        };
        let (Some(first), Some(last)) = (self.samples.first(), self.samples.last()) else {
            return false;
        };
        let [before, lost, restored, after] = &self.frames;
        let kinds = ["terminal", "editor", "coding", "dashboard"];
        if self.channels.len() != kinds.len()
            || !kinds
                .iter()
                .all(|kind| self.channels.iter().any(|c| c.kind == *kind))
        {
            return false;
        }
        let mut responsive = true;
        for channel in &self.channels {
            responsive &= channel.responsive(count, self.end_ms);
        }
        !plan.run.trim().is_empty()
            && self.run == plan.run
            && self.end_ms >= plan.duration_ms
            && plan.refresh_ms > 0
            && self.samples.len() >= 2
            && first.0 <= max_age
            && last.0 <= self.end_ms
            && self.end_ms - last.0 <= max_age
            && self
                .samples
                .windows(2)
                .all(|w| w[1].0 > w[0].0 && w[1].0 - w[0].0 <= max_age && w[1].1 > w[0].1)
            && self.interrupted_checks == 0
            && self.forced_restarts == 0
            && self.observer_gaps == 0
            && self.frames.iter().all(|f| f.origin_state == "READY")
            && self.frames.windows(2).all(|p| p[0].at_ms < p[1].at_ms)
            && after.at_ms < plan.duration_ms
            && before.cache_state == "ACTIVE"
            && lost.cache_state == "UNAVAILABLE"
            && restored.cache_state == "ACTIVE"
            && after.cache_state == "ACTIVE"
            && matches!((restored.cache_hits,after.cache_hits),(Some(a),Some(b)) if b > a)
            && self.checks_match(plan)
            && self.recovery_matches(plan)
            && responsive
    }
}

fn manifest() -> Manifest {
    Manifest {
        run: "test".into(),
        duration_ms: 400,
        expiry_ms: 100,
        refresh_ms: 100,
        checks: vec![ExpectedCheck {
            name: "build".into(),
            deadline_ms: 370,
            digest: [2; 32],
        }],
        expected_digests: vec![[1; 32]; 4],
        build_digest: [2; 32],
    }
}

#[test]
fn passive_progress_requires_an_unbroken_identity_and_a_responsive_reopen() {
    let plan = manifest();
    let mut quiet = Quiet {
        run: plan.run.clone(),
        samples: (0..=4).map(|n| (50 * n, 7, n, 0)).collect(),
        launch_ms: 250,
        reply_ms: 500,
        dashboard_reply_ms: 475,
        build_digest: plan.build_digest,
    };
    assert!(quiet.acceptable(&plan));
    quiet.dashboard_reply_ms = 501;
    assert!(!quiet.acceptable(&plan));
    quiet.dashboard_reply_ms = 475;
    quiet.reply_ms += 1;
    assert!(!quiet.acceptable(&plan));
    quiet.reply_ms -= 1;
    for bad in [(100, 8, 2, 0), (100, 7, 1, 0), (100, 7, 2, 1), (0, 7, 2, 0)] {
        quiet.samples[2] = bad;
        assert!(!quiet.acceptable(&plan));
    }
}

fn journey(plan: &Manifest) -> Journey {
    Journey {
        run: plan.run.clone(),
        end_ms: 450,
        samples: vec![(0, 40), (200, 41), (400, 42)],
        channels: ["terminal", "editor", "coding", "dashboard"]
            .map(|kind| Channel {
                kind: kind.to_owned(),
                initial_id: 7,
                final_id: 7,
                replies: vec![(0, 10), (1, 110), (2, 210), (3, 310)],
            })
            .into(),
        completed_checks: vec![CompletedCheck {
            name: "build".into(),
            finished_ms: 370,
            digest: [2; 32],
        }],
        readbacks: [10, 110, 210, 300]
            .into_iter()
            .enumerate()
            .map(|(ordinal, at_ms)| Readback {
                ordinal,
                at_ms,
                digest: plan.expected_digests[ordinal],
                source: if ordinal == 3 {
                    ReadSource::Cache(52)
                } else {
                    ReadSource::Origin
                },
            })
            .collect(),
        stale_refusal: (250, 51),
        frames: [
            (0, "ACTIVE", 7),
            (100, "UNAVAILABLE", 7),
            (200, "ACTIVE", 0),
            (300, "ACTIVE", 1),
        ]
        .map(|(at_ms, state, hits)| Frame {
            at_ms,
            origin_state: "READY".into(),
            cache_state: state.into(),
            cache_hits: Some(hits),
            incarnation: match at_ms {
                0 => Some(51),
                100 => None,
                _ => Some(52),
            },
        }),
        interrupted_checks: 0,
        forced_restarts: 0,
        observer_gaps: 0,
    }
}

#[test]
fn journey_refuses_a_missing_reply_stale_hit_and_wrong_bytes() {
    let mut plan = manifest();
    let mut trace = journey(&plan);
    assert!(trace.acceptable(&plan));
    plan.duration_ms += 1;
    assert!(!trace.acceptable(&plan));
    plan.duration_ms -= 1;
    trace.samples[1].1 = 40;
    assert!(!trace.acceptable(&plan));
    trace.samples[1].1 = 41;
    trace.channels[0].kind = "coding".into();
    assert!(!trace.acceptable(&plan));
    trace.channels[0].kind = "terminal".into();
    trace.readbacks[1].digest[0] = 2;
    assert!(!trace.acceptable(&plan));
    trace.readbacks[1].digest[0] = 1;
    trace.frames[3].cache_hits = Some(0);
    assert!(!trace.acceptable(&plan));
    trace.frames[3].cache_hits = Some(1);
    assert!(trace.acceptable(&plan));
    trace.channels[1].replies.pop();
    assert!(!trace.acceptable(&plan));
}

#[test]
fn hit_counts_cannot_substitute_for_numbered_recovery_or_completed_checks() {
    let plan = manifest();
    assert!(journey(&plan).acceptable(&plan));
    let mutations: &[fn(&mut Journey)] = &[
        |t| t.completed_checks[0].finished_ms += 1,
        |t| t.completed_checks[0].digest[0] = 7,
        |t| t.readbacks[1].ordinal = 0,
        |t| t.readbacks[1].at_ms = 90,
        |t| t.readbacks[1].source = ReadSource::Cache(51),
        |t| t.readbacks[2].at_ms = 190,
        |t| t.readbacks[3].source = ReadSource::Origin,
        |t| t.readbacks[3].source = ReadSource::Cache(51),
        |t| t.frames[3].incarnation = Some(53),
        |t| t.stale_refusal = (199, 51),
        |t| t.stale_refusal = (300, 52),
    ];
    for (index, mutate) in mutations.iter().enumerate() {
        let mut trace = journey(&plan);
        mutate(&mut trace);
        assert!(!trace.acceptable(&plan), "accepted mutation {index}");
    }
}
