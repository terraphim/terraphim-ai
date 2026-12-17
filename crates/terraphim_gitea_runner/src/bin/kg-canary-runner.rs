//! Dedicated repository runner for an operator-pinned recovery smoke or workspace job.
//! Never execute workflow input or provide job credentials to the guest.
#[path = "kg_canary/admission.rs"]
mod admission;
#[path = "kg_canary/poll.rs"]
mod poll;
#[path = "kg_canary/workspace.rs"]
mod workspace;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{env, io::Read, path::Path, process::Stdio, sync::Arc, time::Duration};
use terraphim_gitea_runner::{
    RunnerState,
    client::{GiteaRunnerClient, ReqwestRunnerClient},
    logs::LogStreamer,
    types::{DeclareRequest, RegisterRequest, Task, TaskState, UpdateTaskRequest, result},
};
use terraphim_github_runner::{
    SessionId, SessionManager, SessionManagerConfig, SessionStartSpec, WorkflowExecutor,
    parse_single_workflow_yaml, workflow::kg::KgClient,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::{sleep, timeout},
};

const SERVER: &str = "https://git.terraphim.cloud";
const NAME: &str = "linux-laptop-gpu-kg-firecracker";
const LABEL: &str = "terraphim-fc-canary";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const PLAN: &str = "name: kg-firecracker-smoke\njobs:\n  canary:\n    runs-on: terraphim-fc-canary\n    steps:\n      - run: bash kg-step build\n      - run: bash kg-step test\n";

const WORKSPACE_LABEL: &str = "terraphim-fc-workspace";

#[derive(Clone, Copy)]
enum Mode {
    Smoke,
    Workspace,
}

impl Mode {
    fn selected(value: Option<&std::ffi::OsStr>) -> Result<Self> {
        match value {
            None => Ok(Self::Smoke),
            Some(v) if v == "0" => Ok(Self::Smoke),
            Some(v) if v == "1" => Ok(Self::Workspace),
            _ => anyhow::bail!("invalid KG_WORKSPACE setting"),
        }
    }

    fn identity(self) -> (&'static str, &'static str) {
        match self {
            Self::Smoke => (NAME, LABEL),
            Self::Workspace => ("linux-laptop-gpu-kg-workspace", WORKSPACE_LABEL),
        }
    }
}

fn pinned_sha() -> Result<String> {
    let sha = env::var("KG_PINNED_SHA")?.to_ascii_lowercase();
    ensure!(
        sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid pin"
    );
    Ok(sha)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    url: String,
    lease: String,
    token: String,
}

async fn execute(grant: Grant) -> Result<()> {
    let kg = Arc::new(KgClient::new(&grant.url, grant.token, grant.lease)?);
    let manager = Arc::new(SessionManager::with_provider(
        kg.clone(),
        SessionManagerConfig::default(),
    ));
    let exec = WorkflowExecutor::with_executor(kg, manager.clone(), Default::default())
        .with_kg_checkpoints();
    let workflow = parse_single_workflow_yaml(PLAN)?;
    let session = manager
        .create_session_from_spec(&SessionStartSpec {
            session_id: SessionId::new(),
            vm_type: Some("kg-canary".into()),
        })
        .await?;
    let outcome = exec.execute_workflow_in_session(&workflow, &session).await;
    manager.release_session(&session.id).await?;
    let result = outcome?;
    let [build, test] = result.steps.as_slice() else {
        anyhow::bail!("wrong step count")
    };
    ensure!(result.success && build.snapshot_id.is_some() && build.exit_code==Some(0) && test.exit_code==Some(0)
        && test.stdout.starts_with("test manifest::tests::load_fixture_toml ... FAILED (101)\nretry: test result: ok. 11 passed; 0 failed;"), "recovery not verified");
    Ok(())
}

async fn smoke() -> Result<()> {
    let dir = env::current_exe()?
        .parent()
        .context("missing deployment directory")?
        .to_owned();
    let mut child = Command::new("/usr/bin/python3")
        .args(["-B", "-s"])
        .arg(dir.join("kg_lease.py"))
        .current_dir(dir)
        .env_clear()
        .env("HOME", env::var("HOME")?)
        .env("PATH", "/usr/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut pipe = BufReader::new(child.stdout.take().context("missing grant pipe")?);
    let run = async {
        let mut line = String::new();
        let len = timeout(Duration::from_secs(90), pipe.read_line(&mut line)).await??;
        ensure!((1..=512).contains(&len), "missing grant");
        execute(serde_json::from_str(&line)?).await
    }
    .await;
    if run.is_err()
        && let Some(pid) = child.id()
    {
        // Give the helper a chance to reap its own VMM and clean its scratch.
        let _ = Command::new("/usr/bin/kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .status()
            .await;
    }
    let status = timeout(Duration::from_secs(25), child.wait()).await??;
    ensure!(status.success(), "lease cleanup failed");
    run
}

async fn report(
    client: &ReqwestRunnerClient,
    state: &RunnerState,
    id: i64,
    code: i32,
) -> Result<()> {
    let running = code == result::UNSPECIFIED;
    let now = chrono::Utc::now().to_rfc3339();
    let update = TaskState {
        id,
        result: code,
        started_at: running.then(|| now.clone()),
        stopped_at: (!running).then_some(now),
        steps: vec![],
    };
    for attempt in 0..3 {
        if client
            .update_task(
                state,
                UpdateTaskRequest {
                    state: update.clone(),
                    outputs: Default::default(),
                },
            )
            .await
            .is_ok()
        {
            return Ok(());
        }
        sleep(Duration::from_millis(300 << attempt)).await;
    }
    anyhow::bail!("task update not acknowledged")
}

async fn handle(
    client: &ReqwestRunnerClient,
    final_log: &ReqwestRunnerClient,
    state: &RunnerState,
    mode: Mode,
    sha: &str,
    shadow: Option<&str>,
    task: Task,
) -> Result<()> {
    let id = task.id;
    let accepted = match mode {
        Mode::Smoke => admission::admit(&task, sha).map(|()| sha),
        Mode::Workspace => admission::workspace_pin(&task, sha, shadow),
    };
    drop(task);
    let mut logs = LogStreamer::new(id);
    let mut success = false;
    if let Err(reason) = accepted {
        eprintln!("task {id}: rejected: {reason}");
        logs.add_line("Rejected: job does not match this runner's pinned KG policy");
    } else if let Ok(sha) = accepted
        && report(client, state, id, result::UNSPECIFIED).await.is_ok()
    {
        logs.add_line(match mode {
            Mode::Smoke => "Running pinned terraphim_codebase_eval recovery smoke in a networkless Firecracker guest",
            Mode::Workspace => "Running pinned KG workspace checks in a networkless Firecracker guest",
        });
        if logs.flush(client, state, false).await.is_ok() {
            match mode {
                Mode::Workspace => match workspace::run(sha).await {
                    Ok(summary) => {
                        logs.add_line(summary);
                        success = true;
                    }
                    Err(_) => logs.add_line(
                        "Workspace checks or cleanup not verified; no fallback execution",
                    ),
                },
                Mode::Smoke => {
                    success = smoke().await.is_ok();
                    if success {
                        logs.add_line("Warm build and quiesced Btrfs checkpoint verified");
                        logs.add_line("Injected load_fixture_toml failure (101); restored once; 11 passed, 0 failed; release verified");
                    } else {
                        logs.add_line("Checkpoint smoke failed; no fallback execution");
                    }
                }
            }
        } else {
            logs.add_line("Initial log delivery failed; job not started");
        }
    }
    // Closing the log can block on Gitea storage. Allow one longer request,
    // never replay a possibly accepted batch or expose the RPC response body.
    let started = std::time::Instant::now();
    let sealed = logs.flush(final_log, state, true).await.is_ok();
    if !sealed {
        eprintln!(
            "task {id}: final log not acknowledged after {} ms; execution_verified={success}",
            started.elapsed().as_millis()
        );
    }
    let code = if success && sealed {
        result::SUCCESS
    } else {
        result::FAILURE
    };
    report(client, state, id, code).await?;
    eprintln!("task {id}: terminal result {code} acknowledged");
    Ok(())
}

fn rpc_client(deadline: Duration) -> Result<ReqwestRunnerClient> {
    let http = reqwest::Client::builder()
        .no_proxy()
        // Keep the polling budget explicit; no implicit replay of other POSTs.
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(deadline)
        .build()?;
    Ok(ReqwestRunnerClient::with_http(SERVER, http))
}

async fn run() -> Result<()> {
    let mode = Mode::selected(env::var_os("KG_WORKSPACE").as_deref())?;
    let (name, label) = mode.identity();
    if env::args().nth(1).as_deref() == Some("self-test") {
        ensure!(env::args().len() == 2, "invalid invocation");
        match mode {
            Mode::Smoke => {
                smoke().await?;
                eprintln!("checkpoint recovery self-test passed");
            }
            Mode::Workspace => {
                let summary = workspace::run(&pinned_sha()?).await?;
                eprintln!("workspace self-test passed: {summary}");
            }
        }
        return Ok(());
    }
    let client = rpc_client(Duration::from_secs(25))?;
    // Each service registers in its own working directory. Never accept the other
    // service's .runner file, even if the operator points both at the same cwd.
    let file = Path::new(".runner");
    let labels = vec![label.to_owned()];
    if env::args().nth(1).as_deref() == Some("register") {
        ensure!(!file.try_exists()?, "already registered");
        let mut input = String::new();
        std::io::stdin().take(4096).read_to_string(&mut input)?;
        ensure!(!input.trim().is_empty(), "empty registration token");
        let info = client
            .register(RegisterRequest {
                token: input.trim().into(),
                name: name.into(),
                version: VERSION.into(),
                labels: labels.clone(),
            })
            .await?;
        ensure!(
            !info.uuid.is_empty()
                && !info.token.is_empty()
                && !info.ephemeral
                && (info.labels.is_empty() || info.labels == labels),
            "wrong registration"
        );
        let state = RunnerState {
            uuid: info.uuid,
            token: info.token,
            name: name.into(),
            version: VERSION.into(),
            labels,
            ephemeral: false,
        };
        state.save(file)?;
        eprintln!("registered {name} id={}", info.id);
        return Ok(());
    }
    ensure!(env::args().len() == 1, "invalid invocation");
    let sha = pinned_sha()?;
    let shadow = env::var_os("KG_SHADOW_SHA")
        .map(|v| {
            v.into_string()
                .map(|pin| pin.to_ascii_lowercase())
                .map_err(|_| anyhow::anyhow!("invalid shadow pin"))
        })
        .transpose()?;
    if let Some(pin) = &shadow {
        ensure!(
            matches!(mode, Mode::Workspace)
                && pin.len() == 40
                && pin.bytes().all(|b| b.is_ascii_hexdigit())
                && !pin.eq_ignore_ascii_case(&sha),
            "invalid shadow configuration"
        );
    }
    let state = RunnerState::load(file)?.context("not registered")?;
    ensure!(
        state.labels == labels && state.name == name && !state.ephemeral,
        "wrong identity"
    );
    let declared = poll::declare(
        &client,
        &state,
        DeclareRequest {
            version: VERSION.into(),
            labels: labels.clone(),
        },
    )
    .await?;
    ensure!(
        declared.labels.is_empty() || declared.labels == labels,
        "wrong labels"
    );
    eprintln!("declared {name} label={label}");
    let final_log = rpc_client(Duration::from_secs(60))?;
    let mut cursor = poll::Cursor::default();
    loop {
        if let Some(task) = cursor.fetch(&client, &state).await? {
            handle(
                &client,
                &final_log,
                &state,
                mode,
                &sha,
                shadow.as_deref(),
                task,
            )
            .await?;
        }
        sleep(Duration::from_secs(5)).await;
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    // Never print server-supplied error bodies, job input or credentials.
    if run().await.is_err() {
        eprintln!("KG runner stopped: configuration, registration or RPC failure");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn workspace_identity_requires_explicit_opt_in() {
        assert_eq!(Mode::selected(None).unwrap().identity(), (NAME, LABEL));
        assert_eq!(
            Mode::selected(Some(OsStr::new("0"))).unwrap().identity(),
            (NAME, LABEL)
        );
        assert_eq!(
            Mode::selected(Some(OsStr::new("1"))).unwrap().identity(),
            ("linux-laptop-gpu-kg-workspace", "terraphim-fc-workspace")
        );
        assert!(Mode::selected(Some(OsStr::new("true"))).is_err());
    }
}
