//! Fixed remote endpoint dispatcher. It has no arbitrary execution operation.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use ulid::Ulid;

use super::archive::{
    deterministic_tar, extract_source_archive, verify_evidence_directory,
    verify_no_spawn_evidence_directory,
};
use super::config::{RemoteManagedConfig, sha256_file, validate_run_id};
use super::owned_dir::OwnedDir;
use super::protocol::{
    CONTRACT, ManagedIdentity, ManagedJobState, ManagedResponse, RunRequest, SubmitRequest,
    host_identity_sha256,
};
use super::state::{RunLedger, RunRecord};
use super::supervisor::{process_identity_live, run_supervisor};
use crate::error::{RlmError, RlmResult};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionHeader {
    pub response: ManagedResponse,
    pub archive_bytes: u64,
    pub archive_sha256: String,
}

pub fn dispatch(config_path: &Path, operation: &str) -> RlmResult<()> {
    match operation {
        "identity" => write_json(&identity(config_path)?),
        "submit" => submit(config_path),
        "status" => status(config_path),
        "cancel" => cancel(config_path),
        "collect" => collect(config_path),
        "supervise" => Err(protocol("supervise is internal and requires a run id")),
        _ => Err(protocol("unsupported operation")),
    }
}

pub fn supervise(config_path: &Path, run_id: &str) -> RlmResult<()> {
    validate_run_id(run_id)?;
    run_supervisor(config_path, run_id)
}

/// The host facts this endpoint observes; `identity` reports them and admission binds them.
fn observed_host() -> (String, String, u32) {
    (
        hostname(),
        std::env::var("USER").unwrap_or_default(),
        unsafe { libc::geteuid() },
    )
}

pub fn identity(config_path: &Path) -> RlmResult<ManagedIdentity> {
    let (config, config_sha256) = RemoteManagedConfig::load(config_path)?;
    let endpoint_sha256 = sha256_file(&config.endpoint)?;
    let worker_sha256 = sha256_file(&config.worker)?;
    let (hostname, user, uid) = observed_host();
    Ok(ManagedIdentity {
        contract: CONTRACT.into(),
        hostname,
        user,
        uid,
        worker_id: config.worker_id,
        executor_id: config.executor_id,
        endpoint_revision: config.endpoint_revision,
        endpoint_sha256,
        remote_config_sha256: config_sha256,
        worker_revision: config.worker_revision,
        worker_sha256,
    })
}

fn submit(config_path: &Path) -> RlmResult<()> {
    let (config, config_sha256) = RemoteManagedConfig::load(config_path)?;
    let mut reader = BufReader::new(std::io::stdin().lock());
    let mut header = String::new();
    let count = reader.read_line(&mut header).map_err(io_error)?;
    if count == 0 || header.len() > 1024 * 1024 {
        return Err(protocol("invalid submit header"));
    }
    let request: SubmitRequest =
        serde_json::from_str(header.trim_end()).map_err(|e| protocol(e.to_string()))?;
    validate_submit(&config, &config_sha256, &request)?;
    let mut source = vec![
        0;
        usize::try_from(request.binding.source_bytes)
            .map_err(|_| protocol("source too large"))?
    ];
    reader.read_exact(&mut source).map_err(io_error)?;
    let mut trailing = [0_u8; 1];
    if reader.read(&mut trailing).map_err(io_error)? != 0 {
        return Err(protocol("trailing submit bytes"));
    }

    let ledger = RunLedger::new(config.runs_root.clone());
    if let Ok(existing) = ledger.load(&request.binding.run_id) {
        if existing.request_key != request.binding.request_key
            || existing.binding_sha256 != request.binding_sha256
        {
            return Err(RlmError::ManagedRunConflict {
                run_id: request.binding.run_id,
            });
        }
        return write_json(&response(&existing, None));
    }
    let nonce = Ulid::new().to_string();
    let mut record = RunRecord {
        contract: CONTRACT.into(),
        run_id: request.binding.run_id.clone(),
        request_key: request.binding.request_key.clone(),
        binding_sha256: request.binding_sha256.clone(),
        job_spec_sha256: request.binding.job_spec_sha256.clone(),
        state: ManagedJobState::Allocated,
        anchored_outcome: None,
        supervisor: None,
        control_nonce: nonce,
        accepted_receipt_sha256: None,
        worker_pid: None,
        worker_pgid: None,
        cancellation_requested: false,
        worker_started: false,
        completion_sha256: None,
        terminal_sha256: None,
        manifest_sha256: None,
        diagnostic: None,
        source_identity: None,
    };
    let run_dir_owned = ledger.create(&record)?;
    let run_dir = run_dir_owned.path().to_path_buf();
    let source_dir = config.source_root.join(&record.run_id);
    // Every directory this submission creates is held as an ownership token and removed
    // only through it, so a path this submission did not create is refused and never
    // adopted, modified or removed, whichever branch fails.
    let source_owned = match OwnedDir::create_exclusive(&source_dir) {
        Ok(owned) => owned,
        Err(error) => {
            let _ = run_dir_owned.remove("run", &record.run_id);
            return Err(protocol(format!(
                "source directory for run is not exclusively owned: {error}"
            )));
        }
    };
    record.source_identity = Some(source_owned.identity());
    if let Err(error) = ledger.store(&record) {
        let _ = run_dir_owned.remove("run", &record.run_id);
        let _ = source_owned.remove("source", &record.run_id);
        return Err(error);
    }
    if let Err(error) = extract_source_archive(
        &source,
        request.binding.source_bytes,
        &request.binding.source_sha256,
        &source_dir,
        config.max_source_bytes,
    ) {
        let _ = run_dir_owned.remove("run", &record.run_id);
        let _ = source_owned.remove("source", &record.run_id);
        return Err(error);
    }
    fs::write(
        run_dir.join("job-spec.json"),
        serde_json::to_vec(&request.job_spec).map_err(|e| protocol(e.to_string()))?,
    )
    .map_err(io_error)?;

    let executable = std::env::current_exe().map_err(io_error)?;
    let child = Command::new(executable)
        .arg("--config")
        .arg(config_path)
        .arg("supervise")
        .arg(&record.run_id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(io_error)?;
    drop(child);
    let ready_path = run_dir.join("supervisor.ready");
    let ready_deadline = Instant::now() + Duration::from_secs(5);
    while !ready_path.exists() && Instant::now() < ready_deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if !ready_path.exists() {
        return Err(protocol(format!(
            "supervisor readiness marker was not published at {}",
            ready_path.display()
        )));
    }
    let accepted_path = run_dir.join("accepted.json");
    let accepted_bytes = fs::read(&accepted_path).map_err(|error| {
        protocol(format!(
            "failed to read accepted receipt at {}: {error}",
            accepted_path.display()
        ))
    })?;
    let accepted: ManagedResponse =
        serde_json::from_slice(&accepted_bytes).map_err(|e| protocol(e.to_string()))?;
    if accepted.run_id != record.run_id
        || accepted.request_key != record.request_key
        || accepted.binding_sha256 != record.binding_sha256
        || accepted.projection.state != ManagedJobState::Accepted
    {
        return Err(protocol("invalid persisted accepted receipt"));
    }
    super::archive::atomic_write(&run_dir.join("acceptance.released"), b"released")?;
    write_bytes(&accepted_bytes)
}

fn validate_submit(
    config: &RemoteManagedConfig,
    config_sha256: &str,
    request: &SubmitRequest,
) -> RlmResult<()> {
    validate_run_id(&request.binding.run_id)?;
    if request.contract != CONTRACT
        || request.binding.contract != CONTRACT
        || request.job_spec.contract != super::protocol::WORKER_JOB_SPEC_CONTRACT
    {
        return Err(protocol("contract mismatch"));
    }
    if request.binding.canonical_sha256() != request.binding_sha256 {
        return Err(protocol("binding digest mismatch"));
    }
    if request.binding.executor_id != config.executor_id
        || request.binding.worker_sha256 != config.worker_sha256
        || request.binding.worker_revision != config.worker_revision
        || request.binding.worker_contract != config.worker_contract
        || request.binding.endpoint_sha256 != config.endpoint_sha256
        || request.binding.endpoint_revision != config.endpoint_revision
        || request.binding.remote_config_sha256 != config_sha256
    {
        return Err(protocol("configured identity/digest mismatch"));
    }
    let (hostname, user, uid) = observed_host();
    if request.binding.host_identity_sha256
        != host_identity_sha256(&hostname, &user, uid, &config.worker_id)
    {
        return Err(protocol("host identity mismatch"));
    }
    if request.binding.source_bytes > config.max_source_bytes {
        return Err(protocol("configured byte limit exceeded"));
    }
    // The binding records the controls this endpoint enforces. Runtime uses the protected
    // configuration, so a bound value that differs from it would misdescribe the job.
    if request.binding.cancellation_grace_ms != config.cancellation_grace_ms
        || request.binding.artifact_bytes_limit != config.max_artifact_bytes
    {
        return Err(protocol(
            "binding control differs from the protected configuration",
        ));
    }
    if request.job_spec.binding_sha256 != request.binding_sha256
        || request.job_spec.canonical_sha256() != request.binding.job_spec_sha256
    {
        return Err(protocol("job spec binding mismatch"));
    }
    let allowed = config
        .allowed_jobs
        .get(&request.job_spec.job_id)
        .ok_or_else(|| protocol("job id not allowed"))?;
    allowed
        .admits(&request.job_spec.outputs, &request.job_spec.data)
        .map_err(protocol)
}

fn read_run_request() -> RlmResult<RunRequest> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    let request: RunRequest =
        serde_json::from_slice(&bytes).map_err(|e| protocol(e.to_string()))?;
    if request.contract != CONTRACT {
        return Err(protocol("contract mismatch"));
    }
    Ok(request)
}
fn checked_record(
    config: &RemoteManagedConfig,
    request: &RunRequest,
) -> RlmResult<(RunLedger, RunRecord)> {
    validate_run_id(&request.run_id)?;
    let ledger = RunLedger::new(config.runs_root.clone());
    let record = ledger.load(&request.run_id)?;
    if record.request_key != request.request_key || record.binding_sha256 != request.binding_sha256
    {
        return Err(protocol("run binding mismatch"));
    }
    Ok((ledger, record))
}
fn status(config_path: &Path) -> RlmResult<()> {
    let (config, _) = RemoteManagedConfig::load(config_path)?;
    let request = read_run_request()?;
    let (ledger, record) = checked_record(&config, &request)?;
    if !is_live_state(record.state) || prove_liveness(&ledger, &record)? {
        return write_json(&response(&record, None));
    }
    // The challenge failed. The supervisor may have stored a terminal record and exited
    // after this record was loaded, so the durable record is re-read before anything is
    // reported. A published terminal or anchored state is the truth, not an unknown.
    let latest = ledger.load(&record.run_id)?;
    if latest.request_key != record.request_key || latest.binding_sha256 != record.binding_sha256 {
        return Err(protocol("run binding mismatch"));
    }
    if !is_live_state(latest.state) {
        return write_json(&response(&latest, None));
    }
    // Still live on disk: a live state may be reported only after a fresh proof against
    // the latest record. A dead supervisor, reused PID or timeout is unknown.
    if prove_liveness(&ledger, &latest)? {
        return write_json(&response(&latest, None));
    }
    let cancellation_begun = latest.cancellation_requested
        || latest.state == ManagedJobState::Cancelling
        || ledger.cancel_requested(&latest.run_id);
    let state = if cancellation_begun {
        ManagedJobState::CancellationUnknown
    } else {
        ManagedJobState::CompletionUnknown
    };
    write_json(&response(&latest, Some(state)))
}

fn is_live_state(state: ManagedJobState) -> bool {
    matches!(
        state,
        ManagedJobState::Accepted
            | ManagedJobState::Spawning
            | ManagedJobState::Running
            | ManagedJobState::Cancelling
    )
}
fn cancel(config_path: &Path) -> RlmResult<()> {
    let (config, _) = RemoteManagedConfig::load(config_path)?;
    let request = read_run_request()?;
    let (ledger, record) = checked_record(&config, &request)?;
    let nonce = request
        .nonce
        .as_deref()
        .ok_or_else(|| protocol("cancel nonce required"))?;
    // The durable cancel request file is the signal. The endpoint never rewrites the run
    // record: storing the copy loaded above could overwrite a newer supervisor record
    // (for example a published terminal state) with a stale live one.
    ledger.write_cancel(&record.run_id, nonce, &record.binding_sha256)?;
    let deadline = Instant::now() + Duration::from_millis(config.cancellation_grace_ms + 3000);
    while Instant::now() < deadline {
        let current = ledger.load(&record.run_id)?;
        if matches!(
            current.state,
            ManagedJobState::Cancelled
                | ManagedJobState::CancelledBeforeSpawn
                | ManagedJobState::SpawnRefused
                | ManagedJobState::SpawnFailed
                | ManagedJobState::RemoteCompleted
                | ManagedJobState::DescendantsSurvived
        ) {
            return write_json(&response(&current, None));
        }
        thread::sleep(Duration::from_millis(20));
    }
    write_json(&response(
        &record,
        Some(ManagedJobState::CancellationUnknown),
    ))
}
fn collect(config_path: &Path) -> RlmResult<()> {
    let (config, _) = RemoteManagedConfig::load(config_path)?;
    let request = read_run_request()?;
    let (ledger, mut record) = checked_record(&config, &request)?;
    // Collection is idempotent. The delivered state is stored before the archive reaches
    // the transport, so a lost or unverifiable response must be retryable: a delivered run
    // re-serves the same deterministic archive after re-verifying it against its anchors.
    let already_delivered = matches!(
        record.state,
        ManagedJobState::Completed
            | ManagedJobState::CancelledDelivered
            | ManagedJobState::SpawnRefusalDelivered
            | ManagedJobState::SpawnFailureDelivered
    );
    if !already_delivered
        && !matches!(
            record.state,
            ManagedJobState::RemoteCompleted
                | ManagedJobState::Cancelled
                | ManagedJobState::CancelledBeforeSpawn
                | ManagedJobState::SpawnRefused
                | ManagedJobState::SpawnFailed
        )
    {
        return Err(protocol("run is not collectible"));
    }
    let evidence = config.evidence_root.join(&record.run_id);
    let verified_manifest = if let Some(anchor) = record.completion_sha256.as_deref() {
        verify_evidence_directory(
            &evidence,
            anchor,
            &record.binding_sha256,
            config.max_artifact_bytes,
        )
        .map(|(_, manifest)| manifest)
    } else if let Some(anchor) = record.terminal_sha256.as_deref() {
        verify_no_spawn_evidence_directory(
            &evidence,
            anchor,
            &record.binding_sha256,
            config.max_artifact_bytes,
        )
        .map(|(_, manifest)| manifest)
    } else {
        Err(protocol("missing terminal anchor"))
    };
    let manifest = match verified_manifest {
        Ok(manifest) => manifest,
        // A delivered record is not rewritten: delivered -> delivery_failed is not a
        // permitted transition. The retry fails without serving unverified bytes.
        Err(error) if already_delivered => {
            return Err(protocol(format!(
                "delivered evidence no longer verifies against its anchors: {error}"
            )));
        }
        Err(error) => {
            record.state = ManagedJobState::DeliveryFailed;
            record.diagnostic = Some(error.to_string());
            ledger.store(&record)?;
            return write_json(&response(&record, None));
        }
    };
    let mut names = vec![
        "manifest.json".into(),
        "stdout.log".into(),
        "stderr.log".into(),
    ];
    if record.completion_sha256.is_some() {
        names.push("completion.json".into());
    } else {
        names.push("terminal.json".into());
    }
    names.extend(
        manifest
            .entries
            .iter()
            .filter(|e| e.presence == "present")
            .map(|e| e.name.clone()),
    );
    let archive = deterministic_tar(&evidence, &names, config.max_artifact_bytes)?;
    if !already_delivered {
        record.state = match record.state {
            ManagedJobState::RemoteCompleted => ManagedJobState::Completed,
            ManagedJobState::Cancelled | ManagedJobState::CancelledBeforeSpawn => {
                ManagedJobState::CancelledDelivered
            }
            ManagedJobState::SpawnRefused => ManagedJobState::SpawnRefusalDelivered,
            ManagedJobState::SpawnFailed => ManagedJobState::SpawnFailureDelivered,
            other => other,
        };
        ledger.store(&record)?;
    }
    let header = CollectionHeader {
        response: response(&record, None),
        archive_bytes: archive.len() as u64,
        archive_sha256: super::protocol::sha256(&archive),
    };
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, &header).map_err(|e| protocol(e.to_string()))?;
    stdout.write_all(b"\n").map_err(io_error)?;
    stdout.write_all(&archive).map_err(io_error)?;
    stdout.flush().map_err(io_error)
}

fn prove_liveness(ledger: &RunLedger, record: &RunRecord) -> RlmResult<bool> {
    let Some(identity) = &record.supervisor else {
        return Ok(false);
    };
    if !process_identity_live(identity) {
        return Ok(false);
    }
    let challenge = Ulid::new().to_string();
    let control = ledger.run_dir(&record.run_id).join("control");
    fs::create_dir_all(&control).map_err(io_error)?;
    fs::write(
        control.join(format!("challenge-{challenge}.json")),
        record.control_nonce.as_bytes(),
    )
    .map_err(io_error)?;
    let pong = control.join(format!("pong-{challenge}.json"));
    let deadline = Instant::now() + Duration::from_secs(1);
    while !pong.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let result = fs::read(&pong).is_ok_and(|b| b == record.control_nonce.as_bytes());
    let _ = fs::remove_file(pong);
    Ok(result)
}
fn response(record: &RunRecord, override_state: Option<ManagedJobState>) -> ManagedResponse {
    let state = override_state.unwrap_or(record.state);
    ManagedResponse {
        contract: CONTRACT.into(),
        run_id: record.run_id.clone(),
        request_key: record.request_key.clone(),
        binding_sha256: record.binding_sha256.clone(),
        projection: state.public_projection(record.anchored_outcome),
        supervisor_pid: record.supervisor.as_ref().map(|p| p.pid),
        worker_pid: record.worker_pid,
        worker_pgid: record.worker_pgid,
        completion_sha256: record.completion_sha256.clone(),
        terminal_sha256: record.terminal_sha256.clone(),
        manifest_sha256: record.manifest_sha256.clone(),
        diagnostic: record.diagnostic.clone(),
    }
}
fn write_bytes(bytes: &[u8]) -> RlmResult<()> {
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(bytes).map_err(io_error)?;
    stdout.flush().map_err(io_error)
}

fn write_json<T: Serialize>(value: &T) -> RlmResult<()> {
    serde_json::to_writer(std::io::stdout().lock(), value).map_err(|e| protocol(e.to_string()))
}
fn hostname() -> String {
    let mut buf = [0_i8; 256];
    if unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len()) } == 0 {
        let bytes: Vec<u8> = buf
            .iter()
            .take_while(|b| **b != 0)
            .map(|b| *b as u8)
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        String::new()
    }
}
fn protocol(message: impl Into<String>) -> RlmError {
    RlmError::ManagedProtocol {
        message: message.into(),
    }
}
fn io_error(error: std::io::Error) -> RlmError {
    protocol(error.to_string())
}
