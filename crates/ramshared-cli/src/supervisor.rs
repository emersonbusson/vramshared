// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/supervisor.rs
//! Preventive control-plane pressure state machine.

pub(crate) mod memory_policy;

mod actions;
mod runtime;
use crate::bounded_process;
use crate::published_budget::read_status_document;
use crate::workload::{self, OwnerIdentity};
#[cfg_attr(not(test), allow(unused_imports))]
use actions::*;
pub use runtime::run;
#[cfg_attr(not(test), allow(unused_imports))]
use runtime::*;
pub(crate) use runtime::{parse_psi_full_avg10, verify_guest_launch};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::ops::Deref;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Optional Off-state planning must not launch helpers into an emergency.
/// This does not control an active cache or the authoritative lease.
pub(crate) fn off_probe_permitted() -> bool {
    collect_sample(Instant::now()).is_ok_and(|sample| sample.permits_off_probe())
}

const CACHE_STATUS_MAX_AGE_MS: u64 = 15_000;
const SYSTEMCTL_IDENTITY_TIMEOUT: Duration = Duration::from_secs(1);
const ACTION_ERROR_MAX_BYTES: usize = 1_024;
const ACTION_ERROR_TRUNCATION_MARKER: &str = " [truncated]";
const SAMPLE_DELAY_GUARDED_MS: u64 = 3_000;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SupervisorState {
    Healthy,
    Guarded,
    Critical,
    Emergency,
}

impl SupervisorState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "HEALTHY",
            Self::Guarded => "GUARDED",
            Self::Critical => "CRITICAL",
            Self::Emergency => "EMERGENCY",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PressureSample {
    pub memory_available_bytes: u64,
    pub control_reserve_bytes: u64,
    pub psi_full_avg10: f64,
    pub sample_delay_ms: u64,
}

impl PressureSample {
    fn permits_off_probe(self) -> bool {
        self.memory_available_bytes >= self.control_reserve_bytes / 2
            && (0.0..10.0).contains(&self.psi_full_avg10)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorAction {
    CloseAdmission,
    ThawDiscardable,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorActionStatus {
    Succeeded,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SupervisorActionError(String);

impl SupervisorActionError {
    fn new(raw: String) -> Self {
        let content_limit = ACTION_ERROR_MAX_BYTES - ACTION_ERROR_TRUNCATION_MARKER.len();
        let mut sanitized = String::with_capacity(raw.len().min(ACTION_ERROR_MAX_BYTES));
        let mut truncated = false;
        for character in raw.chars() {
            let character = if character.is_control() {
                ' '
            } else {
                character
            };
            if sanitized.len() + character.len_utf8() > content_limit {
                truncated = true;
                break;
            }
            sanitized.push(character);
        }
        if truncated {
            sanitized.push_str(ACTION_ERROR_TRUNCATION_MARKER);
        }
        Self(sanitized)
    }

    fn is_canonical(value: &str) -> bool {
        value.len() <= ACTION_ERROR_MAX_BYTES
            && !value.chars().any(char::is_control)
            && Self::new(value.to_string()).0 == value
    }
}

impl Deref for SupervisorActionError {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl fmt::Display for SupervisorActionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Serialize for SupervisorActionError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SupervisorActionError {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        if Self::is_canonical(&value) {
            Ok(Self(value))
        } else {
            Err(serde::de::Error::custom(
                "supervisor action error is not canonical",
            ))
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SupervisorActionResult {
    pub action: SupervisorAction,
    pub status: SupervisorActionStatus,
    pub error: Option<SupervisorActionError>,
}

impl SupervisorActionResult {
    fn from_result(action: SupervisorAction, result: Result<(), String>) -> Self {
        match result {
            Ok(()) => Self {
                action,
                status: SupervisorActionStatus::Succeeded,
                error: None,
            },
            Err(error) => Self {
                action,
                status: SupervisorActionStatus::Failed,
                error: Some(SupervisorActionError::new(error)),
            },
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SupervisorDecision {
    pub state: SupervisorState,
    pub actions: Vec<SupervisorAction>,
    pub healthy_samples: u32,
    pub cache_recovery_samples: u32,
}

#[derive(Debug)]
pub struct Supervisor {
    state: SupervisorState,
    guarded_psi_samples: u32,
    critical_psi_samples: u32,
    emergency_psi_samples: u32,
    healthy_samples: u32,
    cache_recovery_samples: u32,
}

impl Default for Supervisor {
    fn default() -> Self {
        Self {
            state: SupervisorState::Healthy,
            guarded_psi_samples: 0,
            critical_psi_samples: 0,
            emergency_psi_samples: 0,
            healthy_samples: 0,
            cache_recovery_samples: 0,
        }
    }
}

/// Whether a ledger publication failure must end the control plane.
///
/// This is the supervisor's lifetime policy over the busy signature that
/// [`workload::is_ledger_busy`] classifies. That one signature is transient:
/// another ledger actor holds the transition lock for a bounded critical
/// section and releases it. Ending the process there only crash-loops
/// `Restart=on-failure` under ordinary reservation churn and resets the
/// recovery window. Every other ledger
/// error — identity, path, I/O — is deterministic and must fail fast so the
/// fault surfaces instead of being retried forever.
fn ledger_failure_ends_control_plane(error: &str) -> bool {
    !workload::is_ledger_busy(error)
}

impl Supervisor {
    /// The supervisor a replacing control plane should start from.
    ///
    /// [`Supervisor::default`] is the fresh, never-observed case: a process
    /// with no memory of prior pressure, so a healthy host may open admission
    /// on the first sample. A restart is not that case. If the last published
    /// control state is still fresh and not `HEALTHY`, the process just
    /// replaced a supervisor that was already closing admission; adopting
    /// `Healthy` here would reopen on the first healthy sample and skip the
    /// 60-sample recovery window entirely. Start from `Guarded` instead, so
    /// admission stays closed while that window accumulates. A stale or
    /// absent record — a real reboot, or a clean first start — falls back to
    /// [`Supervisor::default`].
    fn resuming_from_prior_state(state_path: &Path, now_ms: u64) -> Self {
        match workload::last_fresh_control_state_at(state_path, now_ms) {
            Some(control_state) if control_state != SupervisorState::Healthy.as_str() => Self {
                state: SupervisorState::Guarded,
                ..Self::default()
            },
            _ => Self::default(),
        }
    }

    pub fn observe(&mut self, sample: PressureSample) -> SupervisorDecision {
        let delayed = sample.sample_delay_ms >= SAMPLE_DELAY_GUARDED_MS;
        if delayed {
            self.guarded_psi_samples = 0;
            self.critical_psi_samples = 0;
            self.emergency_psi_samples = 0;
        }
        self.guarded_psi_samples = streak(
            self.guarded_psi_samples,
            sample.psi_full_avg10 >= memory_policy::GUARDED_PSI_FULL_AVG10_PERCENT,
        );
        self.critical_psi_samples = streak(self.critical_psi_samples, sample.psi_full_avg10 >= 5.0);
        self.emergency_psi_samples =
            streak(self.emergency_psi_samples, sample.psi_full_avg10 >= 10.0);

        let emergency = sample.memory_available_bytes
            < sample.control_reserve_bytes.saturating_div(2)
            || self.emergency_psi_samples >= 5;
        let critical = sample.memory_available_bytes
            < sample
                .control_reserve_bytes
                .saturating_mul(3)
                .saturating_div(4)
            || self.critical_psi_samples >= 5;
        let guarded = sample.memory_available_bytes < sample.control_reserve_bytes
            || self.guarded_psi_samples >= 3
            || delayed;
        let calm = sample.psi_full_avg10 < 1.0 && !delayed;
        let fully_healthy = calm
            && sample.memory_available_bytes
                >= sample
                    .control_reserve_bytes
                    .saturating_add(memory_policy::RECOVERY_MARGIN_BYTES);

        let requested = if emergency {
            SupervisorState::Emergency
        } else if critical {
            SupervisorState::Critical
        } else if guarded {
            SupervisorState::Guarded
        } else {
            SupervisorState::Healthy
        };

        self.cache_recovery_samples = streak(
            self.cache_recovery_samples,
            requested == SupervisorState::Healthy
                && calm
                && sample.memory_available_bytes
                    >= sample
                        .control_reserve_bytes
                        .saturating_add(memory_policy::CACHE_RECOVERY_MARGIN_BYTES),
        );
        let previous_state = self.state;
        if requested == SupervisorState::Healthy {
            self.healthy_samples = streak(self.healthy_samples, fully_healthy);
            if previous_state == SupervisorState::Healthy || self.healthy_samples >= 60 {
                self.state = SupervisorState::Healthy;
            } else {
                // Keep admission closed while the recovery window accumulates.
                self.state = SupervisorState::Guarded;
            }
        } else {
            self.healthy_samples = 0;
            self.state = requested;
        }

        SupervisorDecision {
            state: self.state,
            actions: if self.state == SupervisorState::Healthy {
                Vec::new()
            } else {
                vec![SupervisorAction::CloseAdmission]
            },
            healthy_samples: self.healthy_samples,
            cache_recovery_samples: self.cache_recovery_samples,
        }
    }
}

fn streak(current: u32, condition: bool) -> u32 {
    if condition {
        current.saturating_add(1)
    } else {
        0
    }
}

/// The one definition of a canonical managed-workload scope name.
///
/// Both the reservation table and the supervisor's victim selection ask this
/// question, and they must agree: a name one side accepts and the other
/// rejects is how a row becomes a phantom victim.
pub(crate) fn valid_scope_unit(unit: &str) -> bool {
    unit.starts_with("ramshared-")
        && unit.ends_with(".scope")
        && unit
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'@'))
}

#[cfg(test)]
#[path = "supervisor/tests.rs"]
mod tests;
