//! Wire types and canonical digests for `terraphim.rlm.managed-job/1`.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// The only managed-job wire contract accepted by this implementation.
pub const CONTRACT: &str = "terraphim.rlm.managed-job/1";
/// Worker job specification contract.
pub const WORKER_JOB_SPEC_CONTRACT: &str = "terraphim.rlm.worker-job-spec/1";
/// Evidence manifest contract.
pub const EVIDENCE_MANIFEST_CONTRACT: &str = "terraphim.rlm.evidence-manifest/1";
/// No-spawn terminal evidence contract.
pub const NO_SPAWN_TERMINAL_CONTRACT: &str = "terraphim.rlm.no-spawn-terminal/1";

/// Append an unambiguous field to a canonical digest.
pub fn digest_field(hasher: &mut Sha256, name: &str, value: &[u8]) {
    hasher.update((name.len() as u64).to_be_bytes());
    hasher.update(name.as_bytes());
    hasher.update((value.len() as u64).to_be_bytes());
    hasher.update(value);
}

/// Bound host identity: the length-delimited digest of the pinned observed worker
/// identity (hostname, user, uid as a big-endian u64, worker id).
#[must_use]
pub fn host_identity_sha256(hostname: &str, user: &str, uid: u32, worker_id: &str) -> String {
    let mut h = Sha256::new();
    digest_field(&mut h, "hostname", hostname.as_bytes());
    digest_field(&mut h, "user", user.as_bytes());
    digest_field(&mut h, "uid", &u64::from(uid).to_be_bytes());
    digest_field(&mut h, "worker_id", worker_id.as_bytes());
    format!("{:x}", h.finalize())
}

/// Compute a lower-case SHA-256 string.
#[must_use]
pub fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// A declared worker output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputDeclaration {
    pub name: String,
    pub relative_path: String,
    pub required_on_success: bool,
    pub max_bytes: u64,
}

/// Canonical, data-only job specification. It cannot select an executable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerJobSpec {
    pub contract: String,
    pub job_id: String,
    #[serde(default)]
    pub data: BTreeMap<String, String>,
    pub outputs: Vec<OutputDeclaration>,
    pub binding_sha256: String,
}

impl WorkerJobSpec {
    /// Digest the spec without relying on JSON object ordering.
    #[must_use]
    pub fn canonical_sha256(&self) -> String {
        let mut h = Sha256::new();
        digest_field(&mut h, "contract", self.contract.as_bytes());
        digest_field(&mut h, "job_id", self.job_id.as_bytes());
        for (key, value) in &self.data {
            digest_field(&mut h, "data_key", key.as_bytes());
            digest_field(&mut h, "data_value", value.as_bytes());
        }
        for output in &self.outputs {
            digest_field(&mut h, "output_name", output.name.as_bytes());
            digest_field(&mut h, "output_path", output.relative_path.as_bytes());
            digest_field(
                &mut h,
                "output_required",
                if output.required_on_success {
                    b"1"
                } else {
                    b"0"
                },
            );
            digest_field(&mut h, "output_max_bytes", &output.max_bytes.to_be_bytes());
        }
        // `binding_sha256` deliberately does not participate: the binding
        // contains this data-only digest, so hashing the binding back into the
        // spec would create an unsatisfiable circular dependency.
        format!("{:x}", h.finalize())
    }
}

/// All facts bound to one accepted run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindingInput {
    pub contract: String,
    pub acora_session_id: String,
    pub request_key: String,
    pub run_id: String,
    pub executor_id: String,
    pub host_identity_sha256: String,
    pub endpoint_revision: String,
    pub endpoint_sha256: String,
    pub remote_config_sha256: String,
    pub worker_contract: String,
    pub worker_revision: String,
    pub worker_sha256: String,
    pub source_revision: String,
    pub source_bytes: u64,
    pub source_sha256: String,
    pub job_spec_sha256: String,
    pub cancellation_grace_ms: u64,
    pub artifact_bytes_limit: u64,
}

impl BindingInput {
    /// Canonical length-delimited binding digest.
    #[must_use]
    pub fn canonical_sha256(&self) -> String {
        let mut h = Sha256::new();
        macro_rules! text {
            ($name:ident) => {
                digest_field(&mut h, stringify!($name), self.$name.as_bytes())
            };
        }
        text!(contract);
        text!(acora_session_id);
        text!(request_key);
        text!(run_id);
        text!(executor_id);
        text!(host_identity_sha256);
        text!(endpoint_revision);
        text!(endpoint_sha256);
        text!(remote_config_sha256);
        text!(worker_contract);
        text!(worker_revision);
        text!(worker_sha256);
        text!(source_revision);
        digest_field(&mut h, "source_bytes", &self.source_bytes.to_be_bytes());
        text!(source_sha256);
        text!(job_spec_sha256);
        digest_field(
            &mut h,
            "cancellation_grace_ms",
            &self.cancellation_grace_ms.to_be_bytes(),
        );
        digest_field(
            &mut h,
            "artifact_bytes_limit",
            &self.artifact_bytes_limit.to_be_bytes(),
        );
        format!("{:x}", h.finalize())
    }
}

/// Authoritative internal states, including uncertainty and delivery states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedJobState {
    Allocated,
    Rejected,
    AcceptanceUnknown,
    Accepted,
    Spawning,
    Running,
    Cancelling,
    CompletionUnknown,
    CancellationUnknown,
    DescendantsSurvived,
    SpawnRefused,
    SpawnFailed,
    CancelledBeforeSpawn,
    Cancelled,
    RemoteCompleted,
    Collecting,
    CollectingCancelled,
    CollectingNotStarted,
    Completed,
    CancelledDelivered,
    SpawnRefusalDelivered,
    SpawnFailureDelivered,
    DeliveryFailed,
}

/// Outcome is deliberately independent from state and booleans.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedOutcome {
    Unknown,
    Passed,
    Failed,
    Cancelled,
    SpawnRefused,
    SpawnFailed,
}

/// Stable public projection used by adapters. Every state maps explicitly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicProjection {
    pub state: ManagedJobState,
    pub accepted: bool,
    pub completed: bool,
    pub delivered: bool,
    pub outcome: ManagedOutcome,
}

impl ManagedJobState {
    /// Map every state without deriving booleans from its spelling.
    #[must_use]
    pub fn public_projection(self, anchored: Option<ManagedOutcome>) -> PublicProjection {
        use ManagedJobState as S;
        use ManagedOutcome as O;
        let (accepted, completed, delivered, outcome) = match self {
            S::Allocated | S::Rejected | S::AcceptanceUnknown => (false, false, false, O::Unknown),
            S::Accepted
            | S::Spawning
            | S::Running
            | S::Cancelling
            | S::CompletionUnknown
            | S::CancellationUnknown
            | S::DescendantsSurvived => (true, false, false, O::Unknown),
            S::SpawnRefused | S::CollectingNotStarted if anchored == Some(O::SpawnRefused) => {
                (true, false, false, O::SpawnRefused)
            }
            S::SpawnFailed | S::CollectingNotStarted if anchored == Some(O::SpawnFailed) => {
                (true, false, false, O::SpawnFailed)
            }
            S::CancelledBeforeSpawn | S::Cancelled | S::CollectingCancelled => {
                (true, false, false, O::Cancelled)
            }
            S::RemoteCompleted | S::Collecting => {
                (true, true, false, anchored.unwrap_or(O::Unknown))
            }
            S::Completed => (true, true, true, anchored.unwrap_or(O::Unknown)),
            S::CancelledDelivered => (true, false, true, O::Cancelled),
            S::SpawnRefusalDelivered => (true, false, true, O::SpawnRefused),
            S::SpawnFailureDelivered => (true, false, true, O::SpawnFailed),
            S::DeliveryFailed => (
                true,
                anchored.is_some_and(|o| matches!(o, O::Passed | O::Failed)),
                false,
                O::Unknown,
            ),
            // A collecting no-spawn record without an anchored subtype is uncertain.
            S::SpawnRefused => (true, false, false, O::SpawnRefused),
            S::SpawnFailed => (true, false, false, O::SpawnFailed),
            S::CollectingNotStarted => (true, false, false, O::Unknown),
        };
        PublicProjection {
            state: self,
            accepted,
            completed,
            delivered,
            outcome,
        }
    }
}

/// Exact wait result; absent for every no-spawn state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitResult {
    pub exit_code: Option<i32>,
    pub terminating_signal: Option<i32>,
    pub core_dumped: bool,
}

/// One evidence file entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceEntry {
    pub name: String,
    pub presence: String,
    pub bytes: u64,
    pub sha256: String,
    pub truncated: bool,
}

/// Supervisor-authored manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceManifest {
    pub contract: String,
    pub binding_sha256: String,
    pub worker_sha256: String,
    pub job_spec_sha256: String,
    pub wait_result: Option<WaitResult>,
    pub entries: Vec<EvidenceEntry>,
}

impl EvidenceManifest {
    /// Canonical manifest bytes used for the completion anchor.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        fn append(out: &mut Vec<u8>, name: &str, bytes: &[u8]) {
            out.extend_from_slice(&(name.len() as u64).to_be_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
            out.extend_from_slice(bytes);
        }
        append(&mut out, "contract", self.contract.as_bytes());
        append(&mut out, "binding_sha256", self.binding_sha256.as_bytes());
        append(&mut out, "worker_sha256", self.worker_sha256.as_bytes());
        append(&mut out, "job_spec_sha256", self.job_spec_sha256.as_bytes());
        append(
            &mut out,
            "wait_result",
            serde_json::to_vec(&self.wait_result)
                .expect("serializing wait result cannot fail")
                .as_slice(),
        );
        for entry in &self.entries {
            append(&mut out, "entry_name", entry.name.as_bytes());
            append(&mut out, "entry_presence", entry.presence.as_bytes());
            append(&mut out, "entry_bytes", &entry.bytes.to_be_bytes());
            append(&mut out, "entry_sha256", entry.sha256.as_bytes());
            append(
                &mut out,
                "entry_truncated",
                if entry.truncated { b"1" } else { b"0" },
            );
        }
        out
    }

    #[must_use]
    pub fn canonical_sha256(&self) -> String {
        sha256(&self.canonical_bytes())
    }
}

/// Supervisor-authored terminal object.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Completion {
    pub contract: String,
    pub run_id: String,
    pub request_key: String,
    pub binding_sha256: String,
    pub worker_started: bool,
    pub worker_pid: Option<u32>,
    pub worker_pgid: Option<i32>,
    pub worker_sha256: String,
    pub job_spec_sha256: String,
    pub wait_result: Option<WaitResult>,
    pub state: ManagedJobState,
    pub outcome: ManagedOutcome,
    pub manifest_sha256: String,
}

/// Supervisor-authored terminal object for a run where no worker image was established.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoSpawnTerminal {
    pub contract: String,
    pub run_id: String,
    pub request_key: String,
    pub binding_sha256: String,
    pub accepted_receipt_sha256: String,
    pub worker_started: bool,
    pub worker_pid: Option<u32>,
    pub worker_pgid: Option<i32>,
    pub wait_result: Option<WaitResult>,
    pub expected_worker_sha256: String,
    pub observed_worker_sha256: Option<String>,
    pub job_spec_sha256: String,
    pub spawn_attempted: bool,
    pub state: ManagedJobState,
    pub outcome: ManagedOutcome,
    pub reason_code: String,
    pub supervisor_pid: u32,
    pub decision_log_sha256: String,
    pub manifest_sha256: String,
}

/// Submit header followed by exactly `source_bytes` raw archive bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitRequest {
    pub contract: String,
    pub binding: BindingInput,
    pub binding_sha256: String,
    pub job_spec: WorkerJobSpec,
}

/// Run lookup request used by status, cancel, and collect.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRequest {
    pub contract: String,
    pub run_id: String,
    pub request_key: String,
    pub binding_sha256: String,
    pub nonce: Option<String>,
}

/// Observed endpoint identity returned on every route qualification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedIdentity {
    pub contract: String,
    pub hostname: String,
    pub user: String,
    pub uid: u32,
    pub worker_id: String,
    pub executor_id: String,
    pub endpoint_revision: String,
    pub endpoint_sha256: String,
    pub remote_config_sha256: String,
    pub worker_revision: String,
    pub worker_sha256: String,
}

/// Common bounded response frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedResponse {
    pub contract: String,
    pub run_id: String,
    pub request_key: String,
    pub binding_sha256: String,
    pub projection: PublicProjection,
    pub supervisor_pid: Option<u32>,
    pub worker_pid: Option<u32>,
    pub worker_pgid: Option<i32>,
    pub completion_sha256: Option<String>,
    pub terminal_sha256: Option<String>,
    pub manifest_sha256: Option<String>,
    pub diagnostic: Option<String>,
}
