#![cfg(feature = "managed-remote")]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use terraphim_rlm::managed_job::archive::{
    extract_evidence_archive, verify_evidence_directory, verify_no_spawn_evidence_directory,
};
use terraphim_rlm::managed_job::config::{
    AllowedJob, QualifiedFile, REMOTE_CONFIG_CONTRACT, sha256_file,
};
use terraphim_rlm::managed_job::endpoint::CollectionHeader;
use terraphim_rlm::managed_job::{
    BindingInput, CONTRACT, ManagedJobState, ManagedOutcome, ManagedResponse, OutputDeclaration,
    RemoteManagedConfig, RunRequest, SubmitRequest, WORKER_JOB_SPEC_CONTRACT, WorkerJobSpec,
};

const WORKER: &str = r#"
use std::os::unix::fs::PermissionsExt;
use std::{env, fs, process::Command, thread, time::Duration};
fn main() {
    let spec = fs::read_to_string(env::args().nth(2).expect("spec")).expect("read spec");
    let out = env::var("TERRAPHIM_MANAGED_OUTPUT_DIR").expect("output");
    // Like a real Cargo worker, leave build output in the scratch directory (the working
    // directory); only the supervisor's cleanup can remove it if the worker is killed.
    fs::create_dir_all("target/debug").expect("scratch target");
    fs::write("target/debug/residue.bin", vec![0u8; 4096]).expect("scratch residue");
    if spec.contains("\"unremovable\"") {
        // A read-only directory with an entry makes recursive removal fail.
        fs::create_dir_all("target/locked").expect("locked dir");
        fs::write("target/locked/entry", b"x").expect("locked entry");
        fs::set_permissions("target/locked", fs::Permissions::from_mode(0o500)).expect("chmod");
    }
    if spec.contains("\"fail\"") {
        fs::create_dir_all(format!("{out}/reports")).expect("mkdir");
        fs::write(format!("{out}/reports/result.json"), b"{\"ok\":false}\n").expect("write");
        std::process::exit(101);
    }
    if spec.contains("\"long\"") { thread::sleep(Duration::from_secs(4)); }
    if spec.contains("\"descendant\"") {
        Command::new("/bin/sleep").arg("20").spawn().expect("descendant");
        return;
    }
    if spec.contains("\"slow-term-descendant\"") {
        // The descendant survives TERM for about a second, then exits: TERM alone empties
        // the group, but only after descendants_survived is observable.
        let ready = format!("{out}/descendant.ready");
        Command::new("/bin/sh")
            .arg("-c")
            .arg(format!(
                "trap '/bin/sleep 1; exit 0' TERM; : > '{ready}'; while :; do /bin/sleep 0.1; done"
            ))
            .spawn()
            .expect("descendant");
        while fs::metadata(&ready).is_err() { thread::sleep(Duration::from_millis(5)); }
        return;
    }
    if spec.contains("\"term-ignoring-descendant\"") {
        // The descendant ignores TERM before the leader exits, so only KILL can empty the group.
        let ready = format!("{out}/descendant.ready");
        Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("trap '' TERM; : > '{ready}'; exec /bin/sleep 20"))
            .spawn()
            .expect("descendant");
        while fs::metadata(&ready).is_err() { thread::sleep(Duration::from_millis(5)); }
        return;
    }
    if spec.contains("\"blocked\"") { thread::sleep(Duration::from_secs(20)); }
    fs::create_dir_all(format!("{out}/reports")).expect("mkdir");
    if spec.contains("\"environment\"") {
        let mut entries: Vec<_> = env::vars().collect();
        entries.sort();
        let text = entries.into_iter().map(|(k, v)| format!("{k}={v}\n")).collect::<String>();
        fs::write(format!("{out}/reports/result.json"), text).expect("write env");
        return;
    }
    if spec.contains("\"oversize\"") {
        fs::write(format!("{out}/reports/result.json"), vec![b'x'; 65_537]).expect("write");
        return;
    }
    if spec.contains("\"symlink\"") {
        std::os::unix::fs::symlink("/etc/passwd", format!("{out}/reports/result.json")).expect("link");
        return;
    }
    fs::write(format!("{out}/reports/result.json"), b"{\"ok\":true}\n").expect("write");
}
"#;

struct Fixture {
    _temp: TempDir,
    endpoint: PathBuf,
    config: PathBuf,
    remote: RemoteManagedConfig,
    worker: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with_grace(100)
    }

    fn with_grace(cancellation_grace_ms: u64) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let endpoint = root.join("endpoint");
        fs::copy(env!("CARGO_BIN_EXE_terraphim_rlm_remote"), &endpoint).unwrap();
        chmod(&endpoint, 0o700);
        let worker_source = root.join("worker.rs");
        fs::write(&worker_source, WORKER).unwrap();
        let worker = root.join("worker");
        let status = Command::new("rustc")
            .args(["--edition=2024", "-O"])
            .arg(&worker_source)
            .arg("-o")
            .arg(&worker)
            .status()
            .unwrap();
        assert!(status.success());
        chmod(&worker, 0o700);

        for directory in [
            "runs",
            "sources",
            "scratch",
            "evidence",
            "cargo-home",
            "home",
            "toolchain",
            "toolchain/bin",
        ] {
            fs::create_dir(root.join(directory)).unwrap();
        }
        for tool in ["cargo", "rustc", "rustdoc"] {
            let path = root.join("toolchain/bin").join(tool);
            fs::write(&path, format!("{tool}\n")).unwrap();
            chmod(&path, 0o700);
        }
        let output = OutputDeclaration {
            name: "report".into(),
            relative_path: "reports/result.json".into(),
            required_on_success: true,
            max_bytes: 65_536,
        };
        // Protected files must not be symlinks; /bin/sh is one on many Linux hosts.
        let shell = fs::canonicalize("/bin/sh").unwrap();
        let remote = RemoteManagedConfig {
            contract: REMOTE_CONFIG_CONTRACT.into(),
            worker_id: "test-worker".into(),
            executor_id: "test-executor".into(),
            runs_root: root.join("runs"),
            source_root: root.join("sources"),
            scratch_root: root.join("scratch"),
            evidence_root: root.join("evidence"),
            endpoint: endpoint.clone(),
            endpoint_revision: "test-endpoint".into(),
            endpoint_sha256: sha256_file(&endpoint).unwrap(),
            worker: worker.clone(),
            worker_contract: WORKER_JOB_SPEC_CONTRACT.into(),
            worker_revision: "test-worker".into(),
            worker_sha256: sha256_file(&worker).unwrap(),
            cargo_home: root.join("cargo-home"),
            home: root.join("home"),
            toolchain_dir: root.join("toolchain"),
            cargo: QualifiedFile {
                path: root.join("toolchain/bin/cargo"),
                sha256: sha256_file(&root.join("toolchain/bin/cargo")).unwrap(),
            },
            rustc: QualifiedFile {
                path: root.join("toolchain/bin/rustc"),
                sha256: sha256_file(&root.join("toolchain/bin/rustc")).unwrap(),
            },
            rustdoc: QualifiedFile {
                path: root.join("toolchain/bin/rustdoc"),
                sha256: sha256_file(&root.join("toolchain/bin/rustdoc")).unwrap(),
            },
            scratch_cleanup_owner: "supervisor".into(),
            qualified_login_shell: QualifiedFile {
                path: shell.clone(),
                sha256: sha256_file(&shell).unwrap(),
            },
            qualified_startup_files: vec![],
            allowed_jobs: BTreeMap::from([(
                "test".into(),
                AllowedJob {
                    job_id: "test".into(),
                    permitted_data: BTreeMap::from([(
                        "behavior".into(),
                        vec![
                            "normal".into(),
                            "fail".into(),
                            "unremovable".into(),
                            "long".into(),
                            "blocked".into(),
                            "descendant".into(),
                            "term-ignoring-descendant".into(),
                            "slow-term-descendant".into(),
                            "environment".into(),
                            "oversize".into(),
                            "symlink".into(),
                        ],
                    )]),
                    outputs: vec![output],
                },
            )]),
            cancellation_grace_ms,
            max_source_bytes: 1_048_576,
            max_artifact_bytes: 1_048_576,
        };
        let config = root.join("remote.json");
        fs::write(&config, serde_json::to_vec(&remote).unwrap()).unwrap();
        chmod(&config, 0o600);
        Self {
            _temp: temp,
            endpoint,
            config,
            remote,
            worker,
        }
    }

    fn request(&self, run_id: &str, behavior: &str) -> (SubmitRequest, Vec<u8>) {
        let source = source_tar();
        let mut spec = WorkerJobSpec {
            contract: WORKER_JOB_SPEC_CONTRACT.into(),
            job_id: "test".into(),
            data: BTreeMap::from([("behavior".into(), behavior.into())]),
            outputs: self.remote.allowed_jobs["test"].outputs.clone(),
            binding_sha256: String::new(),
        };
        let binding = BindingInput {
            contract: CONTRACT.into(),
            acora_session_id: "test-session".into(),
            request_key: format!("request-{run_id}"),
            run_id: run_id.into(),
            executor_id: self.remote.executor_id.clone(),
            host_identity_sha256: self.observed_host_identity(),
            endpoint_revision: self.remote.endpoint_revision.clone(),
            endpoint_sha256: self.remote.endpoint_sha256.clone(),
            remote_config_sha256: sha256_file(&self.config).unwrap(),
            worker_contract: self.remote.worker_contract.clone(),
            worker_revision: self.remote.worker_revision.clone(),
            worker_sha256: self.remote.worker_sha256.clone(),
            source_revision: "test-source".into(),
            source_bytes: source.len() as u64,
            source_sha256: terraphim_rlm::managed_job::sha256(&source),
            job_spec_sha256: spec.canonical_sha256(),
            cancellation_grace_ms: self.remote.cancellation_grace_ms,
            artifact_bytes_limit: self.remote.max_artifact_bytes,
        };
        let binding_sha256 = binding.canonical_sha256();
        spec.binding_sha256.clone_from(&binding_sha256);
        (
            SubmitRequest {
                contract: CONTRACT.into(),
                binding,
                binding_sha256,
                job_spec: spec,
            },
            source,
        )
    }

    /// Independent oracle: the length-delimited digest of the identity the endpoint reports.
    fn observed_host_identity(&self) -> String {
        use sha2::{Digest, Sha256};
        let output = self.invoke("identity", b"");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let identity: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let uid = identity["uid"].as_u64().unwrap();
        let mut hasher = Sha256::new();
        for (name, value) in [
            (
                "hostname",
                identity["hostname"].as_str().unwrap().as_bytes().to_vec(),
            ),
            (
                "user",
                identity["user"].as_str().unwrap().as_bytes().to_vec(),
            ),
            ("uid", uid.to_be_bytes().to_vec()),
            (
                "worker_id",
                identity["worker_id"].as_str().unwrap().as_bytes().to_vec(),
            ),
        ] {
            hasher.update((name.len() as u64).to_be_bytes());
            hasher.update(name.as_bytes());
            hasher.update((value.len() as u64).to_be_bytes());
            hasher.update(&value);
        }
        format!("{:x}", hasher.finalize())
    }

    fn invoke(&self, operation: &str, input: &[u8]) -> Output {
        let mut child = Command::new(&self.endpoint)
            .arg("--config")
            .arg(&self.config)
            .arg(operation)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    }

    fn submit(&self, request: &SubmitRequest, source: &[u8]) -> ManagedResponse {
        let mut input = serde_json::to_vec(request).unwrap();
        input.push(b'\n');
        input.extend_from_slice(source);
        let output = self.invoke("submit", &input);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn run_request(request: &SubmitRequest, nonce: Option<&str>) -> RunRequest {
        RunRequest {
            contract: CONTRACT.into(),
            run_id: request.binding.run_id.clone(),
            request_key: request.binding.request_key.clone(),
            binding_sha256: request.binding_sha256.clone(),
            nonce: nonce.map(str::to_owned),
        }
    }

    fn status(&self, request: &SubmitRequest) -> ManagedResponse {
        let record_path = self
            .remote
            .runs_root
            .join(&request.binding.run_id)
            .join("record.json");
        assert!(
            record_path.exists(),
            "missing record at {} (runs={:?})",
            record_path.display(),
            fs::read_dir(&self.remote.runs_root)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect::<Vec<_>>()
        );
        let output = self.invoke(
            "status",
            &serde_json::to_vec(&Self::run_request(request, None)).unwrap(),
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn wait_state(&self, request: &SubmitRequest, states: &[ManagedJobState]) -> ManagedResponse {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let response = self.status(request);
            if states.contains(&response.projection.state) {
                return response;
            }
            // Strict: no test here kills its supervisor, so an unknown state that was not
            // asked for is a false report (for example a status race with supervisor exit).
            assert!(
                !matches!(
                    response.projection.state,
                    ManagedJobState::CompletionUnknown | ManagedJobState::CancellationUnknown
                ),
                "unexpected {:?} while waiting for {states:?}; diagnostic: {:?}",
                response.projection.state,
                response.diagnostic
            );
            assert!(
                Instant::now() < deadline,
                "last state: {:?}; diagnostic: {:?}",
                response.projection.state,
                response.diagnostic
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn arm_pre_spawn(&self, run_id: &str) -> thread::JoinHandle<()> {
        let run_dir = self.remote.runs_root.join(run_id);
        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !run_dir.exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            fs::write(run_dir.join("pre-spawn.block"), b"block").unwrap();
        })
    }

    fn release_pre_spawn(&self, run_id: &str) {
        fs::remove_file(self.remote.runs_root.join(run_id).join("pre-spawn.block")).unwrap();
    }

    /// Collect through the real endpoint, check the frame, then extract and verify the
    /// complete anchored digest chain exactly as a client would.
    fn collect_verified(&self, request: &SubmitRequest) -> (CollectionHeader, Vec<u8>) {
        let output = self.invoke(
            "collect",
            &serde_json::to_vec(&Self::run_request(request, None)).unwrap(),
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let newline = output
            .stdout
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap_or_else(|| {
                panic!(
                    "collect returned no archive frame: {}",
                    String::from_utf8_lossy(&output.stdout)
                )
            });
        let header: CollectionHeader = serde_json::from_slice(&output.stdout[..newline]).unwrap();
        let archive = output.stdout[newline + 1..].to_vec();
        assert_eq!(archive.len() as u64, header.archive_bytes);
        assert_eq!(
            terraphim_rlm::managed_job::sha256(&archive),
            header.archive_sha256
        );
        let extracted = tempfile::tempdir().unwrap();
        let stage = extracted.path().join("evidence");
        extract_evidence_archive(&archive, &stage, self.remote.max_artifact_bytes).unwrap();
        if let Some(anchor) = header.response.completion_sha256.as_deref() {
            verify_evidence_directory(
                &stage,
                anchor,
                &request.binding_sha256,
                self.remote.max_artifact_bytes,
            )
            .unwrap();
        } else {
            let anchor = header
                .response
                .terminal_sha256
                .as_deref()
                .expect("collection response carries a terminal anchor");
            verify_no_spawn_evidence_directory(
                &stage,
                anchor,
                &request.binding_sha256,
                self.remote.max_artifact_bytes,
            )
            .unwrap();
        }
        (header, archive)
    }

    fn wait_record_state(&self, run_id: &str, state: ManagedJobState) {
        let record = self.remote.runs_root.join(run_id).join("record.json");
        let expected = serde_json::to_value(state).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(bytes) = fs::read(&record) {
                let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                if value["state"] == expected {
                    return;
                }
                assert!(Instant::now() < deadline, "last record: {value}",);
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
fn source_tar() -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut builder = tar::Builder::new(&mut bytes);
    let data = b"source\n";
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o600);
    header.set_cksum();
    builder
        .append_data(&mut header, "source/input.txt", Cursor::new(data))
        .unwrap();
    builder.finish().unwrap();
    drop(builder);
    bytes
}

#[test]
fn accepted_receipt_precedes_a_job_beyond_the_submission_deadline() {
    let fixture = Fixture::new();
    let (request, source) = fixture.request("run-long", "long");
    let started = Instant::now();
    let accepted = fixture.submit(&request, &source);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(accepted.projection.state, ManagedJobState::Accepted);
    assert!(!accepted.projection.completed);
    assert!(!fixture.remote.evidence_root.join("run-long").exists());
    let completed = fixture.wait_state(&request, &[ManagedJobState::RemoteCompleted]);
    assert!(completed.projection.completed);
}

#[test]
fn real_exec_failure_is_anchored_without_a_worker_wait_result() {
    let mut fixture = Fixture::new();
    fs::write(&fixture.worker, b"not an executable image\n").unwrap();
    chmod(&fixture.worker, 0o700);
    fixture.remote.worker_sha256 = sha256_file(&fixture.worker).unwrap();
    fs::write(
        &fixture.config,
        serde_json::to_vec(&fixture.remote).unwrap(),
    )
    .unwrap();
    let (mut request, source) = fixture.request("run-exec-fail", "normal");
    request
        .binding
        .worker_sha256
        .clone_from(&fixture.remote.worker_sha256);
    request.binding.remote_config_sha256 = sha256_file(&fixture.config).unwrap();
    request.binding_sha256 = request.binding.canonical_sha256();
    request
        .job_spec
        .binding_sha256
        .clone_from(&request.binding_sha256);
    let accepted = fixture.submit(&request, &source);
    assert_eq!(accepted.projection.state, ManagedJobState::Accepted);
    let failed = fixture.wait_state(&request, &[ManagedJobState::SpawnFailed]);
    assert!(!failed.projection.completed);
    let terminal: serde_json::Value = serde_json::from_slice(
        &fs::read(
            fixture
                .remote
                .evidence_root
                .join("run-exec-fail/terminal.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(terminal["worker_started"], false);
    assert!(terminal["wait_result"].is_null());
    assert_eq!(terminal["spawn_attempted"], true);
}

#[test]
fn cancellation_before_spawn_is_truthful() {
    let fixture = Fixture::new();
    let (request, source) = fixture.request("run-cancel-before", "normal");
    let run_dir = fixture.remote.runs_root.join(&request.binding.run_id);
    let watcher = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !run_dir.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        fs::write(run_dir.join("pre-spawn.block"), b"block").unwrap();
    });
    let accepted = fixture.submit(&request, &source);
    watcher.join().unwrap();
    assert_eq!(accepted.projection.state, ManagedJobState::Accepted);
    let cancel = fixture.invoke(
        "cancel",
        &serde_json::to_vec(&Fixture::run_request(&request, Some("cancel-1"))).unwrap(),
    );
    assert!(cancel.status.success());
    let cancelled: ManagedResponse = serde_json::from_slice(&cancel.stdout).unwrap();
    assert_eq!(
        cancelled.projection.state,
        ManagedJobState::CancelledBeforeSpawn
    );
    assert!(cancelled.worker_pid.is_none() && cancelled.worker_pgid.is_none());
}

#[test]
fn surviving_descendants_are_reported_then_reaped_into_a_cancelled_run() {
    // The grace is long enough for descendants_survived to be observable through status.
    let fixture = Fixture::with_grace(2_000);
    for (run_id, behavior, signals, observe) in [
        (
            "run-slow-term-descendant",
            "slow-term-descendant",
            "signals=TERM",
            true,
        ),
        (
            "run-term-ignoring-descendant",
            "term-ignoring-descendant",
            "signals=TERM,KILL",
            true,
        ),
        ("run-descendant", "descendant", "signals=TERM", false),
    ] {
        let (request, source) = fixture.request(run_id, behavior);
        fixture.submit(&request, &source);
        // First state after the worker leader has been reaped.
        let after_leader = fixture.wait_state(
            &request,
            &[
                ManagedJobState::DescendantsSurvived,
                ManagedJobState::RemoteCompleted,
                ManagedJobState::Cancelled,
            ],
        );
        if observe {
            assert_eq!(
                after_leader.projection.state,
                ManagedJobState::DescendantsSurvived,
                "{behavior}: {:?}",
                after_leader.diagnostic
            );
            assert!(after_leader.projection.accepted);
            assert!(!after_leader.projection.completed);
            assert!(!after_leader.projection.delivered);
            assert_eq!(after_leader.projection.outcome, ManagedOutcome::Unknown);
        }
        let terminal = fixture.wait_state(
            &request,
            &[ManagedJobState::RemoteCompleted, ManagedJobState::Cancelled],
        );
        let pgid = terminal.worker_pgid.expect("owned process group");
        // No test-side kill: the supervisor emptied its own group.
        assert!(
            !process_group_live(pgid),
            "{behavior}: supervisor left owned process group {pgid} alive in {:?}",
            terminal.projection.state
        );
        assert_eq!(
            terminal.projection.state,
            ManagedJobState::Cancelled,
            "{behavior}"
        );
        assert!(!terminal.projection.completed);
        assert_eq!(terminal.projection.outcome, ManagedOutcome::Cancelled);
        let diagnostic = terminal.diagnostic.as_deref().unwrap_or_default();
        assert!(
            diagnostic.starts_with("descendants_survived;")
                && diagnostic.contains(&format!("pgid={pgid};"))
                && diagnostic.ends_with(signals),
            "{behavior}: {diagnostic}"
        );
        let (header, _) = fixture.collect_verified(&request);
        assert_eq!(
            header.response.projection.state,
            ManagedJobState::CancelledDelivered
        );
        assert_eq!(
            header.response.projection.outcome,
            ManagedOutcome::Cancelled
        );
        let evidence = fixture.remote.evidence_root.join(run_id);
        let completion: serde_json::Value =
            serde_json::from_slice(&fs::read(evidence.join("completion.json")).unwrap()).unwrap();
        assert_eq!(completion["state"], "cancelled");
        assert_eq!(completion["outcome"], "cancelled");
        assert_eq!(completion["worker_started"], true);
        assert!(!completion["wait_result"].is_null());
    }
}

fn process_group_live(pgid: i32) -> bool {
    let result = unsafe { libc::kill(-pgid, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[test]
fn managed_admission_rejects_unsafe_run_id_and_wrong_worker_contract_before_paths() {
    for case in ["unsafe_id", "wrong_contract"] {
        let fixture = Fixture::new();
        let (mut request, source) = fixture.request(
            if case == "unsafe_id" {
                "../escape"
            } else {
                "run-contract"
            },
            "normal",
        );
        if case == "wrong_contract" {
            request.job_spec.contract = "terraphim.rlm.worker-job-spec/999".into();
        }
        let mut input = serde_json::to_vec(&request).unwrap();
        input.push(b'\n');
        input.extend_from_slice(&source);
        let output = fixture.invoke("submit", &input);
        assert!(!output.status.success(), "{case} unexpectedly accepted");
        assert!(!fixture.remote.scratch_root.join("escape").exists());
        assert!(!fixture.remote.runs_root.join("run-contract").exists());
    }
}

#[test]
fn managed_worker_receives_exact_closed_environment_and_trusted_source_locator() {
    let fixture = Fixture::new();
    let (request, source) = fixture.request("run-environment", "environment");
    fixture.submit(&request, &source);
    fixture.wait_state(&request, &[ManagedJobState::RemoteCompleted]);
    let text = fs::read_to_string(
        fixture
            .remote
            .evidence_root
            .join("run-environment/reports/result.json"),
    )
    .unwrap();
    let observed: BTreeMap<_, _> = text
        .lines()
        .map(|line| line.split_once('=').unwrap())
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    let expected = BTreeMap::from([
        ("LANG".into(), "C".into()),
        ("LC_ALL".into(), "C".into()),
        (
            "TERRAPHIM_MANAGED_OUTPUT_DIR".into(),
            fixture
                .remote
                .runs_root
                .join("run-environment/worker-output")
                .display()
                .to_string(),
        ),
        (
            "TERRAPHIM_MANAGED_SOURCE_DIR".into(),
            fixture
                .remote
                .source_root
                .join("run-environment")
                .display()
                .to_string(),
        ),
        (
            "TERRAPHIM_MANAGED_JOB_SPEC_SHA256".into(),
            request.binding.job_spec_sha256.clone(),
        ),
        (
            "TERRAPHIM_MANAGED_CARGO_HOME".into(),
            fixture.remote.cargo_home.display().to_string(),
        ),
        (
            "TERRAPHIM_MANAGED_HOME".into(),
            fixture.remote.home.display().to_string(),
        ),
        (
            "TERRAPHIM_MANAGED_TOOLCHAIN_DIR".into(),
            fixture.remote.toolchain_dir.display().to_string(),
        ),
        (
            "TERRAPHIM_MANAGED_CARGO".into(),
            fixture.remote.cargo.path.display().to_string(),
        ),
        (
            "TERRAPHIM_MANAGED_RUSTC".into(),
            fixture.remote.rustc.path.display().to_string(),
        ),
        (
            "TERRAPHIM_MANAGED_RUSTDOC".into(),
            fixture.remote.rustdoc.path.display().to_string(),
        ),
    ]);
    assert_eq!(observed, expected);
    assert_eq!(fixture.remote.scratch_cleanup_owner, "supervisor");
    // The supervisor, as cleanup owner, removed the run's inputs once evidence was durable.
    assert!(!fixture.remote.scratch_root.join("run-environment").exists());
    assert!(!fixture.remote.source_root.join("run-environment").exists());
}

#[test]
fn persisted_spec_is_revalidated_against_the_accepted_digest_before_exec() {
    let fixture = Fixture::new();
    let (request, source) = fixture.request("run-spec-revalidation", "normal");
    let barrier = fixture.arm_pre_spawn(&request.binding.run_id);
    fixture.submit(&request, &source);
    barrier.join().unwrap();
    let mut changed = request.job_spec.clone();
    changed.data.insert("behavior".into(), "long".into());
    fs::write(
        fixture
            .remote
            .runs_root
            .join("run-spec-revalidation/job-spec.json"),
        serde_json::to_vec(&changed).unwrap(),
    )
    .unwrap();
    fixture.release_pre_spawn(&request.binding.run_id);
    let refused = fixture.wait_state(&request, &[ManagedJobState::SpawnRefused]);
    assert!(refused.worker_pid.is_none());
    let terminal: serde_json::Value = serde_json::from_slice(
        &fs::read(
            fixture
                .remote
                .evidence_root
                .join("run-spec-revalidation/terminal.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(terminal["reason_code"], "job_spec_revalidation");
}

#[test]
fn pinned_cargo_rustc_and_rustdoc_digest_changes_are_named_no_spawn_refusals() {
    for tool in ["cargo", "rustc", "rustdoc"] {
        let fixture = Fixture::new();
        let run_id = format!("run-{tool}-digest");
        let (request, source) = fixture.request(&run_id, "normal");
        let barrier = fixture.arm_pre_spawn(&request.binding.run_id);
        fixture.submit(&request, &source);
        barrier.join().unwrap();
        fs::write(
            fixture.remote.toolchain_dir.join("bin").join(tool),
            b"changed\n",
        )
        .unwrap();
        fixture.release_pre_spawn(&request.binding.run_id);
        fixture.wait_record_state(&run_id, ManagedJobState::SpawnRefused);
        let terminal: serde_json::Value = serde_json::from_slice(
            &fs::read(
                fixture
                    .remote
                    .evidence_root
                    .join(&run_id)
                    .join("terminal.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(terminal["reason_code"], format!("{tool}_sha256"));
    }
}

#[test]
fn supervisor_refuses_to_adopt_preexisting_scratch_output_or_evidence_directories() {
    for kind in ["scratch", "output", "evidence"] {
        let fixture = Fixture::new();
        let run_id = format!("run-existing-{kind}");
        let (request, source) = fixture.request(&run_id, "normal");
        let barrier = fixture.arm_pre_spawn(&request.binding.run_id);
        fixture.submit(&request, &source);
        barrier.join().unwrap();
        let path = match kind {
            "scratch" => fixture.remote.scratch_root.join(&run_id),
            "output" => fixture.remote.runs_root.join(&run_id).join("worker-output"),
            _ => fixture
                .remote
                .runs_root
                .join(&run_id)
                .join("evidence-stage"),
        };
        fs::create_dir(&path).unwrap();
        fs::write(path.join("marker"), b"owned elsewhere").unwrap();
        fixture.release_pre_spawn(&request.binding.run_id);
        let terminal = ManagedJobState::SpawnRefused;
        let response = fixture.wait_state(&request, &[terminal]);
        assert!(response.worker_pid.is_none());
        assert_eq!(fs::read(path.join("marker")).unwrap(), b"owned elsewhere");

        // The refusal is anchored no-spawn evidence: collection verifies the chain and
        // the colliding directory is neither adopted nor published.
        let (first, first_archive) = fixture.collect_verified(&request);
        assert_eq!(
            first.response.projection.state,
            ManagedJobState::SpawnRefusalDelivered
        );
        assert!(first.response.terminal_sha256.is_some());
        assert_eq!(fs::read(path.join("marker")).unwrap(), b"owned elsewhere");
        let evidence = fixture.remote.evidence_root.join(&run_id);
        assert!(!evidence.join("marker").exists());
        let terminal: serde_json::Value =
            serde_json::from_slice(&fs::read(evidence.join("terminal.json")).unwrap()).unwrap();
        let reason = match kind {
            "scratch" => "scratch_exists",
            "output" => "output_stage_exists",
            _ => "evidence_stage_exists",
        };
        assert_eq!(terminal["reason_code"], reason);
        assert_eq!(terminal["worker_started"], false);
        assert_eq!(terminal["spawn_attempted"], false);

        // A lost collection response is retryable: the same anchored archive is re-served.
        let (second, second_archive) = fixture.collect_verified(&request);
        assert_eq!(second_archive, first_archive);
        assert_eq!(second.archive_sha256, first.archive_sha256);
        assert_eq!(
            second.response.projection.state,
            ManagedJobState::SpawnRefusalDelivered
        );
    }
}

#[test]
fn cancel_before_spawn_does_not_adopt_a_preexisting_evidence_stage() {
    let fixture = Fixture::new();
    let run_id = "run-cancel-existing-evidence";
    let (request, source) = fixture.request(run_id, "normal");
    let barrier = fixture.arm_pre_spawn(run_id);
    fixture.submit(&request, &source);
    barrier.join().unwrap();
    let planted = fixture.remote.runs_root.join(run_id).join("evidence-stage");
    fs::create_dir(&planted).unwrap();
    fs::write(planted.join("marker"), b"owned elsewhere").unwrap();
    let cancel = fixture.invoke(
        "cancel",
        &serde_json::to_vec(&Fixture::run_request(&request, Some("cancel-planted"))).unwrap(),
    );
    assert!(cancel.status.success());
    let cancelled: ManagedResponse = serde_json::from_slice(&cancel.stdout).unwrap();
    assert_eq!(
        cancelled.projection.state,
        ManagedJobState::CancelledBeforeSpawn
    );
    let (header, _) = fixture.collect_verified(&request);
    assert_eq!(
        header.response.projection.state,
        ManagedJobState::CancelledDelivered
    );
    assert_eq!(
        fs::read(planted.join("marker")).unwrap(),
        b"owned elsewhere"
    );
    assert!(
        !fixture
            .remote
            .evidence_root
            .join(run_id)
            .join("marker")
            .exists()
    );
}

#[test]
fn completed_collection_is_idempotent_and_reserves_the_same_verified_archive() {
    let fixture = Fixture::new();
    let (request, source) = fixture.request("run-collect-twice", "normal");
    fixture.submit(&request, &source);
    fixture.wait_state(&request, &[ManagedJobState::RemoteCompleted]);
    let (first, first_archive) = fixture.collect_verified(&request);
    assert_eq!(first.response.projection.state, ManagedJobState::Completed);
    let (second, second_archive) = fixture.collect_verified(&request);
    assert_eq!(second_archive, first_archive);
    assert_eq!(second.archive_sha256, first.archive_sha256);
    assert_eq!(second.response.projection.state, ManagedJobState::Completed);
    assert_eq!(
        second.response.completion_sha256,
        first.response.completion_sha256
    );
}

#[test]
fn managed_collection_is_nofollow_and_enforces_each_output_max_bytes() {
    for behavior in ["symlink", "oversize"] {
        let fixture = Fixture::new();
        let run_id = format!("run-{behavior}-output");
        let (request, source) = fixture.request(&run_id, behavior);
        fixture.submit(&request, &source);
        fixture.wait_state(&request, &[ManagedJobState::RemoteCompleted]);
        let evidence = fixture.remote.evidence_root.join(&run_id);
        assert!(!evidence.join("reports/result.json").exists());
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(evidence.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(
            manifest["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["name"] == "reports/result.json")
                .unwrap()["presence"],
            "rejected_non_regular_link_or_oversized"
        );
    }
}

#[test]
fn protected_config_rejects_duplicate_output_names_and_relative_paths() {
    for duplicate_kind in ["name", "path"] {
        let mut fixture = Fixture::new();
        let outputs = &mut fixture.remote.allowed_jobs.get_mut("test").unwrap().outputs;
        let mut duplicate = outputs[0].clone();
        if duplicate_kind == "name" {
            duplicate.relative_path = "reports/other.json".into();
        } else {
            duplicate.name = "other-report".into();
        }
        outputs.push(duplicate);
        fs::write(
            &fixture.config,
            serde_json::to_vec(&fixture.remote).unwrap(),
        )
        .unwrap();
        let output = fixture.invoke("identity", b"");
        assert!(!output.status.success());
        let expected = if duplicate_kind == "name" {
            "duplicate output name"
        } else {
            "duplicate output relative path"
        };
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn submit_output(fixture: &Fixture, request: &SubmitRequest, source: &[u8]) -> Output {
    let mut input = serde_json::to_vec(request).unwrap();
    input.push(b'\n');
    input.extend_from_slice(source);
    fixture.invoke("submit", &input)
}

fn rebind(request: &mut SubmitRequest) {
    request.binding_sha256 = request.binding.canonical_sha256();
    request
        .job_spec
        .binding_sha256
        .clone_from(&request.binding_sha256);
}

#[test]
fn submit_refuses_a_preexisting_source_directory_without_touching_it() {
    let fixture = Fixture::new();
    let (request, source) = fixture.request("run-source-collision", "normal");
    let planted = fixture.remote.source_root.join(&request.binding.run_id);
    fs::create_dir_all(&planted).unwrap();
    fs::write(planted.join("marker"), b"not owned by the submission").unwrap();
    let output = submit_output(&fixture, &request, &source);
    assert!(
        !output.status.success(),
        "submit adopted a pre-existing source directory: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        fs::read(planted.join("marker")).unwrap(),
        b"not owned by the submission",
        "the colliding source directory must be left untouched"
    );
    assert_eq!(fs::read_dir(&planted).unwrap().count(), 1);
    assert!(
        !fixture
            .remote
            .runs_root
            .join(&request.binding.run_id)
            .exists(),
        "a refused submission must not leave a run record"
    );
}

type BindingMutation = fn(&mut BindingInput, &RemoteManagedConfig);

#[test]
fn submit_refuses_binding_controls_that_differ_from_the_protected_config() {
    let fixture = Fixture::new();
    let cases: [(&str, BindingMutation); 3] = [
        ("smaller grace", |b, c| {
            b.cancellation_grace_ms = c.cancellation_grace_ms - 1
        }),
        ("larger grace", |b, c| {
            b.cancellation_grace_ms = c.cancellation_grace_ms + 1
        }),
        ("smaller artifact limit", |b, c| {
            b.artifact_bytes_limit = c.max_artifact_bytes - 1
        }),
    ];
    for (index, (label, mutate)) in cases.into_iter().enumerate() {
        let run_id = format!("run-binding-control-{index}");
        let (mut request, source) = fixture.request(&run_id, "normal");
        mutate(&mut request.binding, &fixture.remote);
        rebind(&mut request);
        let output = submit_output(&fixture, &request, &source);
        assert!(
            !output.status.success(),
            "{label}: accepted a binding whose controls the endpoint does not enforce: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("binding control"),
            "{label}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !fixture.remote.runs_root.join(&run_id).exists(),
            "{label}: refused submission left a run record"
        );
    }
    // The exactly-bound controls are still accepted.
    let (request, source) = fixture.request("run-binding-control-exact", "normal");
    let accepted = fixture.submit(&request, &source);
    assert_eq!(accepted.run_id, request.binding.run_id);
}

#[test]
fn protected_config_reserves_supervisor_evidence_names_and_nested_output_paths() {
    let reserved = [
        "stdout.log",
        "stderr.log",
        "manifest.json",
        "completion.json",
        "terminal.json",
    ];
    let mut cases: Vec<(String, OutputDeclaration, &str)> = Vec::new();
    for (index, name) in reserved.iter().enumerate() {
        cases.push((
            format!("reserved name {name}"),
            OutputDeclaration {
                name: (*name).into(),
                relative_path: format!("extra/{index}.json"),
                required_on_success: false,
                max_bytes: 1024,
            },
            "supervisor-owned evidence",
        ));
        cases.push((
            format!("reserved path {name}"),
            OutputDeclaration {
                name: format!("extra-{index}"),
                relative_path: (*name).into(),
                required_on_success: false,
                max_bytes: 1024,
            },
            "supervisor-owned evidence",
        ));
        cases.push((
            format!("reserved path prefix {name}"),
            OutputDeclaration {
                name: format!("nested-{index}"),
                relative_path: format!("{name}/inner.json"),
                required_on_success: false,
                max_bytes: 1024,
            },
            "supervisor-owned evidence",
        ));
    }
    for (label, relative_path) in [
        (
            "output nested under another output",
            "reports/result.json/child",
        ),
        ("output that is another output's directory", "reports"),
    ] {
        cases.push((
            label.into(),
            OutputDeclaration {
                name: "overlapping".into(),
                relative_path: relative_path.into(),
                required_on_success: false,
                max_bytes: 1024,
            },
            "nested output path",
        ));
    }
    for (label, extra, expected) in cases {
        let mut fixture = Fixture::new();
        fixture
            .remote
            .allowed_jobs
            .get_mut("test")
            .unwrap()
            .outputs
            .push(extra);
        fs::write(
            &fixture.config,
            serde_json::to_vec(&fixture.remote).unwrap(),
        )
        .unwrap();
        let output = fixture.invoke("identity", b"");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{label}: config was accepted");
        assert!(stderr.contains(expected), "{label}: {stderr}");
    }
}

#[test]
fn submit_refuses_a_host_identity_the_endpoint_did_not_observe() {
    let fixture = Fixture::new();
    let (mut request, source) = fixture.request("run-false-host", "normal");
    request.binding.host_identity_sha256 = "ff".repeat(32);
    rebind(&mut request);
    let output = submit_output(&fixture, &request, &source);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "accepted a host identity the endpoint did not observe: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(stderr.contains("host identity mismatch"), "{stderr}");
    assert!(!fixture.remote.runs_root.join("run-false-host").exists());
    let (request, source) = fixture.request("run-observed-host", "normal");
    assert_eq!(
        fixture.submit(&request, &source).run_id,
        "run-observed-host"
    );
}

#[test]
fn admission_and_spawn_revalidation_accept_the_same_optional_data_keys() {
    // A permitted data key the request does not use is optional at admission; the
    // supervisor's pre-exec revalidation must apply the same rule, not refuse the run.
    let mut fixture = Fixture::new();
    fixture
        .remote
        .allowed_jobs
        .get_mut("test")
        .unwrap()
        .permitted_data
        .insert("profile".into(), vec!["dev".into()]);
    fs::write(
        &fixture.config,
        serde_json::to_vec(&fixture.remote).unwrap(),
    )
    .unwrap();
    let (request, source) = fixture.request("run-optional-data-key", "normal");
    let accepted = fixture.submit(&request, &source);
    assert_eq!(accepted.run_id, "run-optional-data-key");
    let completed = fixture.wait_state(&request, &[ManagedJobState::RemoteCompleted]);
    assert_eq!(completed.projection.state, ManagedJobState::RemoteCompleted);
}

fn lexists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

#[test]
fn supervisor_removes_run_inputs_once_evidence_is_durable_whatever_the_outcome() {
    let fixture = Fixture::with_grace(500);
    // Adjacent, non-run state under both roots must survive every cleanup.
    let neighbours = [
        fixture.remote.scratch_root.join("neighbour"),
        fixture.remote.source_root.join("neighbour"),
    ];
    for neighbour in &neighbours {
        fs::create_dir(neighbour).unwrap();
        fs::write(neighbour.join("keep"), b"adjacent work").unwrap();
    }
    for (run_id, behavior, cancel, expected) in [
        (
            "run-clean-pass",
            "normal",
            false,
            ManagedJobState::RemoteCompleted,
        ),
        (
            "run-clean-fail",
            "fail",
            false,
            ManagedJobState::RemoteCompleted,
        ),
        (
            "run-clean-cancel",
            "blocked",
            true,
            ManagedJobState::Cancelled,
        ),
        (
            "run-clean-descendant",
            "term-ignoring-descendant",
            false,
            ManagedJobState::Cancelled,
        ),
    ] {
        let (request, source) = fixture.request(run_id, behavior);
        fixture.submit(&request, &source);
        if cancel {
            fixture.wait_state(&request, &[ManagedJobState::Running]);
            let residue = fixture
                .remote
                .scratch_root
                .join(run_id)
                .join("target/debug/residue.bin");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !residue.exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(residue.exists(), "{behavior}: worker wrote no build output");
            let cancel = fixture.invoke(
                "cancel",
                &serde_json::to_vec(&Fixture::run_request(&request, Some("cancel-clean"))).unwrap(),
            );
            assert!(cancel.status.success());
        }
        // The terminal state is published only after the inputs are gone, so the first
        // status that reports it must already observe their absence.
        let terminal = fixture.wait_state(&request, &[expected]);
        assert_eq!(terminal.projection.state, expected, "{behavior}");
        assert!(
            !lexists(&fixture.remote.scratch_root.join(run_id)),
            "{behavior}: scratch (with build output) retained after {expected:?}"
        );
        assert!(
            !lexists(&fixture.remote.source_root.join(run_id)),
            "{behavior}: source copy retained after {expected:?}"
        );
        // Evidence is untouched by cleanup and still collectible.
        let (header, _) = fixture.collect_verified(&request);
        assert!(header.response.projection.delivered, "{behavior}");
    }
    for neighbour in &neighbours {
        assert_eq!(fs::read(neighbour.join("keep")).unwrap(), b"adjacent work");
    }
}

#[test]
fn failed_input_cleanup_is_reported_without_changing_the_outcome() {
    let fixture = Fixture::new();
    let run_id = "run-unremovable";
    let (request, source) = fixture.request(run_id, "unremovable");
    fixture.submit(&request, &source);
    let terminal = fixture.wait_state(&request, &[ManagedJobState::RemoteCompleted]);
    assert_eq!(terminal.projection.outcome, ManagedOutcome::Passed);
    let diagnostic = terminal.diagnostic.clone().unwrap_or_default();
    assert!(
        diagnostic.contains("input_cleanup_failed=scratch"),
        "cleanup failure not reported: {diagnostic:?}"
    );
    let locked = fixture
        .remote
        .scratch_root
        .join(run_id)
        .join("target/locked");
    assert!(
        locked.join("entry").exists(),
        "the unremovable path is left for inspection"
    );
    // The source copy is independent of the scratch failure and is still removed.
    assert!(!lexists(&fixture.remote.source_root.join(run_id)));
    let (header, _) = fixture.collect_verified(&request);
    assert_eq!(header.response.projection.outcome, ManagedOutcome::Passed);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn cleanup_never_removes_a_directory_installed_at_the_run_path_after_creation() {
    let fixture = Fixture::new();
    let run_id = "run-replaced-source";
    let (request, source) = fixture.request(run_id, "long");
    fixture.submit(&request, &source);
    fixture.wait_state(&request, &[ManagedJobState::Running]);
    // Replace the exclusively created source directory with a same-uid directory.
    let path = fixture.remote.source_root.join(run_id);
    let moved = fixture.remote.source_root.join("moved-original");
    fs::rename(&path, &moved).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("marker"), b"not this run's").unwrap();
    let terminal = fixture.wait_state(&request, &[ManagedJobState::RemoteCompleted]);
    assert_eq!(terminal.projection.outcome, ManagedOutcome::Passed);
    assert_eq!(fs::read(path.join("marker")).unwrap(), b"not this run's");
    let diagnostic = terminal.diagnostic.unwrap_or_default();
    assert!(
        diagnostic.contains("source:identity"),
        "replacement not reported: {diagnostic:?}"
    );
    assert!(moved.is_dir(), "the moved original is never followed");
    assert!(!lexists(
        &fixture
            .remote
            .source_root
            .join(format!(".removing-{run_id}"))
    ));
    // Scratch was created by this run and is still removed.
    assert!(!lexists(&fixture.remote.scratch_root.join(run_id)));
}
