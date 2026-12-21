//! `fcctl-ci-v1`: run a job in a local Firecracker microVM through the `fcctl`
//! command line.
//!
//! The runner invokes `<fcctl_bin> ci run --json`, writes one [`CiRunRequest`]
//! to stdin, streams stderr as live log lines and reads exactly one
//! [`CiRunReport`] from stdout.
//!
//! ## Trust boundary
//! Checkout happens on the host, so no credential is needed past this module.
//! The child starts from an empty environment plus `HOME` and `PATH`, and
//! [`build_request`] refuses an `env` map that holds a credential-like name.
//!
//! ## Fail closed
//! [`validate_report`] is the only producer of success: exit 0, the expected
//! schema, `status == "passed"` and `cleanup_verified == true`.

use crate::config::LocalFcConfig;
use crate::policy::strip_env_assignments;
use crate::{Result, RunnerError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use terraphim_github_runner::WorkflowStep;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};

/// Wire schema spoken with `fcctl ci run --json`.
pub const SCHEMA_VERSION: &str = "fcctl-ci-v1";

/// Upper bound on the report read from the child's stdout (1 MiB).
pub const MAX_REPORT_BYTES: usize = 1024 * 1024;

/// Guest tool profiles defined by the contract.
pub const TOOL_PROFILES: [&str; 3] = ["base", "wasi", "editor-browser"];

/// Longest stderr fragment delivered as one line, so a stream without newlines
/// cannot grow the buffer without bound.
const MAX_STDERR_LINE_BYTES: u64 = 64 * 1024;

/// Characters of an undecodable report quoted in the error.
const REPORT_EXCERPT_CHARS: usize = 512;

/// Substrings that mark an environment variable name as a credential.
/// `CREDENTIAL` also covers `CREDENTIALS`. `PAT` also drops `PATH`, which is
/// intended: the guest image owns its own `PATH`.
const CREDENTIAL_MARKERS: [&str; 13] = [
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "API_KEY",
    "APIKEY",
    "PRIVATE_KEY",
    "ACCESS_KEY",
    "AUTH",
    "BEARER",
    "NETRC",
    "PAT",
];

/// Guest phase of a step. `fcctl` can checkpoint between the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepPhase {
    Build,
    Test,
}

/// One command to run in the guest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestStep {
    pub name: String,
    pub command: String,
    pub phase: StepPhase,
}

/// Request written to the child's stdin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiRunRequest {
    pub schema: String,
    /// Absolute path of the host checkout.
    pub workspace_dir: String,
    pub repo_slug: String,
    pub revision: String,
    pub tool_profile: String,
    pub steps: Vec<GuestStep>,
    pub checkpoint_before_test: bool,
    pub allow_provision: bool,
    pub timeout_secs: u64,
    /// Non-secret build variables only.
    pub env: BTreeMap<String, String>,
}

/// Result of one guest step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepOutcome {
    pub name: String,
    pub exit_code: i32,
    pub duration_ms: u64,
}

/// Report read from the child's stdout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CiRunReport {
    pub schema: String,
    pub status: String,
    pub boot_id: String,
    pub deps_key: String,
    pub deps_cache_hit: bool,
    pub checkpoint_taken: bool,
    pub restores: u32,
    pub steps: Vec<StepOutcome>,
    pub guest_seconds: f64,
    pub btrfs_free_after_bytes: u64,
    pub cleanup_verified: bool,
    pub error: Option<String>,
}

fn is_credential_key(key: &str) -> bool {
    let key = key.to_ascii_uppercase();
    CREDENTIAL_MARKERS.iter().any(|marker| key.contains(marker))
}

/// Keep only variables whose name does not look like a credential.
pub fn sanitize_env<I>(env: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (String, String)>,
{
    env.into_iter()
        .filter(|(key, _)| !is_credential_key(key))
        .collect()
}

/// Classify a command as build or test.
///
/// Leading `VAR=value` assignments are ignored, because real workflow steps look
/// like `CARGO_HTTP_TIMEOUT=600 cargo test ...`.
pub fn classify_phase(command: &str) -> StepPhase {
    let mut words = strip_env_assignments(command).split_whitespace();
    let cargo_test = words.next() == Some("cargo") && words.next() == Some("test");
    if cargo_test || command.contains("browser-tests") || command.contains("nextest") {
        StepPhase::Test
    } else {
        StepPhase::Build
    }
}

fn invalid_request(reason: impl std::fmt::Display) -> RunnerError {
    RunnerError::Execution(format!("invalid {SCHEMA_VERSION} request: {reason}"))
}

/// Normalize any workflow step name into `fcctl-ci-v1`'s `[A-Za-z0-9_.-]` (1..=64) contract.
pub fn sanitize_step_name(index: usize, raw: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.') {
            out.push(ch);
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('-');
            prev_sep = true;
        }
        if out.len() >= 56 {
            break;
        }
    }
    let trimmed = out.trim_matches(['-', '.', '_']);
    if trimmed.is_empty() {
        return format!("step-{}", index + 1);
    }
    if trimmed == raw && raw.len() <= 64 {
        return trimmed.to_string();
    }
    let suffix = format!("-{}", index + 1);
    let max_head = 64usize.saturating_sub(suffix.len());
    let head = &trimmed[..trimmed.len().min(max_head)];
    let head = head.trim_end_matches(['-', '.', '_']);
    if head.is_empty() {
        format!("step-{}", index + 1)
    } else {
        format!("{head}{suffix}")
    }
}

/// Derive the per-job `LocalFcConfig` from runner defaults, the job's `runs-on`
/// labels, and optional workflow `timeout-minutes` (clamped to `base.max_timeout`).
pub fn resolve_job_config(
    base: &LocalFcConfig,
    runs_on: &[String],
    job_timeout_minutes: Option<u64>,
) -> LocalFcConfig {
    let mut cfg = base.clone();
    let has = |label: &str| runs_on.iter().any(|item| item == label);
    if has("terraphim-fc-browser") || has("editor-browser") {
        cfg.tool_profile = "editor-browser".to_string();
        let requested_secs = job_timeout_minutes.map_or(2400, |mins| mins.saturating_mul(60));
        let max_secs = base.max_timeout.as_secs().max(base.timeout.as_secs());
        let effective = requested_secs.min(max_secs).max(base.timeout.as_secs());
        cfg.timeout = std::time::Duration::from_secs(effective);
    } else if has("terraphim-fc-wasi") || has("wasi") {
        cfg.tool_profile = "wasi".to_string();
    }
    cfg
}

/// Build and validate a request. Nothing is spawned when this fails.
pub fn build_request(
    cfg: &LocalFcConfig,
    workspace_dir: &Path,
    repo_slug: &str,
    revision: &str,
    steps: &[WorkflowStep],
    env: BTreeMap<String, String>,
) -> Result<CiRunRequest> {
    if !TOOL_PROFILES.contains(&cfg.tool_profile.as_str()) {
        return Err(invalid_request(format!(
            "tool_profile `{}` is not one of {TOOL_PROFILES:?}",
            cfg.tool_profile
        )));
    }
    if revision.len() != 40 || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid_request(format!(
            "revision `{revision}` is not a 40-character hexadecimal commit"
        )));
    }
    if steps.is_empty() {
        return Err(invalid_request("no steps"));
    }
    if cfg.timeout.as_secs() == 0 {
        return Err(invalid_request("timeout must be at least one second"));
    }
    if let Some(key) = env.keys().find(|key| is_credential_key(key)) {
        return Err(invalid_request(format!(
            "env variable `{key}` looks like a credential"
        )));
    }
    let workspace = workspace_dir
        .to_str()
        .filter(|_| workspace_dir.is_absolute())
        .ok_or_else(|| {
            invalid_request(format!(
                "workspace_dir `{}` is not an absolute UTF-8 path",
                workspace_dir.display()
            ))
        })?;
    Ok(CiRunRequest {
        schema: SCHEMA_VERSION.to_string(),
        workspace_dir: workspace.to_string(),
        repo_slug: repo_slug.to_string(),
        revision: revision.to_string(),
        tool_profile: cfg.tool_profile.clone(),
        steps: steps
            .iter()
            .enumerate()
            .map(|(index, step)| {
                let command = step.policy_command.as_deref().unwrap_or(&step.command);
                GuestStep {
                    name: sanitize_step_name(index, &step.name),
                    command: command.to_string(),
                    phase: classify_phase(command),
                }
            })
            .collect(),
        checkpoint_before_test: cfg.checkpoint_before_test,
        allow_provision: cfg.allow_provision,
        timeout_secs: cfg.timeout.as_secs(),
        env,
    })
}

/// Decode the child's stdout and enforce the success condition.
///
/// Returns `Ok` only for a passing run. Every other outcome is an error that
/// carries the reason `fcctl` gave.
pub fn validate_report(bytes: &[u8], exit_success: bool) -> Result<CiRunReport> {
    let fail = |reason: String| {
        let exit = if exit_success { "zero" } else { "non-zero" };
        RunnerError::Execution(format!("fcctl ci run failed ({exit} exit): {reason}"))
    };
    if bytes.len() > MAX_REPORT_BYTES {
        return Err(fail(format!("report exceeds {MAX_REPORT_BYTES} bytes")));
    }
    let undecodable = |reason: String| {
        let excerpt: String = String::from_utf8_lossy(bytes)
            .chars()
            .take(REPORT_EXCERPT_CHARS)
            .collect();
        fail(format!("invalid report: {reason}; stdout: {excerpt:?}"))
    };
    // serde also decodes a struct from a JSON array, so require an object here.
    if bytes.trim_ascii_start().first() != Some(&b'{') {
        return Err(undecodable("stdout is not a JSON object".to_string()));
    }
    // `from_slice` rejects anything but whitespace after the object.
    let report: CiRunReport =
        serde_json::from_slice(bytes).map_err(|e| undecodable(e.to_string()))?;

    let mut problems = Vec::new();
    if report.schema != SCHEMA_VERSION {
        problems.push(format!(
            "schema `{}` is not `{SCHEMA_VERSION}`",
            report.schema
        ));
    }
    if report.status != "passed" {
        problems.push(format!("status `{}`", report.status));
    }
    if !report.cleanup_verified {
        problems.push("cleanup was not verified".to_string());
    }
    if !exit_success && problems.is_empty() {
        problems.push("exit status contradicts the passing report".to_string());
    }
    if problems.is_empty() {
        return Ok(report);
    }
    for step in report.steps.iter().filter(|step| step.exit_code != 0) {
        problems.push(format!("step `{}` exited {}", step.name, step.exit_code));
    }
    if let Some(error) = &report.error {
        problems.push(error.clone());
    }
    Err(fail(problems.join("; ")))
}

/// Run one request to completion, passing each stderr line to `on_stderr`.
///
/// The child is killed and reaped when `cfg.timeout` passes or its output breaks
/// the contract. Dropping the returned future kills it too.
pub async fn run_local_fc(
    cfg: &LocalFcConfig,
    req: &CiRunRequest,
    on_stderr: impl FnMut(&str) + Send,
) -> Result<CiRunReport> {
    let body = serde_json::to_vec(req).map_err(invalid_request)?;
    let mut command = Command::new(&cfg.fcctl_bin);
    command
        .args(["ci", "run", "--json"])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in ["HOME", "PATH"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let mut child = command.spawn().map_err(|e| {
        RunnerError::Execution(format!("could not start {}: {e}", cfg.fcctl_bin.display()))
    })?;

    let exchanged = tokio::time::timeout(cfg.timeout, exchange(&mut child, &body, on_stderr)).await;
    let failure = match exchanged {
        Ok(Ok((status, stdout))) => return validate_report(&stdout, status.success()),
        Ok(Err(error)) => error,
        Err(_) => RunnerError::Execution(format!("fcctl ci run timed out after {:?}", cfg.timeout)),
    };
    if let Err(error) = child.kill().await {
        log::error!("could not kill fcctl after a failed run: {error}");
    }
    Err(failure)
}

/// Drive all three pipes together, so no side can block the child, then wait.
async fn exchange(
    child: &mut Child,
    body: &[u8],
    on_stderr: impl FnMut(&str) + Send,
) -> Result<(ExitStatus, Vec<u8>)> {
    let io_error = |what: &'static str| {
        move |e: std::io::Error| RunnerError::Execution(format!("fcctl {what}: {e}"))
    };
    let missing = |what: &str| RunnerError::Execution(format!("fcctl {what} was not piped"));
    let mut stdin = child.stdin.take().ok_or_else(|| missing("stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| missing("stdout"))?;
    let stderr = child.stderr.take().ok_or_else(|| missing("stderr"))?;

    let write_request = async move {
        match stdin.write_all(body).await {
            // The child may exit before it reads the request. Its exit status
            // and report then decide the result.
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
            other => other.map_err(io_error("stdin")),
        }
        // `stdin` is dropped here, which closes the pipe.
    };
    let read_report = async {
        let mut report = Vec::new();
        stdout
            .take(MAX_REPORT_BYTES as u64 + 1)
            .read_to_end(&mut report)
            .await
            .map_err(io_error("stdout"))?;
        if report.len() > MAX_REPORT_BYTES {
            return Err(RunnerError::Execution(format!(
                "fcctl report exceeds {MAX_REPORT_BYTES} bytes"
            )));
        }
        Ok(report)
    };
    let stream_logs = async {
        stream_lines(stderr, on_stderr)
            .await
            .map_err(io_error("stderr"))
    };
    let ((), report, ()) = tokio::try_join!(write_request, read_report, stream_logs)?;
    let status = child.wait().await.map_err(io_error("wait"))?;
    Ok((status, report))
}

async fn stream_lines(
    reader: impl AsyncRead + Unpin,
    mut on_line: impl FnMut(&str) + Send,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut reader)
            .take(MAX_STDERR_LINE_BYTES)
            .read_until(b'\n', &mut line)
            .await?;
        if read == 0 {
            return Ok(());
        }
        on_line(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn step(name: &str, command: &str) -> WorkflowStep {
        WorkflowStep {
            id: None,
            name: name.into(),
            command: command.into(),
            uses: None,
            inputs: Default::default(),
            working_dir: "/workspace".into(),
            continue_on_error: false,
            timeout_seconds: 1800,
            environment: Default::default(),
            condition: None,
            job_condition: None,
            shell: None,
            action_runtime: None,
            policy_command: None,
            post_command: None,
            source_index: 0,
        }
    }

    fn passing() -> Value {
        json!({
            "schema": "fcctl-ci-v1",
            "status": "passed",
            "boot_id": "6f1c1f0e-7d0c-4b53-9a5e-0d6a0a1d7a11",
            "deps_key": "a".repeat(64),
            "deps_cache_hit": true,
            "checkpoint_taken": true,
            "restores": 0,
            "steps": [{ "name": "fmt", "exit_code": 0, "duration_ms": 420 }],
            "guest_seconds": 12.34,
            "btrfs_free_after_bytes": 165000000000u64,
            "cleanup_verified": true,
            "error": null
        })
    }

    fn with(key: &str, value: Value) -> Vec<u8> {
        let mut report = passing();
        report[key] = value;
        serde_json::to_vec(&report).unwrap()
    }

    fn rejection(bytes: &[u8], exit_success: bool) -> String {
        validate_report(bytes, exit_success)
            .expect_err("report must be rejected")
            .to_string()
    }

    #[test]
    fn request_matches_the_frozen_wire_contract() {
        let request = build_request(
            &LocalFcConfig::default(),
            Path::new("/abs/path/to/host/checkout"),
            "terraphim/terraphim-kg-agents",
            SHA,
            &[
                step("fmt", "cargo fmt --all -- --check"),
                step("test", "cargo test --locked --offline --workspace"),
            ],
            BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({
                "schema": "fcctl-ci-v1",
                "workspace_dir": "/abs/path/to/host/checkout",
                "repo_slug": "terraphim/terraphim-kg-agents",
                "revision": SHA,
                "tool_profile": "base",
                "steps": [
                    { "name": "fmt", "command": "cargo fmt --all -- --check", "phase": "build" },
                    { "name": "test", "command": "cargo test --locked --offline --workspace", "phase": "test" }
                ],
                "checkpoint_before_test": true,
                "allow_provision": true,
                "timeout_secs": 900,
                "env": {}
            })
        );
    }

    #[test]
    fn request_rejects_invalid_inputs() {
        let good = LocalFcConfig::default();
        let steps = [step("fmt", "cargo fmt")];
        let root = Path::new("/work");
        let error = |cfg: &LocalFcConfig, dir: &Path, sha: &str, steps: &[WorkflowStep], env| {
            build_request(cfg, dir, "o/r", sha, steps, env)
                .expect_err("request must be rejected")
                .to_string()
        };
        let none = BTreeMap::new;

        for profile in ["", "Base", "gpu"] {
            let cfg = LocalFcConfig {
                tool_profile: profile.into(),
                ..good.clone()
            };
            assert!(error(&cfg, root, SHA, &steps, none()).contains("tool_profile"));
        }
        let non_hex = "g".repeat(40);
        let too_long = format!("{SHA}0");
        for sha in ["", "main", &SHA[..39], &too_long, &non_hex] {
            assert!(error(&good, root, sha, &steps, none()).contains("revision"));
        }
        assert!(error(&good, root, SHA, &[], none()).contains("no steps"));
        assert!(error(&good, Path::new("rel"), SHA, &steps, none()).contains("workspace_dir"));
        let env = BTreeMap::from([("GITEA_TOKEN".to_string(), "x".to_string())]);
        assert!(error(&good, root, SHA, &steps, env).contains("GITEA_TOKEN"));
        let cfg = LocalFcConfig {
            timeout: std::time::Duration::from_millis(10),
            ..good
        };
        assert!(error(&cfg, root, SHA, &steps, none()).contains("timeout"));
    }

    #[test]
    fn sanitize_env_drops_every_credential_pattern() {
        let credentials = [
            "GITEA_TOKEN",
            "RUNNER_STATUS_TOKEN",
            "job_token",
            "AWS_SECRET_ACCESS_KEY",
            "DB_PASSWORD",
            "DB_PASSWD",
            "GOOGLE_CREDENTIALS",
            "GIT_CREDENTIAL",
            "OPENAI_API_KEY",
            "OPENAI_APIKEY",
            "SSH_PRIVATE_KEY",
            "AWS_ACCESS_KEY_ID",
            "HTTP_AUTH",
            "BEARER",
            "NETRC",
            "GITHUB_PAT",
        ];
        let env = credentials
            .iter()
            .chain(&["CARGO_TERM_COLOR", "RUSTFLAGS"])
            .map(|key| (key.to_string(), "value".to_string()));
        let kept: Vec<String> = sanitize_env(env).into_keys().collect();
        assert_eq!(kept, ["CARGO_TERM_COLOR", "RUSTFLAGS"]);
    }

    #[test]
    fn phases_follow_the_real_command() {
        for command in [
            "cargo test",
            "cargo test --workspace",
            "CARGO_HTTP_TIMEOUT=600 cargo test --workspace --offline --lib",
            "cargo nextest run",
            "bash ./scripts/browser-tests.sh",
        ] {
            assert_eq!(classify_phase(command), StepPhase::Test, "{command}");
        }
        for command in [
            "cargo build",
            "cargo fmt --all -- --check",
            "CARGO_HTTP_TIMEOUT=600 cargo clippy --tests",
            "echo cargo test",
        ] {
            assert_eq!(classify_phase(command), StepPhase::Build, "{command}");
        }
    }

    #[test]
    fn passing_report_is_accepted() {
        let mut bytes = serde_json::to_vec(&passing()).unwrap();
        bytes.push(b'\n');
        let report = validate_report(&bytes, true).unwrap();
        assert_eq!(serde_json::to_value(report).unwrap(), passing());
    }

    #[test]
    fn every_non_passing_report_is_rejected() {
        let passed = serde_json::to_vec(&passing()).unwrap();
        assert!(rejection(&passed, false).contains("non-zero exit"));
        for status in ["failed", "refused", "PASSED", ""] {
            assert!(rejection(&with("status", json!(status)), true).contains("status"));
        }
        assert!(rejection(&with("cleanup_verified", json!(false)), true).contains("cleanup"));
        assert!(rejection(&with("schema", json!("fcctl-ci-v2")), true).contains("schema"));

        let mut failed = passing();
        failed["status"] = json!("failed");
        failed["steps"][0]["exit_code"] = json!(101);
        failed["error"] = json!("guest ran out of memory");
        let message = rejection(&serde_json::to_vec(&failed).unwrap(), false);
        assert!(message.contains("step `fmt` exited 101"), "{message}");
        assert!(message.contains("guest ran out of memory"), "{message}");
    }

    #[test]
    fn stdout_must_be_exactly_one_bounded_object() {
        let passed = serde_json::to_vec(&passing()).unwrap();
        let mut trailing = passed.clone();
        trailing.extend_from_slice(b" trailing");
        let mut twice = passed.clone();
        twice.extend_from_slice(&passed);
        let array = serde_json::to_vec(&json!([
            "fcctl-ci-v1",
            "passed",
            "b",
            "d",
            true,
            true,
            0,
            [],
            1.0,
            1,
            true,
            null
        ]))
        .unwrap();
        let mut missing_cleanup = passing();
        missing_cleanup
            .as_object_mut()
            .unwrap()
            .remove("cleanup_verified");
        let missing_cleanup = serde_json::to_vec(&missing_cleanup).unwrap();
        for bytes in [
            &b""[..],
            b"not json",
            b"{\"schema\":",
            &trailing,
            &twice,
            &array,
            &missing_cleanup,
        ] {
            assert!(rejection(bytes, true).contains("invalid report"));
        }

        let mut oversized = passed;
        oversized.resize(MAX_REPORT_BYTES + 1, b' ');
        assert!(rejection(&oversized, true).contains("exceeds"));
        oversized.truncate(MAX_REPORT_BYTES);
        validate_report(&oversized, true).expect("a report at the bound is accepted");
    }

    #[test]
    fn sanitizes_workflow_step_names_for_fcctl_contract() {
        let cases = [
            (0, "fmt", "fmt"),
            (
                1,
                "cargo clippy --workspace --all-targets -- -D warnings && echo done/ok",
                "cargo-clippy-workspace-all-targets-D-warnings-echo-done-2",
            ),
            (2, "!!!", "step-3"),
            (3, "build_step.v1", "build_step.v1"),
        ];
        for (idx, raw, expected) in cases {
            let clean = sanitize_step_name(idx, raw);
            assert_eq!(clean, expected, "raw={raw:?}");
            assert!(!clean.is_empty() && clean.len() <= 64);
            assert!(
                clean
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
            );
        }
    }

    #[test]
    fn resolve_job_config_routes_browser_and_wasi_profiles_with_clamped_timeout() {
        let base = LocalFcConfig::default();
        assert_eq!(
            resolve_job_config(&base, &["terraphim-fc".into()], Some(60)),
            base
        );

        let browser_default = resolve_job_config(&base, &["terraphim-fc-browser".into()], None);
        assert_eq!(browser_default.tool_profile, "editor-browser");
        assert_eq!(
            browser_default.timeout,
            std::time::Duration::from_secs(2400)
        );

        let browser_clamped = resolve_job_config(&base, &["terraphim-fc-browser".into()], Some(90));
        assert_eq!(browser_clamped.tool_profile, "editor-browser");
        assert_eq!(
            browser_clamped.timeout,
            std::time::Duration::from_secs(2700)
        );

        let browser_short = resolve_job_config(&base, &["terraphim-fc-browser".into()], Some(5));
        assert_eq!(browser_short.tool_profile, "editor-browser");
        assert_eq!(browser_short.timeout, base.timeout);

        let wasi = resolve_job_config(&base, &["terraphim-fc-wasi".into()], None);
        assert_eq!(wasi.tool_profile, "wasi");
        assert_eq!(wasi.timeout, base.timeout);
    }
}
