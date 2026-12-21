//! Detached run supervisor. It is the sole worker process-group owner and reaper.

use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::ExitStatus;
use std::thread;
use std::time::{Duration, Instant};

use super::archive::atomic_write;
use super::config::{RemoteManagedConfig, validate_run_id, verify_protected_file};
use super::owned_dir::OwnedDir;
use super::protocol::{
    Completion, EVIDENCE_MANIFEST_CONTRACT, EvidenceEntry, EvidenceManifest, ManagedJobState,
    ManagedOutcome, ManagedResponse, NO_SPAWN_TERMINAL_CONTRACT, NoSpawnTerminal,
    WORKER_JOB_SPEC_CONTRACT, WaitResult, WorkerJobSpec, sha256,
};
use super::state::{ProcessIdentity, RunLedger, RunRecord};
use crate::error::{RlmError, RlmResult};

/// The kernel start time of `pid` from `/proc/<pid>/stat` (field 22), which with the
/// PID identifies one process instance.
#[cfg(target_os = "linux")]
pub fn process_start_identity(pid: u32) -> RlmResult<String> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).map_err(io_error)?;
    let end = text
        .rfind(')')
        .ok_or_else(|| protocol("invalid proc stat"))?;
    let fields: Vec<&str> = text[end + 2..].split_whitespace().collect();
    fields
        .get(19)
        .map(|s| (*s).to_string())
        .ok_or_else(|| protocol("missing proc start identity"))
}

/// Without procfs, `kill(pid, 0)` proves that the PID exists; the nonce challenge
/// supplies the second, run-specific liveness factor.
#[cfg(not(target_os = "linux"))]
pub fn process_start_identity(pid: u32) -> RlmResult<String> {
    if unsafe { libc::kill(pid as i32, 0) } != 0 {
        return Err(protocol("process is not live"));
    }
    Ok(format!("pid-{pid}"))
}

pub fn process_identity_live(identity: &ProcessIdentity) -> bool {
    process_start_identity(identity.pid).is_ok_and(|observed| observed == identity.start_identity)
}

pub fn run_supervisor(config_path: &Path, run_id: &str) -> RlmResult<()> {
    validate_run_id(run_id)?;
    let (config, _) = RemoteManagedConfig::load(config_path)?;
    let ledger = RunLedger::new(config.runs_root.clone());
    let mut record = ledger.load(run_id)?;
    let run_dir = ledger.run_dir(run_id);
    let spec_bytes = read_persisted_spec(&run_dir.join("job-spec.json"))?;
    let spec: WorkerJobSpec =
        serde_json::from_slice(&spec_bytes).map_err(|e| protocol(e.to_string()))?;

    record.supervisor = Some(ProcessIdentity {
        pid: std::process::id(),
        start_identity: process_start_identity(std::process::id())?,
    });
    record.state = ManagedJobState::Accepted;
    let accepted = ManagedResponse {
        contract: super::protocol::CONTRACT.into(),
        run_id: record.run_id.clone(),
        request_key: record.request_key.clone(),
        binding_sha256: record.binding_sha256.clone(),
        projection: ManagedJobState::Accepted.public_projection(None),
        supervisor_pid: record.supervisor.as_ref().map(|identity| identity.pid),
        worker_pid: None,
        worker_pgid: None,
        completion_sha256: None,
        terminal_sha256: None,
        manifest_sha256: None,
        diagnostic: None,
    };
    let accepted_bytes =
        serde_json::to_vec(&accepted).map_err(|error| protocol(error.to_string()))?;
    record.accepted_receipt_sha256 = Some(sha256(&accepted_bytes));
    ledger.store(&record)?;
    atomic_write(&run_dir.join("accepted.json"), &accepted_bytes)?;
    atomic_write(
        &run_dir.join("supervisor.ready"),
        record.control_nonce.as_bytes(),
    )?;

    // Acceptance is durable before spawn. Give the submit endpoint a bounded chance to
    // observe/release the receipt; if its transport dies, ownership still advances.
    let release_deadline = Instant::now() + Duration::from_secs(5);
    while !run_dir.join("acceptance.released").exists() && Instant::now() < release_deadline {
        service_challenges(&run_dir, &record.control_nonce)?;
        thread::sleep(Duration::from_millis(10));
    }

    if let Err(error) = supervise_inner(&config, &ledger, &mut record, &spec) {
        if let Ok(mut latest) = ledger.load(run_id)
            && !matches!(
                latest.state,
                ManagedJobState::RemoteCompleted
                    | ManagedJobState::Cancelled
                    | ManagedJobState::SpawnRefused
                    | ManagedJobState::SpawnFailed
                    | ManagedJobState::CancelledBeforeSpawn
            )
        {
            // The endpoint no longer records cancellation on the run record; the durable
            // cancel request file is the evidence that cancellation began.
            latest.state = if latest.cancellation_requested || ledger.cancel_requested(run_id) {
                ManagedJobState::CancellationUnknown
            } else {
                ManagedJobState::CompletionUnknown
            };
            latest.diagnostic = Some(error.to_string());
            let _ = ledger.store(&latest);
        }
        return Err(error);
    }
    Ok(())
}

fn supervise_inner(
    config: &RemoteManagedConfig,
    ledger: &RunLedger,
    record: &mut RunRecord,
    spec: &WorkerJobSpec,
) -> RlmResult<()> {
    let run_dir = ledger.run_dir(&record.run_id);
    let mut inputs = RunInputs {
        run_id: record.run_id.clone(),
        source: record.source_identity.map(|identity| {
            OwnedDir::from_recorded(&config.source_root.join(&record.run_id), identity)
        }),
        scratch: None,
    };
    record.transition(ManagedJobState::Spawning)?;
    ledger.store(record)?;

    // Test/operations barrier: existence pauses real validation/spawn but does not replace it.
    while run_dir.join("pre-spawn.block").exists() {
        service_challenges(&run_dir, &record.control_nonce)?;
        if cancel_requested(&run_dir) {
            record.cancellation_requested = true;
            return publish_no_spawn(
                config,
                ledger,
                record,
                &inputs,
                spec,
                NoSpawnStage::Fresh,
                ManagedJobState::CancelledBeforeSpawn,
                ManagedOutcome::Cancelled,
                "cancel_won_before_spawn",
                false,
                None,
            );
        }
        thread::sleep(Duration::from_millis(10));
    }
    if cancel_requested(&run_dir) {
        record.cancellation_requested = true;
        return publish_no_spawn(
            config,
            ledger,
            record,
            &inputs,
            spec,
            NoSpawnStage::Fresh,
            ManagedJobState::CancelledBeforeSpawn,
            ManagedOutcome::Cancelled,
            "cancel_won_before_spawn",
            false,
            None,
        );
    }

    let evidence_stage = run_dir.join("evidence-stage");
    if create_owned_dir(&evidence_stage).is_err() {
        // Never adopt or overwrite the colliding path. The refusal is still anchored
        // no-spawn evidence, published from a separate exclusively created stage.
        return publish_no_spawn(
            config,
            ledger,
            record,
            &inputs,
            spec,
            NoSpawnStage::Fresh,
            ManagedJobState::SpawnRefused,
            ManagedOutcome::SpawnRefused,
            "evidence_stage_exists",
            false,
            None,
        );
    }
    let worker_file = match open_verified_worker(config) {
        Ok(file) => file,
        Err(error) => {
            return publish_no_spawn(
                config,
                ledger,
                record,
                &inputs,
                spec,
                NoSpawnStage::Owned(&evidence_stage),
                ManagedJobState::SpawnRefused,
                ManagedOutcome::SpawnRefused,
                &format!("worker_identity:{error}"),
                false,
                None,
            );
        }
    };
    let observed_worker = sha256_reader(&worker_file)?;
    if observed_worker != config.worker_sha256 {
        return publish_no_spawn(
            config,
            ledger,
            record,
            &inputs,
            spec,
            NoSpawnStage::Owned(&evidence_stage),
            ManagedJobState::SpawnRefused,
            ManagedOutcome::SpawnRefused,
            "worker_sha256",
            false,
            Some(observed_worker),
        );
    }

    let output_stage = run_dir.join("worker-output");
    let scratch = config.scratch_root.join(&record.run_id);
    for (tool, reason) in [
        (&config.cargo, "cargo_sha256"),
        (&config.rustc, "rustc_sha256"),
        (&config.rustdoc, "rustdoc_sha256"),
    ] {
        if verify_protected_file(&tool.path, Some(&tool.sha256), true).is_err() {
            return publish_no_spawn(
                config,
                ledger,
                record,
                &inputs,
                spec,
                NoSpawnStage::Owned(&evidence_stage),
                ManagedJobState::SpawnRefused,
                ManagedOutcome::SpawnRefused,
                reason,
                false,
                Some(observed_worker.clone()),
            );
        }
    }
    if create_owned_dir(&output_stage).is_err() {
        return publish_no_spawn(
            config,
            ledger,
            record,
            &inputs,
            spec,
            NoSpawnStage::Owned(&evidence_stage),
            ManagedJobState::SpawnRefused,
            ManagedOutcome::SpawnRefused,
            "output_stage_exists",
            false,
            Some(observed_worker),
        );
    }
    let scratch_owned = create_owned_dir(&scratch);
    if scratch_owned.is_err() {
        return publish_no_spawn(
            config,
            ledger,
            record,
            &inputs,
            spec,
            NoSpawnStage::Owned(&evidence_stage),
            ManagedJobState::SpawnRefused,
            ManagedOutcome::SpawnRefused,
            "scratch_exists",
            false,
            Some(observed_worker),
        );
    }
    inputs.scratch = scratch_owned.ok();
    let stdout_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(evidence_stage.join("stdout.log"))
        .map_err(io_error)?;
    let stderr_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(evidence_stage.join("stderr.log"))
        .map_err(io_error)?;

    let spec_path = run_dir.join("job-spec.json");
    let persisted_spec = match revalidate_persisted_spec(config, record, &spec_path) {
        Ok(spec) => spec,
        Err(_) => {
            return publish_no_spawn(
                config,
                ledger,
                record,
                &inputs,
                spec,
                NoSpawnStage::Owned(&evidence_stage),
                ManagedJobState::SpawnRefused,
                ManagedOutcome::SpawnRefused,
                "job_spec_revalidation",
                false,
                Some(observed_worker),
            );
        }
    };
    let spawned = match spawn_verified_worker(
        &worker_file,
        &config.worker,
        &spec_path,
        &scratch,
        &output_stage,
        &config.source_root.join(&record.run_id),
        &persisted_spec.canonical_sha256(),
        config,
        stdout_file.as_raw_fd(),
        stderr_file.as_raw_fd(),
    )? {
        SpawnOutcome::Started(worker) => worker,
        SpawnOutcome::ExecFailed(errno) => {
            return publish_no_spawn(
                config,
                ledger,
                record,
                &inputs,
                &persisted_spec,
                NoSpawnStage::Owned(&evidence_stage),
                ManagedJobState::SpawnFailed,
                ManagedOutcome::SpawnFailed,
                &format!("execve_errno:{errno}"),
                true,
                Some(observed_worker),
            );
        }
    };
    let pid = spawned.pid;
    let pgid = pid as i32;
    record.worker_started = true;
    record.worker_pid = Some(pid);
    record.worker_pgid = Some(pgid);
    if cancel_requested(&run_dir) {
        record.cancellation_requested = true;
        record.transition(ManagedJobState::Cancelling)?;
    } else {
        record.transition(ManagedJobState::Running)?;
    }
    ledger.store(record)?;

    let mut term_sent = false;
    let mut term_at = None;
    let status = loop {
        service_challenges(&run_dir, &record.control_nonce)?;
        if cancel_requested(&run_dir) && !term_sent {
            record.cancellation_requested = true;
            if record.state == ManagedJobState::Running {
                record.transition(ManagedJobState::Cancelling)?;
            }
            ledger.store(record)?;
            signal_group(pgid, libc::SIGTERM)?;
            term_sent = true;
            term_at = Some(Instant::now());
        }
        if term_sent
            && term_at.is_some_and(|at| {
                at.elapsed() >= Duration::from_millis(config.cancellation_grace_ms)
            })
            && group_live(pgid)
        {
            signal_group(pgid, libc::SIGKILL)?;
            term_at = None;
        }
        if let Some(status) = try_wait(spawned.pid)? {
            break status;
        }
        thread::sleep(Duration::from_millis(20));
    };

    let empty_deadline = Instant::now() + Duration::from_secs(2);
    while group_live(pgid) && Instant::now() < empty_deadline {
        service_challenges(&run_dir, &record.control_nonce)?;
        if record.cancellation_requested {
            let _ = signal_group(pgid, libc::SIGKILL);
        }
        thread::sleep(Duration::from_millis(20));
    }
    // Same-PGID survivors prevent completion. The fact is persisted first so status shows
    // it, then the supervisor, which is the sole owner and reaper of this group, stays
    // alive and performs bounded cleanup: TERM, cancellation grace, KILL, re-check.
    let descendants_survived = group_live(pgid);
    if descendants_survived {
        record.transition(ManagedJobState::DescendantsSurvived)?;
        record.diagnostic = Some(format!("descendants_survived;pgid={pgid}"));
        ledger.store(record)?;
        let signals = reap_surviving_group(&run_dir, &record.control_nonce, pgid, config)?;
        let signals = signals.join(",");
        if group_live(pgid) {
            record.diagnostic = Some(format!(
                "descendants_survived;pgid={pgid};group_not_empty_after_supervisor_signals={signals}"
            ));
            ledger.store(record)?;
            return Ok(());
        }
        // Not part of the anchored completion object; carried by the run record and
        // every status/collect response.
        record.diagnostic = Some(format!(
            "descendants_survived;pgid={pgid};supervisor_cleanup_signals={signals}"
        ));
    }

    let wait = WaitResult {
        exit_code: status.code(),
        terminating_signal: status.signal(),
        core_dumped: status.core_dumped(),
    };
    // A run whose surviving descendants had to be signalled is a supervisor-owned
    // cancellation (descendants_survived -> cancelled), never passed or completed.
    let cancelled = record.cancellation_requested || descendants_survived;
    let outcome = if cancelled {
        ManagedOutcome::Cancelled
    } else if status.success() {
        ManagedOutcome::Passed
    } else {
        ManagedOutcome::Failed
    };
    let state = if cancelled {
        ManagedJobState::Cancelled
    } else {
        ManagedJobState::RemoteCompleted
    };
    stdout_file.sync_all().map_err(io_error)?;
    stderr_file.sync_all().map_err(io_error)?;
    publish_completion(
        config,
        ledger,
        record,
        &inputs,
        &persisted_spec,
        state,
        outcome,
        Some(wait),
        &evidence_stage,
        &output_stage,
    )
}

/// Empty a process group whose leader has already been reaped: TERM, wait the configured
/// cancellation grace, then KILL and wait a bounded period for the kernel to reap. Returns
/// the signals sent; empty when the group had already drained.
fn reap_surviving_group(
    run_dir: &Path,
    nonce: &str,
    pgid: i32,
    config: &RemoteManagedConfig,
) -> RlmResult<Vec<&'static str>> {
    let mut signals = Vec::new();
    for (signal, name, wait) in [
        (
            libc::SIGTERM,
            "TERM",
            Duration::from_millis(config.cancellation_grace_ms),
        ),
        (libc::SIGKILL, "KILL", Duration::from_secs(2)),
    ] {
        if !group_live(pgid) {
            break;
        }
        signal_group(pgid, signal)?;
        signals.push(name);
        let deadline = Instant::now() + wait;
        while group_live(pgid) && Instant::now() < deadline {
            service_challenges(run_dir, nonce)?;
            thread::sleep(Duration::from_millis(20));
        }
    }
    Ok(signals)
}

/// Where no-spawn terminal evidence is staged before it is published.
enum NoSpawnStage<'a> {
    /// The `evidence-stage` directory this supervisor exclusively created for this run.
    Owned(&'a Path),
    /// A new stage, exclusively created under an unpredictable name. Used before the
    /// supervisor owns `evidence-stage`, so a pre-existing path is never adopted.
    Fresh,
}

#[allow(clippy::too_many_arguments)]
fn publish_no_spawn(
    config: &RemoteManagedConfig,
    ledger: &RunLedger,
    record: &mut RunRecord,
    inputs: &RunInputs,
    spec: &WorkerJobSpec,
    stage: NoSpawnStage<'_>,
    state: ManagedJobState,
    outcome: ManagedOutcome,
    reason: &str,
    spawn_attempted: bool,
    observed_worker: Option<String>,
) -> RlmResult<()> {
    let stage = match stage {
        NoSpawnStage::Owned(stage) => {
            let stage_metadata = fs::symlink_metadata(stage).map_err(io_error)?;
            if !stage_metadata.is_dir() || stage_metadata.file_type().is_symlink() {
                return Err(protocol("evidence stage identity changed"));
            }
            stage.to_path_buf()
        }
        NoSpawnStage::Fresh => {
            let stage = ledger
                .run_dir(&record.run_id)
                .join(format!("no-spawn-stage.{}", ulid::Ulid::new()));
            create_owned_dir(&stage)?;
            stage
        }
    };
    for log in ["stdout.log", "stderr.log"] {
        if !stage.join(log).exists() {
            atomic_write(&stage.join(log), b"")?;
        }
    }
    record.worker_started = false;
    record.worker_pid = None;
    record.worker_pgid = None;
    record.diagnostic = Some(format!("{reason};spawn_attempted={spawn_attempted}"));
    let mut entries = vec![
        file_entry(&stage, "stdout.log", "present")?,
        file_entry(&stage, "stderr.log", "present")?,
    ];
    entries.extend(spec.outputs.iter().map(|output| EvidenceEntry {
        name: output.relative_path.clone(),
        presence: "not_applicable_worker_not_started".into(),
        bytes: 0,
        sha256: sha256(b""),
        truncated: false,
    }));
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let manifest = EvidenceManifest {
        contract: EVIDENCE_MANIFEST_CONTRACT.into(),
        binding_sha256: record.binding_sha256.clone(),
        worker_sha256: config.worker_sha256.clone(),
        job_spec_sha256: spec.canonical_sha256(),
        wait_result: None,
        entries,
    };
    let manifest_sha256 = manifest.canonical_sha256();
    atomic_write(
        &stage.join("manifest.json"),
        &serde_json::to_vec(&manifest).map_err(|e| protocol(e.to_string()))?,
    )?;
    let accepted_receipt_sha256 = record
        .accepted_receipt_sha256
        .clone()
        .ok_or_else(|| protocol("missing persisted accepted receipt anchor"))?;
    let terminal = NoSpawnTerminal {
        contract: NO_SPAWN_TERMINAL_CONTRACT.into(),
        run_id: record.run_id.clone(),
        request_key: record.request_key.clone(),
        binding_sha256: record.binding_sha256.clone(),
        accepted_receipt_sha256,
        worker_started: false,
        worker_pid: None,
        worker_pgid: None,
        wait_result: None,
        expected_worker_sha256: config.worker_sha256.clone(),
        observed_worker_sha256: observed_worker,
        job_spec_sha256: spec.canonical_sha256(),
        spawn_attempted,
        state,
        outcome,
        reason_code: reason.into(),
        supervisor_pid: std::process::id(),
        decision_log_sha256: sha256(format!("pre_spawn\0{reason}\0{spawn_attempted}").as_bytes()),
        manifest_sha256: manifest_sha256.clone(),
    };
    let terminal_bytes = serde_json::to_vec(&terminal).map_err(|e| protocol(e.to_string()))?;
    atomic_write(&stage.join("terminal.json"), &terminal_bytes)?;
    let final_dir = config.evidence_root.join(&record.run_id);
    publish_stage(&stage, &final_dir, &config.evidence_root)?;
    remove_run_inputs(inputs, record);
    record.state = state;
    record.anchored_outcome = Some(outcome);
    record.completion_sha256 = None;
    record.terminal_sha256 = Some(sha256(&terminal_bytes));
    record.manifest_sha256 = Some(manifest_sha256);
    ledger.store(record)
}

#[allow(clippy::too_many_arguments)]
fn publish_completion(
    config: &RemoteManagedConfig,
    ledger: &RunLedger,
    record: &mut RunRecord,
    inputs: &RunInputs,
    spec: &WorkerJobSpec,
    state: ManagedJobState,
    mut outcome: ManagedOutcome,
    wait: Option<WaitResult>,
    stage: &Path,
    output_stage: &Path,
) -> RlmResult<()> {
    let mut entries = Vec::new();
    for name in ["stdout.log", "stderr.log"] {
        entries.push(file_entry(stage, name, "present")?);
    }
    for declared in &spec.outputs {
        match copy_declared_output(output_stage, stage, declared) {
            Ok(true) => {
                entries.push(file_entry(stage, &declared.relative_path, "present")?);
            }
            Ok(false) => {
                let presence = match outcome {
                    ManagedOutcome::Passed if declared.required_on_success => {
                        outcome = ManagedOutcome::Failed;
                        "missing_required_on_success"
                    }
                    ManagedOutcome::Cancelled => "missing_due_to_cancellation",
                    ManagedOutcome::Failed => "missing_due_to_worker_failure",
                    _ if !record.worker_started => "not_applicable_worker_not_started",
                    _ => "missing_optional",
                };
                entries.push(absent_entry(declared, presence));
            }
            Err(_) => {
                outcome = ManagedOutcome::Failed;
                entries.push(absent_entry(
                    declared,
                    "rejected_non_regular_link_or_oversized",
                ));
            }
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let manifest = EvidenceManifest {
        contract: EVIDENCE_MANIFEST_CONTRACT.into(),
        binding_sha256: record.binding_sha256.clone(),
        worker_sha256: config.worker_sha256.clone(),
        job_spec_sha256: spec.canonical_sha256(),
        wait_result: wait.clone(),
        entries,
    };
    let manifest_sha256 = manifest.canonical_sha256();
    atomic_write(
        &stage.join("manifest.json"),
        &serde_json::to_vec(&manifest).map_err(|e| protocol(e.to_string()))?,
    )?;
    let completion = Completion {
        contract: super::protocol::CONTRACT.into(),
        run_id: record.run_id.clone(),
        request_key: record.request_key.clone(),
        binding_sha256: record.binding_sha256.clone(),
        worker_started: record.worker_started,
        worker_pid: record.worker_pid,
        worker_pgid: record.worker_pgid,
        worker_sha256: config.worker_sha256.clone(),
        job_spec_sha256: spec.canonical_sha256(),
        wait_result: wait,
        state,
        outcome,
        manifest_sha256: manifest_sha256.clone(),
    };
    let completion_bytes = serde_json::to_vec(&completion).map_err(|e| protocol(e.to_string()))?;
    atomic_write(&stage.join("completion.json"), &completion_bytes)?;
    let final_dir = config.evidence_root.join(&record.run_id);
    publish_stage(stage, &final_dir, &config.evidence_root)?;
    remove_run_inputs(inputs, record);
    record.state = state;
    record.anchored_outcome = Some(outcome);
    record.completion_sha256 = Some(sha256(&completion_bytes));
    record.manifest_sha256 = Some(manifest_sha256);
    ledger.store(record)
}

fn absent_entry(declared: &super::protocol::OutputDeclaration, presence: &str) -> EvidenceEntry {
    EvidenceEntry {
        name: declared.relative_path.clone(),
        presence: presence.into(),
        bytes: 0,
        sha256: sha256(b""),
        truncated: false,
    }
}

fn copy_declared_output(
    output_stage: &Path,
    evidence_stage: &Path,
    declared: &super::protocol::OutputDeclaration,
) -> RlmResult<bool> {
    let mut source = match open_beneath(output_stage, Path::new(&declared.relative_path))? {
        Some(file) => file,
        None => return Ok(false),
    };
    let metadata = source.metadata().map_err(io_error)?;
    if !metadata.is_file() || metadata.len() > declared.max_bytes {
        return Err(protocol("declared output is non-regular or oversized"));
    }
    let destination = evidence_stage.join(&declared.relative_path);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(io_error)?;
    }
    let mut destination_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&destination)
        .map_err(io_error)?;
    let copied = std::io::copy(
        &mut std::io::Read::by_ref(&mut source).take(declared.max_bytes.saturating_add(1)),
        &mut destination_file,
    );
    let copied = match copied {
        Ok(copied) => copied,
        Err(error) => {
            drop(destination_file);
            let _ = fs::remove_file(&destination);
            return Err(io_error(error));
        }
    };
    if copied > declared.max_bytes {
        drop(destination_file);
        let _ = fs::remove_file(&destination);
        return Err(protocol("declared output exceeded max_bytes during copy"));
    }
    if let Err(error) = destination_file.sync_all() {
        drop(destination_file);
        let _ = fs::remove_file(&destination);
        return Err(io_error(error));
    }
    Ok(true)
}

fn open_beneath(root: &Path, relative: &Path) -> RlmResult<Option<File>> {
    let mut directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(root)
        .map_err(io_error)?;
    let components: Vec<_> = relative.components().collect();
    for (index, component) in components.iter().enumerate() {
        let std::path::Component::Normal(name) = component else {
            return Err(protocol("unsafe output component"));
        };
        let name =
            CString::new(name.as_bytes()).map_err(|_| protocol("output path contains NUL"))?;
        let final_component = index + 1 == components.len();
        let flags = if final_component {
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC
        } else {
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC
        };
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if fd == -1 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::NotFound {
                return Ok(None);
            }
            return Err(io_error(error));
        }
        let opened = unsafe { File::from_raw_fd(fd) };
        if final_component {
            return Ok(Some(opened));
        }
        directory = opened;
    }
    Err(protocol("empty declared output path"))
}

fn publish_stage(stage: &Path, final_dir: &Path, parent: &Path) -> RlmResult<()> {
    if fs::symlink_metadata(final_dir).is_ok() {
        return Err(protocol("final evidence directory already exists"));
    }
    File::open(stage)
        .and_then(|directory| directory.sync_all())
        .map_err(io_error)?;
    fs::rename(stage, final_dir).map_err(io_error)?;
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(io_error)
}

/// The run-scoped inputs the supervisor, as `scratch_cleanup_owner`, removes once the
/// run's evidence is durable: the source tree the endpoint created exclusively for this
/// run, and the scratch directory, only if this supervisor created it.
struct RunInputs {
    run_id: String,
    source: Option<OwnedDir>,
    scratch: Option<OwnedDir>,
}

/// Removes the run's inputs after its evidence is published and before its terminal
/// state is stored, so any status reporting a terminal state observes the removal.
/// Build output the worker could not remove (for example when it was cancelled) goes
/// with the scratch directory. A failure never changes the anchored outcome; it is
/// reported in the run's diagnostic and the directory is left for inspection.
fn remove_run_inputs(inputs: &RunInputs, record: &mut RunRecord) {
    let mut failed = Vec::new();
    match &inputs.source {
        Some(source) => {
            if let Err(reason) = source.remove("source", &inputs.run_id) {
                failed.push(format!("source:{reason}"));
            }
        }
        None => failed.push("source:identity_unrecorded".into()),
    }
    if let Some(scratch) = &inputs.scratch
        && let Err(reason) = scratch.remove("scratch", &inputs.run_id)
    {
        failed.push(format!("scratch:{reason}"));
    }
    if !failed.is_empty() {
        let note = format!("input_cleanup_failed={}", failed.join(","));
        record.diagnostic = Some(match record.diagnostic.take() {
            Some(existing) => format!("{existing};{note}"),
            None => note,
        });
    }
}

fn create_owned_dir(path: &Path) -> RlmResult<OwnedDir> {
    let owned = OwnedDir::create_exclusive(path).map_err(io_error)?;
    let metadata = fs::symlink_metadata(path).map_err(io_error)?;
    let uid = unsafe { libc::geteuid() };
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != uid
        || metadata.mode() & 0o022 != 0
    {
        return Err(protocol("created directory failed identity check"));
    }
    Ok(owned)
}

fn revalidate_persisted_spec(
    config: &RemoteManagedConfig,
    record: &RunRecord,
    spec_path: &Path,
) -> RlmResult<WorkerJobSpec> {
    let bytes = read_persisted_spec(spec_path)?;
    let spec: WorkerJobSpec =
        serde_json::from_slice(&bytes).map_err(|error| protocol(error.to_string()))?;
    if spec.contract != WORKER_JOB_SPEC_CONTRACT
        || spec.canonical_sha256() != record.job_spec_sha256
        || spec.binding_sha256 != record.binding_sha256
    {
        return Err(protocol("persisted job spec anchor mismatch"));
    }
    let allowed = config
        .allowed_jobs
        .get(&spec.job_id)
        .ok_or_else(|| protocol("persisted job is not allowed"))?;
    // Revalidation applies the same rule as admission, so an unchanged request and an
    // unchanged protected config can never pass submit and then be refused here.
    if allowed.admits(&spec.outputs, &spec.data).is_err() {
        return Err(protocol("persisted job spec differs from protected config"));
    }
    Ok(spec)
}

fn read_persisted_spec(path: &Path) -> RlmResult<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(io_error)?;
    let metadata = file.metadata().map_err(io_error)?;
    let uid = unsafe { libc::geteuid() };
    if !metadata.is_file()
        || metadata.mode() & 0o022 != 0
        || (metadata.uid() != 0 && metadata.uid() != uid)
    {
        return Err(protocol(
            "persisted job spec is not a protected regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() > 1024 * 1024 {
        return Err(protocol("persisted job spec exceeds size limit"));
    }
    Ok(bytes)
}
fn file_entry(root: &Path, name: &str, presence: &str) -> RlmResult<EvidenceEntry> {
    let bytes = fs::read(root.join(name)).map_err(io_error)?;
    Ok(EvidenceEntry {
        name: name.into(),
        presence: presence.into(),
        bytes: bytes.len() as u64,
        sha256: sha256(&bytes),
        truncated: false,
    })
}
fn service_challenges(run_dir: &Path, nonce: &str) -> RlmResult<()> {
    let control = run_dir.join("control");
    fs::create_dir_all(&control).map_err(io_error)?;
    for entry in fs::read_dir(&control).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(challenge) = name
            .strip_prefix("challenge-")
            .and_then(|s| s.strip_suffix(".json"))
        {
            atomic_write(
                &control.join(format!("pong-{challenge}.json")),
                nonce.as_bytes(),
            )?;
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(())
}
fn cancel_requested(run_dir: &Path) -> bool {
    fs::read_dir(run_dir.join("control")).is_ok_and(|mut entries| {
        entries.any(|e| e.is_ok_and(|v| v.file_name().to_string_lossy().starts_with("cancel-")))
    })
}
fn signal_group(pgid: i32, signal: i32) -> RlmResult<()> {
    if unsafe { libc::kill(-pgid, signal) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    {
        Ok(())
    } else {
        Err(io_error(std::io::Error::last_os_error()))
    }
}

struct SpawnedWorker {
    pid: u32,
}

enum SpawnOutcome {
    Started(SpawnedWorker),
    ExecFailed(i32),
}

fn open_verified_worker(config: &RemoteManagedConfig) -> RlmResult<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&config.worker)
        .map_err(io_error)?;
    let metadata = file.metadata().map_err(io_error)?;
    let uid = unsafe { libc::geteuid() };
    if !metadata.is_file()
        || metadata.mode() & 0o111 == 0
        || metadata.mode() & 0o022 != 0
        || (metadata.uid() != 0 && metadata.uid() != uid)
    {
        return Err(protocol("worker descriptor is not a protected executable"));
    }
    let path_metadata = fs::symlink_metadata(&config.worker).map_err(io_error)?;
    if path_metadata.dev() != metadata.dev() || path_metadata.ino() != metadata.ino() {
        return Err(protocol("worker path changed during verified open"));
    }
    Ok(file)
}

fn sha256_reader(file: &File) -> RlmResult<String> {
    let mut reader = file.try_clone().map_err(io_error)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer).map_err(io_error)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[allow(clippy::too_many_arguments)]
fn spawn_verified_worker(
    worker: &File,
    worker_path: &Path,
    spec_path: &Path,
    scratch: &Path,
    output_stage: &Path,
    source_dir: &Path,
    spec_sha256: &str,
    config: &RemoteManagedConfig,
    stdout_fd: RawFd,
    stderr_fd: RawFd,
) -> RlmResult<SpawnOutcome> {
    let worker_arg = CString::new(worker_path.as_os_str().as_bytes())
        .map_err(|_| protocol("worker path contains NUL"))?;
    let managed_arg = CString::new("--managed-job").expect("literal has no NUL");
    let spec_arg = CString::new(spec_path.as_os_str().as_bytes())
        .map_err(|_| protocol("spec path contains NUL"))?;
    let scratch_arg = CString::new(scratch.as_os_str().as_bytes())
        .map_err(|_| protocol("scratch path contains NUL"))?;
    let environment = [
        CString::new("LANG=C").expect("literal has no NUL"),
        CString::new("LC_ALL=C").expect("literal has no NUL"),
        managed_env("TERRAPHIM_MANAGED_OUTPUT_DIR", output_stage)?,
        managed_env("TERRAPHIM_MANAGED_SOURCE_DIR", source_dir)?,
        CString::new(format!("TERRAPHIM_MANAGED_JOB_SPEC_SHA256={spec_sha256}"))
            .map_err(|_| protocol("spec digest contains NUL"))?,
        managed_env("TERRAPHIM_MANAGED_CARGO_HOME", &config.cargo_home)?,
        managed_env("TERRAPHIM_MANAGED_HOME", &config.home)?,
        managed_env("TERRAPHIM_MANAGED_TOOLCHAIN_DIR", &config.toolchain_dir)?,
        managed_env("TERRAPHIM_MANAGED_CARGO", &config.cargo.path)?,
        managed_env("TERRAPHIM_MANAGED_RUSTC", &config.rustc.path)?,
        managed_env("TERRAPHIM_MANAGED_RUSTDOC", &config.rustdoc.path)?,
    ];
    let argv = [
        worker_arg.as_ptr(),
        managed_arg.as_ptr(),
        spec_arg.as_ptr(),
        std::ptr::null(),
    ];
    let envp = [
        environment[0].as_ptr(),
        environment[1].as_ptr(),
        environment[2].as_ptr(),
        environment[3].as_ptr(),
        environment[4].as_ptr(),
        environment[5].as_ptr(),
        environment[6].as_ptr(),
        environment[7].as_ptr(),
        environment[8].as_ptr(),
        environment[9].as_ptr(),
        environment[10].as_ptr(),
        std::ptr::null(),
    ];
    let mut pipe_fds = [-1; 2];
    if unsafe { libc::pipe(pipe_fds.as_mut_ptr()) } != 0 {
        return Err(io_error(std::io::Error::last_os_error()));
    }
    if unsafe { libc::fcntl(pipe_fds[1], libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        unsafe {
            libc::close(pipe_fds[0]);
            libc::close(pipe_fds[1]);
        }
        return Err(io_error(std::io::Error::last_os_error()));
    }
    let pid = unsafe { libc::fork() };
    if pid == -1 {
        unsafe {
            libc::close(pipe_fds[0]);
            libc::close(pipe_fds[1]);
        }
        return Err(io_error(std::io::Error::last_os_error()));
    }
    if pid == 0 {
        unsafe {
            libc::close(pipe_fds[0]);
            if libc::setpgid(0, 0) == -1
                || libc::chdir(scratch_arg.as_ptr()) == -1
                || libc::dup2(stdout_fd, libc::STDOUT_FILENO) == -1
                || libc::dup2(stderr_fd, libc::STDERR_FILENO) == -1
            {
                write_exec_error(pipe_fds[1]);
            }
            exec_verified(
                worker.as_raw_fd(),
                worker_arg.as_ptr(),
                argv.as_ptr(),
                envp.as_ptr(),
            );
            write_exec_error(pipe_fds[1]);
        }
    }
    unsafe {
        libc::close(pipe_fds[1]);
    }
    let status_file = unsafe { File::from_raw_fd(pipe_fds[0]) };
    let mut status_bytes = Vec::with_capacity(std::mem::size_of::<i32>() + 1);
    status_file
        .take(std::mem::size_of::<i32>() as u64 + 1)
        .read_to_end(&mut status_bytes)
        .map_err(io_error)?;
    if status_bytes.is_empty() {
        return Ok(SpawnOutcome::Started(SpawnedWorker { pid: pid as u32 }));
    }
    if status_bytes.len() != std::mem::size_of::<i32>() {
        let _ = unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
        return Err(protocol("ambiguous pre-exec status pipe"));
    }
    let errno = i32::from_ne_bytes(
        status_bytes
            .try_into()
            .map_err(|_| protocol("invalid pre-exec status"))?,
    );
    let mut wait_status = 0;
    if unsafe { libc::waitpid(pid, &mut wait_status, 0) } != pid {
        return Err(protocol("failed to reap pre-exec child"));
    }
    if group_live(pid) {
        return Err(protocol("pre-exec child process group is not empty"));
    }
    Ok(SpawnOutcome::ExecFailed(errno))
}

fn managed_env(name: &str, path: &Path) -> RlmResult<CString> {
    CString::new(format!("{name}={}", path.as_os_str().to_string_lossy()))
        .map_err(|_| protocol(format!("{name} path contains NUL")))
}
#[cfg(target_os = "linux")]
unsafe fn exec_verified(
    fd: RawFd,
    _path: *const libc::c_char,
    argv: *const *const libc::c_char,
    envp: *const *const libc::c_char,
) -> libc::c_int {
    // A script worker is executed by its interpreter through /dev/fd/<fd>. With
    // FD_CLOEXEC set the descriptor is closed before the interpreter can open it and
    // execveat fails with ENOENT, so the flag is cleared just before exec. The verified
    // read-only descriptor then stays open in the worker; the bytes executed are still
    // exactly the bytes that were verified.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } == -1 {
        return -1;
    }
    unsafe {
        libc::syscall(
            libc::SYS_execveat,
            fd,
            c"".as_ptr(),
            argv,
            envp,
            libc::AT_EMPTY_PATH,
        ) as libc::c_int
    }
}

#[cfg(not(target_os = "linux"))]
unsafe fn exec_verified(
    fd: RawFd,
    path: *const libc::c_char,
    argv: *const *const libc::c_char,
    envp: *const *const libc::c_char,
) -> libc::c_int {
    let mut opened: libc::stat = unsafe { std::mem::zeroed() };
    let mut current: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &raw mut opened) } == -1
        || unsafe { libc::lstat(path, &raw mut current) } == -1
        || opened.st_dev != current.st_dev
        || opened.st_ino != current.st_ino
        || opened.st_uid != current.st_uid
        || opened.st_mode != current.st_mode
        || opened.st_size != current.st_size
    {
        unsafe { *libc::__error() = libc::ESTALE };
        return -1;
    }
    unsafe { libc::execve(path, argv, envp) }
}

unsafe fn write_exec_error(fd: RawFd) -> ! {
    let errno = std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO);
    let bytes = errno.to_ne_bytes();
    unsafe {
        let mut written = 0;
        while written < bytes.len() {
            let count = libc::write(fd, bytes[written..].as_ptr().cast(), bytes.len() - written);
            if count <= 0 {
                break;
            }
            written += count as usize;
        }
        libc::_exit(127);
    }
}

fn try_wait(pid: u32) -> RlmResult<Option<ExitStatus>> {
    let mut status = 0;
    let result = unsafe { libc::waitpid(pid as i32, &mut status, libc::WNOHANG) };
    if result == 0 {
        Ok(None)
    } else if result == pid as i32 {
        Ok(Some(ExitStatus::from_raw(status)))
    } else {
        Err(io_error(std::io::Error::last_os_error()))
    }
}
fn group_live(pgid: i32) -> bool {
    (unsafe { libc::kill(-pgid, 0) } == 0)
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}
fn protocol(message: impl Into<String>) -> RlmError {
    RlmError::ManagedProtocol {
        message: message.into(),
    }
}
fn io_error(error: std::io::Error) -> RlmError {
    protocol(error.to_string())
}
