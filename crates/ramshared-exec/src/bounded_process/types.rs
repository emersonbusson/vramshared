// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-exec/src/bounded_process/types.rs
//! Typed errors and captured output records for bounded subprocess execution.

use std::fmt;
use std::io;
use std::process::ExitStatus;
use std::time::Duration;

#[derive(Debug)]
pub enum ProcessSpawnError {
    BinaryNotFound {
        command: String,
    },
    ExecutionTimeout {
        command: String,
        timeout: Duration,
    },
    NonZeroExit {
        command: String,
        exit_code: i32,
        stderr: String,
    },
    SpawnFailed {
        command: String,
        kind: io::ErrorKind,
        detail: String,
    },
    FatalContainment {
        detail: String,
    },
    PipeError {
        detail: String,
    },
    GenericError {
        detail: String,
    },
}

impl ProcessSpawnError {
    pub(crate) fn new(detail: impl Into<String>) -> Self {
        let detail_str = detail.into();
        if detail_str.contains("pipe") || detail_str.contains("capture") {
            ProcessSpawnError::PipeError { detail: detail_str }
        } else {
            ProcessSpawnError::GenericError { detail: detail_str }
        }
    }

    pub(super) fn spawn(label: &str, error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::NotFound {
            ProcessSpawnError::BinaryNotFound {
                command: label.to_string(),
            }
        } else {
            ProcessSpawnError::SpawnFailed {
                command: label.to_string(),
                kind: error.kind(),
                detail: error.to_string(),
            }
        }
    }

    pub(super) fn fatal(detail: impl Into<String>) -> Self {
        ProcessSpawnError::FatalContainment {
            detail: detail.into(),
        }
    }

    pub(super) fn is_fatal(&self) -> bool {
        matches!(self, ProcessSpawnError::FatalContainment { .. })
    }
}

impl fmt::Display for ProcessSpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProcessSpawnError::BinaryNotFound { command } => {
                write!(f, "spawn {command}: binary not found")
            }
            ProcessSpawnError::ExecutionTimeout { command, timeout } => write!(
                f,
                "{command} timed out after {} ms; process group killed and direct child reaped",
                timeout.as_millis()
            ),
            ProcessSpawnError::NonZeroExit {
                command,
                exit_code,
                stderr,
            } => {
                if stderr.is_empty() {
                    write!(f, "{command} exited with {exit_code}")
                } else {
                    write!(f, "{command} exited with {exit_code}: {stderr}")
                }
            }
            ProcessSpawnError::SpawnFailed {
                command,
                kind,
                detail,
            } => write!(f, "spawn {command} ({kind}): {detail}"),
            ProcessSpawnError::FatalContainment { detail } => {
                write!(f, "fatal containment selected: {detail}")
            }
            ProcessSpawnError::PipeError { detail } => write!(f, "{detail}"),
            ProcessSpawnError::GenericError { detail } => write!(f, "{detail}"),
        }
    }
}

impl std::error::Error for ProcessSpawnError {}

#[derive(Debug)]
pub struct BoundedOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}
