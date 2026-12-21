//! Shared harness for the `VmMode::LocalFirecracker` integration tests.
//!
//! A real axum server speaks the RunnerService and commit-status endpoints, a
//! real git checkout is materialised, and `fcctl` is a real child process: a
//! shell script that records what it received and answers with a chosen report.
//! The script proves runner integration only, not microVM behaviour.

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::State,
    http::{StatusCode, header},
    response::Response,
    routing::{get, post},
};
use base64::Engine;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use terraphim_gitea_runner::client::ReqwestRunnerClient;
use terraphim_gitea_runner::poller::Poller;
use terraphim_gitea_runner::{LocalFcConfig, RunnerConfig, RunnerState, TaxonomyPlanner, VmMode};
use tokio::io::AsyncWriteExt;

pub const RUNNER_STATE_TOKEN: &str = "runner-state-token-value";
pub const JOB_TOKEN: &str = "per-job-token-value";
pub const TASK_SECRET: &str = "task-secret-value";
pub const LIVE_LINE: &str = "guest: live line before completion";

const UNSPECIFIED: i64 = 0;

#[derive(Default)]
pub struct Recorded {
    queue: Vec<Value>,
    /// `task:<result>` and `status:<state>` in arrival order.
    pub events: Vec<String>,
    pub log_rows: Vec<String>,
    pub sealed: bool,
    /// Created when [`LIVE_LINE`] reaches the server.
    gate: PathBuf,
    /// Local origin served over smart HTTP for `/terraphim/proof.git`.
    git_remote: PathBuf,
    /// Reject every heartbeat, to simulate a lost lease.
    reject_heartbeats: bool,
}
pub type Shared = Arc<Mutex<Recorded>>;

async fn fetch_task(State(s): State<Shared>) -> Json<Value> {
    match s.lock().unwrap().queue.pop() {
        Some(task) => Json(json!({"task": task, "tasksVersion": 2})),
        None => Json(json!({"tasksVersion": 2})),
    }
}

async fn update_task(
    State(s): State<Shared>,
    Json(b): Json<Value>,
) -> Result<Json<Value>, axum::http::StatusCode> {
    let mut g = s.lock().unwrap();
    let result = b["state"]["result"].as_i64().unwrap();
    if result == UNSPECIFIED && b["state"].get("startedAt").is_none() {
        // Periodic heartbeat: not part of the recorded lifecycle.
        if g.reject_heartbeats && g.gate.exists() {
            return Err(axum::http::StatusCode::SERVICE_UNAVAILABLE);
        }
    } else {
        g.events.push(format!("task:{result}"));
    }
    Ok(Json(json!({"tasksVersion": 2, "sentOutputs": {}})))
}

async fn update_log(State(s): State<Shared>, Json(b): Json<Value>) -> Json<Value> {
    let mut g = s.lock().unwrap();
    let rows = b["rows"].as_array().cloned().unwrap_or_default();
    for row in &rows {
        let content = row["content"].as_str().unwrap().to_string();
        if content == LIVE_LINE {
            std::fs::write(&g.gate, b"").unwrap();
        }
        g.log_rows.push(content);
    }
    g.sealed |= b["noMore"].as_bool().unwrap();
    Json(json!({"ackIndex": b["index"].as_i64().unwrap() + rows.len() as i64}))
}

async fn update_status(State(s): State<Shared>, Json(b): Json<Value>) -> Json<Value> {
    let state = b["state"].as_str().unwrap();
    s.lock().unwrap().events.push(format!("status:{state}"));
    Json(json!({"id": 1}))
}

fn git_response(status: StatusCode, content_type: &'static str, body: Vec<u8>) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(body))
        .unwrap()
}

async fn git_info_refs(State(shared): State<Shared>) -> Response {
    let remote = shared.lock().unwrap().git_remote.clone();
    let output = tokio::process::Command::new("git")
        .args(["upload-pack", "--stateless-rpc", "--advertise-refs"])
        .arg(remote)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "git upload-pack advertisement failed"
    );
    let service = b"# service=git-upload-pack\n";
    let mut body = format!("{:04x}", service.len() + 4).into_bytes();
    body.extend_from_slice(service);
    body.extend_from_slice(b"0000");
    body.extend_from_slice(&output.stdout);
    git_response(
        StatusCode::OK,
        "application/x-git-upload-pack-advertisement",
        body,
    )
}

async fn git_upload_pack(State(shared): State<Shared>, body: Bytes) -> Response {
    let remote = shared.lock().unwrap().git_remote.clone();
    let mut child = tokio::process::Command::new("git")
        .args(["upload-pack", "--stateless-rpc"])
        .arg(remote)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&body).await.unwrap();
    let output = child.wait_with_output().await.unwrap();
    assert!(output.status.success(), "git upload-pack RPC failed");
    git_response(
        StatusCode::OK,
        "application/x-git-upload-pack-result",
        output.stdout,
    )
}

async fn spawn_server(shared: Shared) -> String {
    let base = "/api/actions/runner.v1.RunnerService";
    let app = Router::new()
        .route(&format!("{base}/FetchTask"), post(fetch_task))
        .route(&format!("{base}/UpdateTask"), post(update_task))
        .route(&format!("{base}/UpdateLog"), post(update_log))
        .route(
            "/api/v1/repos/{owner}/{repo}/statuses/{sha}",
            post(update_status),
        )
        .route("/terraphim/proof.git/info/refs", get(git_info_refs))
        .route(
            "/terraphim/proof.git/git-upload-pack",
            post(git_upload_pack),
        )
        .with_state(shared);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// Seed `<root>/work/terraphim/proof` as a clone of a local origin, so the
/// runner's own fetch and checkout run for real without a git server.
fn seed_checkout(root: &Path) -> String {
    let git = |dir: &Path, args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let origin = root.join("origin");
    let parent = root.join("work/terraphim");
    std::fs::create_dir_all(&origin).unwrap();
    std::fs::create_dir_all(&parent).unwrap();
    git(&origin, &["init", "-q"]);
    git(&parent, &["clone", "-q", origin.to_str().unwrap(), "proof"]);
    // Committed after the clone: the checkout only has it if the runner fetched.
    std::fs::write(origin.join("marker.txt"), "commit under test\n").unwrap();
    git(&origin, &["add", "."]);
    git(
        &origin,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", "seed"],
    );
    git(&origin, &["rev-parse", "HEAD"])
}

/// What the `fcctl` double recorded about its invocation.
pub struct FakeFcctl {
    pub bin: PathBuf,
    dir: PathBuf,
}

impl FakeFcctl {
    /// Install a double that records argv, environment and (unless `read_stdin`
    /// is false) stdin, then runs `body`.
    ///
    /// The child gets an empty environment, so its paths are baked in. `cp`
    /// creates the executed file: this process then never holds it open for
    /// writing, which avoids ETXTBSY when another test thread forks.
    pub fn install(root: &Path, read_stdin: bool, body: &str) -> Self {
        let dir = root.join("fcctl-double");
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.display();
        let source = dir.join("fcctl.src");
        let record_stdin = if read_stdin {
            format!("cat > '{d}/stdin'")
        } else {
            String::new()
        };
        std::fs::write(
            &source,
            format!(
                "#!/bin/sh\necho \"$*\" > '{d}/args'\nenv > '{d}/env'\n{record_stdin}\n{body}\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o755)).unwrap();
        let bin = dir.join("fcctl");
        assert!(
            Command::new("cp")
                .arg("-p")
                .args([&source, &bin])
                .status()
                .unwrap()
                .success()
        );
        Self { bin, dir }
    }

    pub fn was_spawned(&self) -> bool {
        self.dir.join("args").exists()
    }

    pub fn recorded(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join(name)).unwrap()
    }
}

pub fn passing_report() -> Value {
    json!({
        "schema": "fcctl-ci-v1",
        "status": "passed",
        "boot_id": "6f1c1f0e-7d0c-4b53-9a5e-0d6a0a1d7a11",
        "deps_key": "a".repeat(64),
        "deps_cache_hit": true,
        "checkpoint_taken": true,
        "restores": 0,
        "steps": [{ "name": "Check", "exit_code": 0, "duration_ms": 420 }],
        "guest_seconds": 12.34,
        "btrfs_free_after_bytes": 165000000000u64,
        "cleanup_verified": true,
        "error": null
    })
}

/// Shell body that prints `stdout` and exits with `code`.
pub fn answer(stdout: &str, code: i32) -> String {
    format!("cat <<'REPORT'\n{stdout}\nREPORT\nexit {code}")
}

pub struct Harness {
    pub shared: Shared,
    pub poller: Poller<ReqwestRunnerClient, TaxonomyPlanner>,
    pub fcctl: FakeFcctl,
    pub sha: String,
    pub root: tempfile::TempDir,
}

pub struct Options {
    pub vm_mode: VmMode,
    pub command: String,
    pub local_fc: LocalFcConfig,
    /// Characters of the commit id put in the task context; 0 omits it.
    pub sha_len: usize,
    pub read_stdin: bool,
    pub reject_heartbeats: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            vm_mode: VmMode::LocalFirecracker,
            command: "cargo build --workspace".into(),
            local_fc: LocalFcConfig {
                timeout: Duration::from_secs(30),
                ..LocalFcConfig::default()
            },
            sha_len: 40,
            read_stdin: true,
            reject_heartbeats: false,
        }
    }
}

impl Harness {
    /// `body` receives the gate path that appears once [`LIVE_LINE`] is delivered.
    pub async fn new(options: Options, body: impl FnOnce(&Path) -> String) -> Self {
        let root = tempfile::tempdir().unwrap();
        let sha = seed_checkout(root.path());
        let gate = root.path().join("gate");
        let fcctl = FakeFcctl::install(root.path(), options.read_stdin, &body(&gate));
        let yaml = format!(
            "name: native-ci\njobs:\n  build:\n    runs-on: terraphim-fc\n    steps:\n      - name: Check\n        run: {}\n      - name: Test\n        run: CARGO_HTTP_TIMEOUT=600 cargo test --workspace\n",
            options.command
        );
        let mut context = json!({"repository": "terraphim/proof", "token": JOB_TOKEN});
        if options.sha_len > 0 {
            context["sha"] = json!(sha[..options.sha_len]);
        }
        let shared: Shared = Arc::new(Mutex::new(Recorded {
            queue: vec![json!({
                "id": 7,
                "workflowPayload": base64::engine::general_purpose::STANDARD.encode(yaml),
                "context": {"github": context},
                "secrets": {"DEPLOY": TASK_SECRET}, "vars": {}, "needs": {}
            })],
            gate,
            git_remote: root.path().join("origin"),
            reject_heartbeats: options.reject_heartbeats,
            ..Recorded::default()
        }));
        let url = spawn_server(shared.clone()).await;
        let config = RunnerConfig {
            instance_url: url.clone(),
            vm_mode: options.vm_mode,
            heartbeat_interval: Duration::from_millis(50),
            heartbeat_failure_attempts: 3,
            action_cache_dir: root.path().join("actions"),
            tool_cache_dir: root.path().join("tool-cache"),
            local_fc: LocalFcConfig {
                fcctl_bin: fcctl.bin.clone(),
                ..options.local_fc
            },
            ..RunnerConfig::default()
        };
        let poller = Poller::new(
            Arc::new(ReqwestRunnerClient::new(url)),
            // `true` makes the planner rewrite `cargo build` to `rch exec -- ...`.
            Arc::new(TaxonomyPlanner::default_policy(true)),
            config,
            root.path().join("work"),
        );
        Self {
            shared,
            poller,
            fcctl,
            sha,
            root,
        }
    }

    pub async fn run(&self) {
        let state = RunnerState {
            uuid: "uuid-1".into(),
            token: RUNNER_STATE_TOKEN.into(),
            name: "fc".into(),
            version: "0.1.0".into(),
            labels: vec!["terraphim-fc".into()],
            ephemeral: false,
        };
        self.poller.poll_once(&state, 0).await.unwrap();
    }

    pub fn events(&self) -> Vec<String> {
        self.shared.lock().unwrap().events.clone()
    }

    pub fn logs(&self) -> String {
        self.shared.lock().unwrap().log_rows.join("\n")
    }
}
