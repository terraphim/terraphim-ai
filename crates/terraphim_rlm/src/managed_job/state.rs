//! Atomic live-host run ledger and state reconciliation invariants.

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use super::owned_dir::OwnedDir;
use super::protocol::{ManagedJobState, ManagedOutcome};
use crate::error::{RlmError, RlmResult};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessIdentity {
    pub pid: u32,
    /// Platform process start identity (Linux `/proc` start ticks, or a test nonce).
    pub start_identity: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRecord {
    pub contract: String,
    pub run_id: String,
    pub request_key: String,
    pub binding_sha256: String,
    /// Canonical digest anchored by the accepted binding.
    pub job_spec_sha256: String,
    pub state: ManagedJobState,
    pub anchored_outcome: Option<ManagedOutcome>,
    pub supervisor: Option<ProcessIdentity>,
    pub control_nonce: String,
    /// SHA-256 of the exact immutable accepted response persisted before spawn.
    pub accepted_receipt_sha256: Option<String>,
    pub worker_pid: Option<u32>,
    pub worker_pgid: Option<i32>,
    pub cancellation_requested: bool,
    pub worker_started: bool,
    pub completion_sha256: Option<String>,
    pub terminal_sha256: Option<String>,
    pub manifest_sha256: Option<String>,
    pub diagnostic: Option<String>,
    /// Device and inode of the source directory the endpoint created exclusively for
    /// this run; the supervisor removes only a directory with exactly this identity.
    #[serde(default)]
    pub source_identity: Option<DirIdentity>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirIdentity {
    pub dev: u64,
    pub ino: u64,
}

impl RunRecord {
    pub fn transition(&mut self, next: ManagedJobState) -> RlmResult<()> {
        if !allowed_transition(self.state, next) {
            return Err(RlmError::ManagedState {
                from: format!("{:?}", self.state),
                to: format!("{:?}", next),
            });
        }
        self.state = next;
        Ok(())
    }
}

/// Closed transition relation. Unknown states reconcile only from stronger proof.
#[must_use]
pub fn allowed_transition(from: ManagedJobState, to: ManagedJobState) -> bool {
    use ManagedJobState as S;
    if from == to {
        return true;
    }
    matches!(
        (from, to),
        (S::Allocated, S::Rejected | S::AcceptanceUnknown | S::Accepted)
        | (S::AcceptanceUnknown, S::Accepted | S::Rejected)
        | (S::Accepted, S::CancelledBeforeSpawn | S::Spawning | S::CompletionUnknown | S::CancellationUnknown)
        | (S::Spawning, S::SpawnRefused | S::SpawnFailed | S::CancelledBeforeSpawn | S::CompletionUnknown | S::CancellationUnknown | S::Cancelling | S::Running)
        // Explicit design-gate note: spawning may become cancellation_unknown.
        | (S::Running, S::Cancelling | S::RemoteCompleted | S::CompletionUnknown | S::DescendantsSurvived)
        | (S::Cancelling, S::Cancelled | S::CancellationUnknown | S::DescendantsSurvived)
        | (S::CompletionUnknown, S::Spawning | S::Running | S::Cancelling | S::SpawnRefused | S::SpawnFailed | S::CancelledBeforeSpawn | S::RemoteCompleted | S::DescendantsSurvived)
        | (S::CancellationUnknown, S::Spawning | S::Cancelling | S::SpawnRefused | S::SpawnFailed | S::CancelledBeforeSpawn | S::Cancelled | S::RemoteCompleted | S::DescendantsSurvived)
        | (S::DescendantsSurvived, S::Cancelling | S::Cancelled | S::RemoteCompleted)
        | (S::RemoteCompleted, S::Collecting)
        | (S::Cancelled | S::CancelledBeforeSpawn, S::CollectingCancelled)
        | (S::SpawnRefused | S::SpawnFailed, S::CollectingNotStarted)
        | (S::Collecting, S::Completed | S::DeliveryFailed)
        | (S::CollectingCancelled, S::CancelledDelivered | S::DeliveryFailed)
        | (S::CollectingNotStarted, S::SpawnRefusalDelivered | S::SpawnFailureDelivered | S::DeliveryFailed)
    )
}

#[derive(Clone, Debug)]
pub struct RunLedger {
    root: PathBuf,
}

impl RunLedger {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
    pub fn run_dir(&self, run_id: &str) -> PathBuf {
        self.root.join(run_id)
    }
    pub fn create(&self, record: &RunRecord) -> RlmResult<OwnedDir> {
        let dir = self.run_dir(&record.run_id);
        fs::create_dir_all(&self.root).map_err(io_error)?;
        let owned = OwnedDir::create_exclusive(&dir).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                RlmError::ManagedRunConflict {
                    run_id: record.run_id.clone(),
                }
            } else {
                io_error(e)
            }
        })?;
        self.store(record)?;
        Ok(owned)
    }
    pub fn load(&self, run_id: &str) -> RlmResult<RunRecord> {
        let bytes = fs::read(self.run_dir(run_id).join("record.json")).map_err(io_error)?;
        serde_json::from_slice(&bytes).map_err(|e| protocol(e.to_string()))
    }
    pub fn store(&self, record: &RunRecord) -> RlmResult<()> {
        let dir = self.run_dir(&record.run_id);
        let temp = dir.join(format!(".record.{}.tmp", std::process::id()));
        let final_path = dir.join("record.json");
        let bytes = serde_json::to_vec(record).map_err(|e| protocol(e.to_string()))?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(io_error)?;
        file.write_all(&bytes).map_err(io_error)?;
        file.sync_all().map_err(io_error)?;
        fs::rename(&temp, &final_path).map_err(io_error)?;
        sync_dir(&dir)?;
        Ok(())
    }
    /// True when any nonce-bearing cancel request has been written for this run.
    pub fn cancel_requested(&self, run_id: &str) -> bool {
        fs::read_dir(self.run_dir(run_id).join("control")).is_ok_and(|mut entries| {
            entries.any(|entry| {
                entry.is_ok_and(|entry| entry.file_name().to_string_lossy().starts_with("cancel-"))
            })
        })
    }
    pub fn write_cancel(&self, run_id: &str, nonce: &str, binding: &str) -> RlmResult<()> {
        let dir = self.run_dir(run_id).join("control");
        fs::create_dir_all(&dir).map_err(io_error)?;
        let body = serde_json::to_vec(&(nonce, binding)).map_err(|e| protocol(e.to_string()))?;
        let path = dir.join(format!("cancel-{nonce}.json"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(io_error)?;
        file.write_all(&body).map_err(io_error)?;
        file.sync_all().map_err(io_error)
    }
}

pub fn sync_dir(path: &Path) -> RlmResult<()> {
    fs::File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(io_error)
}
fn protocol(message: impl Into<String>) -> RlmError {
    RlmError::ManagedProtocol {
        message: message.into(),
    }
}
fn io_error(error: std::io::Error) -> RlmError {
    protocol(error.to_string())
}
