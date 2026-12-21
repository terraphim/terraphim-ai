#![cfg(feature = "managed-remote")]

use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use terraphim_rlm::error::RlmError;
use terraphim_rlm::managed_job::config::{
    Authentication, LOCAL_CONFIG_CONTRACT, LocalManagedConfig, QualifiedFile,
    REMOTE_CONFIG_CONTRACT, sha256_file,
};
use terraphim_rlm::managed_job::{
    BindingInput, CONTRACT, EvidenceManifest, ManagedJobClient, ManagedJobState, ManagedOutcome,
    ManagedResponse, OutputDeclaration, RemoteManagedConfig, RunRequest, SubmitRequest,
    WORKER_JOB_SPEC_CONTRACT, WorkerJobSpec, sha256,
};

const WORKER: &str = r#"#!/bin/sh
set -eu
spec=$2
out=$TERRAPHIM_MANAGED_OUTPUT_DIR
if /usr/bin/grep -q '"behavior":"long"' "$spec"; then
  /bin/sleep 3
elif /usr/bin/grep -q '"behavior":"blocked"' "$spec"; then
  trap '' TERM
  /bin/sleep 20
elif /usr/bin/grep -q '"behavior":"descendant"' "$spec"; then
  /bin/sleep 20 &
  exit 0
elif /usr/bin/grep -q '"behavior":"slow-term-descendant"' "$spec"; then
  (trap '/bin/sleep 1; exit 0' TERM; while :; do /bin/sleep 0.1; done) &
  exit 0
elif /usr/bin/grep -q '"behavior":"term-ignoring-descendant"' "$spec"; then
  (trap '' TERM; exec /bin/sleep 20) &
  exit 0
fi
/bin/mkdir -p "$out/reports"
printf '%s\n' '{"ok":true}' > "$out/reports/result.json"
"#;

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    sshd: Child,
    sshd_log: PathBuf,
    port: u16,
    local: LocalManagedConfig,
    remote: RemoteManagedConfig,
    remote_config: PathBuf,
    worker: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with_grace(600)
    }

    fn with_grace(cancellation_grace_ms: u64) -> Self {
        let temp = tempfile::tempdir().expect("create isolated ssh fixture");
        let root = fs::canonicalize(temp.path()).expect("canonical fixture root");
        chmod(&root, 0o700);

        let endpoint = root.join("terraphim_rlm_remote");
        fs::copy(env!("CARGO_BIN_EXE_terraphim_rlm_remote"), &endpoint)
            .expect("install real remote endpoint");
        chmod(&endpoint, 0o700);
        let worker = root.join("pinned-worker.sh");
        fs::write(&worker, WORKER).expect("write pinned worker");
        chmod(&worker, 0o700);
        for directory in [
            "runs",
            "sources",
            "scratch",
            "evidence",
            "collected",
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

        let host_key = root.join("host_ed25519");
        let client_key = root.join("client_ed25519");
        keygen(&host_key);
        keygen(&client_key);
        let authorized_keys = root.join("authorized_keys");
        fs::copy(client_key.with_extension("pub"), &authorized_keys).unwrap();
        chmod(&authorized_keys, 0o600);

        let port = unused_port();
        let host_public = fs::read_to_string(host_key.with_extension("pub")).unwrap();
        let mut host_fields = host_public.split_whitespace();
        let host_kind = host_fields.next().expect("host key kind");
        let host_body = host_fields.next().expect("host key body");
        let known_hosts = root.join("known_hosts");
        fs::write(
            &known_hosts,
            format!("[127.0.0.1]:{port} {host_kind} {host_body}\n"),
        )
        .unwrap();
        chmod(&known_hosts, 0o600);

        let user = std::env::var("USER").expect("USER must identify the ssh login");
        let sshd_config = root.join("sshd_config");
        let pid_file = root.join("sshd.pid");
        fs::write(
            &sshd_config,
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nAuthorizedKeysFile {}\nPubkeyAuthentication yes\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\nStrictModes no\nPermitRootLogin no\nAllowUsers {user}\nUseDNS no\nPrintMotd no\nPermitUserEnvironment no\nLogLevel VERBOSE\n",
                host_key.display(),
                pid_file.display(),
                authorized_keys.display(),
            ),
        )
        .unwrap();
        chmod(&sshd_config, 0o600);
        let sshd_log = root.join("sshd.log");
        let log = fs::File::create(&sshd_log).unwrap();
        let mut sshd = Command::new("/usr/sbin/sshd")
            .args(["-D", "-e", "-f"])
            .arg(&sshd_config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap_or_else(|error| panic!("sshd is required for managed_job_ssh: {error}"));
        wait_for_sshd(&mut sshd, port, &sshd_log);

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
            worker_id: "ssh-test-worker".into(),
            executor_id: "ssh-test-executor".into(),
            runs_root: root.join("runs"),
            source_root: root.join("sources"),
            scratch_root: root.join("scratch"),
            evidence_root: root.join("evidence"),
            endpoint: endpoint.clone(),
            endpoint_revision: "ssh-test-endpoint".into(),
            endpoint_sha256: sha256_file(&endpoint).unwrap(),
            worker: worker.clone(),
            worker_contract: WORKER_JOB_SPEC_CONTRACT.into(),
            worker_revision: "ssh-test-worker-script".into(),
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
                terraphim_rlm::managed_job::config::AllowedJob {
                    job_id: "test".into(),
                    permitted_data: BTreeMap::from([(
                        "behavior".into(),
                        vec![
                            "normal".into(),
                            "long".into(),
                            "blocked".into(),
                            "descendant".into(),
                            "slow-term-descendant".into(),
                            "term-ignoring-descendant".into(),
                        ],
                    )]),
                    outputs: vec![output],
                },
            )]),
            cancellation_grace_ms,
            max_source_bytes: 1_048_576,
            max_artifact_bytes: 1_048_576,
        };
        let remote_config = root.join("remote.json");
        fs::write(&remote_config, serde_json::to_vec(&remote).unwrap()).unwrap();
        chmod(&remote_config, 0o600);

        let ssh = PathBuf::from("/usr/bin/ssh");
        let local = LocalManagedConfig {
            contract: LOCAL_CONFIG_CONTRACT.into(),
            executor_id: remote.executor_id.clone(),
            ssh_binary: ssh.clone(),
            ssh_binary_sha256: sha256_file(&ssh).unwrap(),
            destination: "127.0.0.1".into(),
            port,
            user: user.clone(),
            known_hosts: known_hosts.clone(),
            known_hosts_sha256: sha256_file(&known_hosts).unwrap(),
            authentication: Authentication::IdentityFile {
                identity_file: client_key,
            },
            remote_endpoint: endpoint,
            remote_config: remote_config.clone(),
            expected_hostname: hostname(),
            expected_user: user,
            expected_uid: unsafe { libc::geteuid() },
            expected_worker_id: remote.worker_id.clone(),
            expected_endpoint_revision: remote.endpoint_revision.clone(),
            expected_endpoint_sha256: remote.endpoint_sha256.clone(),
            expected_remote_config_sha256: sha256_file(&remote_config).unwrap(),
            expected_worker_revision: remote.worker_revision.clone(),
            expected_worker_sha256: remote.worker_sha256.clone(),
            operation_timeout_ms: 5_000,
            max_response_bytes: 1_048_576,
        };
        ManagedJobClient::new(local.clone()).expect("validate real SSH client route");

        Self {
            _temp: temp,
            root,
            sshd,
            sshd_log,
            port,
            local,
            remote,
            remote_config,
            worker,
        }
    }

    fn client(&self) -> ManagedJobClient {
        ManagedJobClient::new(self.local.clone()).unwrap()
    }

    fn client_with(&self, port: u16, timeout_ms: u64) -> ManagedJobClient {
        let mut local = self.local.clone();
        local.port = port;
        local.operation_timeout_ms = timeout_ms;
        ManagedJobClient::new(local).unwrap()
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
            acora_session_id: "ssh-test-session".into(),
            request_key: format!("request-{run_id}"),
            run_id: run_id.into(),
            executor_id: self.remote.executor_id.clone(),
            host_identity_sha256: pinned_host_identity(&self.local),
            endpoint_revision: self.remote.endpoint_revision.clone(),
            endpoint_sha256: self.remote.endpoint_sha256.clone(),
            remote_config_sha256: sha256_file(&self.remote_config).unwrap(),
            worker_contract: self.remote.worker_contract.clone(),
            worker_revision: self.remote.worker_revision.clone(),
            worker_sha256: self.remote.worker_sha256.clone(),
            source_revision: "ssh-test-source".into(),
            source_bytes: source.len() as u64,
            source_sha256: sha256(&source),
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

    fn run_request(request: &SubmitRequest, nonce: Option<&str>) -> RunRequest {
        RunRequest {
            contract: CONTRACT.into(),
            run_id: request.binding.run_id.clone(),
            request_key: request.binding.request_key.clone(),
            binding_sha256: request.binding_sha256.clone(),
            nonce: nonce.map(str::to_owned),
        }
    }

    fn arm_pre_spawn(&self, run_id: &str) -> thread::JoinHandle<()> {
        let run_dir = self.remote.runs_root.join(run_id);
        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !run_dir.exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            assert!(run_dir.exists(), "run directory never appeared");
            fs::write(run_dir.join("pre-spawn.block"), b"blocked").unwrap();
        })
    }

    async fn wait_state(
        &self,
        request: &SubmitRequest,
        states: &[ManagedJobState],
    ) -> ManagedResponse {
        let client = self.client();
        let run = Self::run_request(request, None);
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let response = client.status(&run).await.unwrap_or_else(|error| {
                panic!(
                    "status failed via pinned SSH route: {error}; sshd log: {}",
                    self.log()
                )
            });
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
                "timed out in {:?} (diagnostic: {:?}); sshd log: {}",
                response.projection.state,
                response.diagnostic,
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }

    fn wait_record_state(&self, run_id: &str, state: ManagedJobState) {
        let record = self.remote.runs_root.join(run_id).join("record.json");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(bytes) = fs::read(&record) {
                let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                if value["state"] == serde_json::to_value(state).unwrap() {
                    return;
                }
            }
            assert!(Instant::now() < deadline, "record did not reach {state:?}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.sshd_log).unwrap_or_default()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.sshd.kill();
        let _ = self.sshd.wait();
    }
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn keygen(path: &Path) {
    let output = Command::new("/usr/bin/ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(path)
        .output()
        .unwrap_or_else(|error| panic!("ssh-keygen is required: {error}"));
    assert!(
        output.status.success(),
        "ssh-keygen failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    chmod(path, 0o600);
}

fn unused_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn wait_for_sshd(sshd: &mut Child, port: u16, log: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        if let Some(status) = sshd.try_wait().unwrap() {
            panic!(
                "isolated sshd exited with {status}; this suite must not skip: {}",
                fs::read_to_string(log).unwrap_or_default()
            );
        }
        assert!(
            Instant::now() < deadline,
            "isolated sshd did not listen; this suite must not skip: {}",
            fs::read_to_string(log).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn hostname() -> String {
    let mut buffer = [0_i8; 256];
    assert_eq!(
        unsafe { libc::gethostname(buffer.as_mut_ptr(), buffer.len()) },
        0
    );
    let bytes: Vec<u8> = buffer
        .iter()
        .take_while(|byte| **byte != 0)
        .map(|byte| *byte as u8)
        .collect();
    String::from_utf8(bytes).unwrap()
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

#[tokio::test]
async fn unreachable_loopback_host_has_no_fallback() {
    let fixture = Fixture::new();
    let unreachable = fixture.client_with(unused_port(), 1_000);
    let error = unreachable.identity().await.unwrap_err();
    assert!(
        matches!(error, RlmError::ManagedTransport { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn changed_worker_digest_is_refused_before_spawn() {
    let fixture = Fixture::new();
    fixture.client().identity().await.unwrap();
    let (request, source) = fixture.request("ssh-digest-change", "normal");
    let barrier = fixture.arm_pre_spawn(&request.binding.run_id);
    let accepted = fixture.client().submit(&request, &source).await.unwrap();
    barrier.join().unwrap();
    assert_eq!(accepted.projection.state, ManagedJobState::Accepted);
    fs::write(
        &fixture.worker,
        format!("{WORKER}\n# changed after acceptance\n"),
    )
    .unwrap();
    chmod(&fixture.worker, 0o700);
    fs::remove_file(
        fixture
            .remote
            .runs_root
            .join(&request.binding.run_id)
            .join("pre-spawn.block"),
    )
    .unwrap();
    fixture.wait_record_state(&request.binding.run_id, ManagedJobState::SpawnRefused);
    fs::write(&fixture.worker, WORKER).unwrap();
    chmod(&fixture.worker, 0o700);
    let refused = fixture
        .wait_state(&request, &[ManagedJobState::SpawnRefused])
        .await;
    assert!(refused.worker_pid.is_none() && refused.worker_pgid.is_none());
    let terminal: serde_json::Value = serde_json::from_slice(
        &fs::read(
            fixture
                .remote
                .evidence_root
                .join(&request.binding.run_id)
                .join("terminal.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(terminal["worker_started"], false);
    assert_eq!(terminal["spawn_attempted"], false);
    assert_eq!(terminal["reason_code"], "worker_sha256");
}

#[tokio::test]
async fn lost_cancel_response_reconciles_through_status() {
    let fixture = Fixture::new();
    let (request, source) = fixture.request("ssh-lost-cancel", "blocked");
    fixture.client().submit(&request, &source).await.unwrap();
    fixture
        .wait_state(&request, &[ManagedJobState::Running])
        .await;
    let lossy = fixture.client_with(fixture.port, 250);
    let cancel = Fixture::run_request(&request, Some("lost-response"));
    let error = lossy.cancel(&cancel).await.unwrap_err();
    assert!(
        matches!(error, RlmError::ManagedCancellationUnknown { .. }),
        "{error:?}"
    );
    let reconciled = fixture
        .wait_state(&request, &[ManagedJobState::Cancelled])
        .await;
    assert_eq!(reconciled.projection.state, ManagedJobState::Cancelled);
}

#[tokio::test]
async fn cancellation_before_spawn_is_anchored() {
    let fixture = Fixture::new();
    let (request, source) = fixture.request("ssh-cancel-before", "normal");
    let barrier = fixture.arm_pre_spawn(&request.binding.run_id);
    fixture.client().submit(&request, &source).await.unwrap();
    barrier.join().unwrap();
    let cancel = fixture
        .client()
        .cancel(&Fixture::run_request(&request, Some("before-spawn")))
        .await
        .unwrap();
    assert_eq!(
        cancel.projection.state,
        ManagedJobState::CancelledBeforeSpawn
    );
    assert!(cancel.worker_pid.is_none() && cancel.worker_pgid.is_none());
}

#[tokio::test]
async fn descendant_survival_is_reported_truthfully() {
    // The grace is long enough for descendants_survived to be observable through status.
    let fixture = Fixture::with_grace(2_000);
    for (run_id, behavior, signals) in [
        (
            "ssh-slow-term-descendant",
            "slow-term-descendant",
            "signals=TERM",
        ),
        (
            "ssh-term-ignoring-descendant",
            "term-ignoring-descendant",
            "signals=TERM,KILL",
        ),
    ] {
        let (request, source) = fixture.request(run_id, behavior);
        fixture.client().submit(&request, &source).await.unwrap();
        let after_leader = fixture
            .wait_state(
                &request,
                &[
                    ManagedJobState::DescendantsSurvived,
                    ManagedJobState::RemoteCompleted,
                    ManagedJobState::Cancelled,
                ],
            )
            .await;
        assert_eq!(
            after_leader.projection.state,
            ManagedJobState::DescendantsSurvived,
            "{behavior}: {:?}",
            after_leader.diagnostic
        );
        assert!(!after_leader.projection.completed && !after_leader.projection.delivered);
        assert_eq!(after_leader.projection.outcome, ManagedOutcome::Unknown);
        let terminal = fixture
            .wait_state(
                &request,
                &[ManagedJobState::RemoteCompleted, ManagedJobState::Cancelled],
            )
            .await;
        let pgid = terminal.worker_pgid.expect("owned process group");
        // No test-side kill: the supervisor emptied its own group.
        let live = unsafe { libc::kill(-pgid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
        assert!(
            !live,
            "{behavior}: supervisor left owned process group {pgid} alive in {:?}",
            terminal.projection.state
        );
        assert_eq!(
            terminal.projection.state,
            ManagedJobState::Cancelled,
            "{behavior}"
        );
        assert_eq!(terminal.projection.outcome, ManagedOutcome::Cancelled);
        let diagnostic = terminal.diagnostic.as_deref().unwrap_or_default();
        assert!(
            diagnostic.starts_with("descendants_survived;")
                && diagnostic.contains(&format!("pgid={pgid};"))
                && diagnostic.ends_with(signals),
            "{behavior}: {diagnostic}"
        );
        let destination = fixture.root.join(format!("collected/{run_id}.tar"));
        let collected = fixture
            .client()
            .collect(&Fixture::run_request(&request, None), &destination)
            .await
            .unwrap();
        assert_eq!(
            collected.response.projection.state,
            ManagedJobState::CancelledDelivered
        );
        assert_eq!(
            collected.response.projection.outcome,
            ManagedOutcome::Cancelled
        );
    }
}

#[tokio::test]
async fn lost_collection_response_is_retryable_with_the_same_verified_archive() {
    let fixture = Fixture::new();
    let (request, source) = fixture.request("ssh-collect-twice", "normal");
    fixture.client().submit(&request, &source).await.unwrap();
    fixture
        .wait_state(&request, &[ManagedJobState::RemoteCompleted])
        .await;
    let run = Fixture::run_request(&request, None);
    let first_path = fixture.root.join("collected/first.tar");
    let second_path = fixture.root.join("collected/second.tar");
    let first = fixture.client().collect(&run, &first_path).await.unwrap();
    // The caller retries as if the first response had been lost in transport.
    let second = fixture.client().collect(&run, &second_path).await.unwrap();
    assert_eq!(first.response.projection.state, ManagedJobState::Completed);
    assert_eq!(second.response.projection.state, ManagedJobState::Completed);
    assert_eq!(second.archive_sha256, first.archive_sha256);
    assert_eq!(
        fs::read(&second_path).unwrap(),
        fs::read(&first_path).unwrap()
    );
    assert_eq!(
        second.response.completion_sha256,
        first.response.completion_sha256
    );
}

#[tokio::test]
async fn cancelling_one_job_does_not_touch_its_neighbour() {
    let fixture = Fixture::new();
    let (victim, victim_source) = fixture.request("ssh-neighbour-victim", "blocked");
    let (neighbour, neighbour_source) = fixture.request("ssh-neighbour-safe", "long");
    fixture
        .client()
        .submit(&victim, &victim_source)
        .await
        .unwrap();
    fixture
        .client()
        .submit(&neighbour, &neighbour_source)
        .await
        .unwrap();
    let victim_running = fixture
        .wait_state(&victim, &[ManagedJobState::Running])
        .await;
    let neighbour_running = fixture
        .wait_state(&neighbour, &[ManagedJobState::Running])
        .await;
    assert_ne!(victim_running.worker_pgid, neighbour_running.worker_pgid);
    let cancelled = fixture
        .client()
        .cancel(&Fixture::run_request(&victim, Some("isolated-cancel")))
        .await
        .unwrap();
    assert_eq!(cancelled.projection.state, ManagedJobState::Cancelled);
    let still_safe = fixture
        .client()
        .status(&Fixture::run_request(&neighbour, None))
        .await
        .unwrap();
    assert!(matches!(
        still_safe.projection.state,
        ManagedJobState::Running | ManagedJobState::RemoteCompleted
    ));
    let completed = fixture
        .wait_state(&neighbour, &[ManagedJobState::RemoteCompleted])
        .await;
    assert!(completed.projection.completed);
}

#[tokio::test]
async fn coordinated_artifact_and_manifest_tampering_is_not_published() {
    let fixture = Fixture::new();
    let (request, source) = fixture.request("ssh-tamper", "normal");
    fixture.client().submit(&request, &source).await.unwrap();
    fixture
        .wait_state(&request, &[ManagedJobState::RemoteCompleted])
        .await;
    let evidence = fixture.remote.evidence_root.join(&request.binding.run_id);
    let artifact = evidence.join("reports/result.json");
    let tampered = b"{\"ok\":false,\"tampered\":true}\n";
    fs::write(&artifact, tampered).unwrap();
    let manifest_path = evidence.join("manifest.json");
    let mut manifest: EvidenceManifest =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let entry = manifest
        .entries
        .iter_mut()
        .find(|entry| entry.name == "reports/result.json")
        .unwrap();
    entry.bytes = tampered.len() as u64;
    entry.sha256 = sha256(tampered);
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

    let destination = fixture.root.join("collected/tampered.tar");
    let error = fixture
        .client()
        .collect(&Fixture::run_request(&request, None), &destination)
        .await
        .unwrap_err();
    assert!(
        matches!(error, RlmError::ManagedDeliveryVerification { .. }),
        "{error:?}"
    );
    assert!(!destination.exists());
    assert!(!PathBuf::from(format!("{}.evidence", destination.display())).exists());
    let status = fixture
        .client()
        .status(&Fixture::run_request(&request, None))
        .await
        .unwrap();
    assert_eq!(status.projection.state, ManagedJobState::DeliveryFailed);
}

#[tokio::test]
async fn long_job_outlives_the_hook_deadline_without_losing_ownership() {
    let fixture = Fixture::new();
    let deadline_client = fixture.client_with(fixture.port, 750);
    let (request, source) = fixture.request("ssh-long", "long");
    let started = Instant::now();
    let accepted = deadline_client.submit(&request, &source).await.unwrap();
    assert!(started.elapsed() < Duration::from_millis(750));
    assert_eq!(accepted.projection.state, ManagedJobState::Accepted);
    assert!(!accepted.projection.completed);
    let completed = fixture
        .wait_state(&request, &[ManagedJobState::RemoteCompleted])
        .await;
    assert!(completed.projection.completed);
}

/// Independent oracle for the bound host identity: the length-delimited digest of the
/// pinned observed worker identity, as Acora computes it.
fn pinned_host_identity(local: &LocalManagedConfig) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for (name, value) in [
        ("hostname", local.expected_hostname.as_bytes().to_vec()),
        ("user", local.expected_user.as_bytes().to_vec()),
        ("uid", u64::from(local.expected_uid).to_be_bytes().to_vec()),
        ("worker_id", local.expected_worker_id.as_bytes().to_vec()),
    ] {
        hasher.update((name.len() as u64).to_be_bytes());
        hasher.update(name.as_bytes());
        hasher.update((value.len() as u64).to_be_bytes());
        hasher.update(&value);
    }
    format!("{:x}", hasher.finalize())
}

type BindingMutation = fn(&mut BindingInput);

#[tokio::test]
async fn submit_refuses_a_binding_that_does_not_match_the_pinned_route() {
    let fixture = Fixture::new();
    let cases: [(&str, BindingMutation); 7] = [
        ("host identity", |b| {
            b.host_identity_sha256 = "ff".repeat(32)
        }),
        ("executor", |b| b.executor_id.push_str("-other")),
        ("endpoint revision", |b| {
            b.endpoint_revision.push_str("-other")
        }),
        ("endpoint digest", |b| b.endpoint_sha256 = "ee".repeat(32)),
        ("remote config digest", |b| {
            b.remote_config_sha256 = "dd".repeat(32)
        }),
        ("worker revision", |b| b.worker_revision.push_str("-other")),
        ("worker digest", |b| b.worker_sha256 = "cc".repeat(32)),
    ];
    for (index, (label, mutate)) in cases.into_iter().enumerate() {
        let run_id = format!("ssh-false-route-{index}");
        let (mut request, source) = fixture.request(&run_id, "normal");
        mutate(&mut request.binding);
        request.binding_sha256 = request.binding.canonical_sha256();
        request
            .job_spec
            .binding_sha256
            .clone_from(&request.binding_sha256);
        let result = fixture.client().submit(&request, &source).await;
        assert!(
            matches!(result, Err(RlmError::ManagedIdentity { .. })),
            "{label}: {result:?}"
        );
        assert!(
            !fixture.remote.runs_root.join(&run_id).exists(),
            "{label}: a refused binding reached the endpoint"
        );
    }
    let (request, source) = fixture.request("ssh-true-route", "normal");
    let accepted = fixture.client().submit(&request, &source).await.unwrap();
    assert_eq!(accepted.run_id, "ssh-true-route");
}

#[tokio::test]
async fn operation_timeout_covers_a_stalled_request_upload() {
    // Real OpenSSH against a loopback listener that accepts but never sends a banner:
    // ssh never reads stdin, so a submit larger than the pipe buffer blocks in the
    // upload unless the operation timeout covers the whole transaction.
    let fixture = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let holder = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        thread::sleep(Duration::from_secs(20));
        drop(stream);
    });
    let (mut request, _) = fixture.request("ssh-stalled-upload", "normal");
    let source = vec![0_u8; 4 * 1024 * 1024];
    request.binding.source_bytes = source.len() as u64;
    request.binding.source_sha256 = sha256(&source);
    request.binding_sha256 = request.binding.canonical_sha256();
    request
        .job_spec
        .binding_sha256
        .clone_from(&request.binding_sha256);
    let started = Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        fixture.client_with(port, 500).submit(&request, &source),
    )
    .await
    .expect("submit upload was not bounded by the operation timeout");
    assert!(
        matches!(result, Err(RlmError::ManagedAcceptanceUnknown { .. })),
        "{result:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    drop(holder);
}

#[tokio::test]
async fn operation_timeout_also_bounds_the_response_drain() {
    // Real OpenSSH completes, but a descendant of the configured ssh executable keeps
    // the response descriptors open after it exits. The operation timeout must still
    // bound the call instead of waiting for EOF.
    let fixture = Fixture::new();
    let dir = tempfile::tempdir().unwrap();
    let wrapper = fs::canonicalize(dir.path())
        .unwrap()
        .join("ssh-holding-stdout");
    fs::write(
        &wrapper,
        "#!/bin/sh\n/usr/bin/ssh \"$@\"\nstatus=$?\n/bin/sleep 20 &\nexit $status\n",
    )
    .unwrap();
    chmod(&wrapper, 0o700);
    let mut local = fixture.local.clone();
    local.ssh_binary = wrapper.clone();
    local.ssh_binary_sha256 = sha256_file(&wrapper).unwrap();
    local.operation_timeout_ms = 3_000;
    let client = ManagedJobClient::new(local).unwrap();
    let started = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(10), client.identity())
        .await
        .expect("operation timeout did not bound the response drain");
    assert!(
        matches!(result, Err(RlmError::ManagedTransport { .. })),
        "{result:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "{:?}",
        started.elapsed()
    );
}
