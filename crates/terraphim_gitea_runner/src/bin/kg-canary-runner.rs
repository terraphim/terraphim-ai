//! Dedicated repository runner for a single operator-pinned recovery smoke test.
//! Never execute workflow input or provide job credentials to the guest.
#[path = "kg_canary/admission.rs"]
mod admission;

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
    state: &RunnerState,
    sha: &str,
    task: Task,
) -> Result<()> {
    let id = task.id;
    let accepted = admission::admit(&task, sha);
    drop(task);
    let mut logs = LogStreamer::new(id);
    let mut success = false;
    if let Err(reason) = accepted {
        eprintln!("task {id}: rejected: {reason}");
        logs.add_line("Rejected: expected pinned KG recovery smoke job only");
    } else if report(client, state, id, result::UNSPECIFIED).await.is_ok() {
        logs.add_line("Running pinned terraphim_codebase_eval recovery smoke in a networkless Firecracker guest");
        if logs.flush(client, state, false).await.is_ok() {
            success = smoke().await.is_ok();
        }
        if success {
            logs.add_line("Warm build and quiesced Btrfs checkpoint verified");
            logs.add_line("Injected load_fixture_toml failure (101); restored once; 11 passed, 0 failed; release verified");
        } else {
            logs.add_line("Checkpoint smoke failed; no fallback execution");
        }
    }
    let sealed = logs.flush(client, state, true).await.is_ok();
    let code = if success && sealed {
        result::SUCCESS
    } else {
        result::FAILURE
    };
    report(client, state, id, code).await?;
    eprintln!("task {id}: terminal result {code} acknowledged");
    Ok(())
}

async fn run() -> Result<()> {
    if env::args().nth(1).as_deref() == Some("self-test") {
        smoke().await?;
        eprintln!("checkpoint recovery self-test passed");
        return Ok(());
    }
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(25))
        .build()?;
    let client = ReqwestRunnerClient::with_http(SERVER, http);
    let file = Path::new(".runner");
    let labels = vec![LABEL.to_owned()];
    if env::args().nth(1).as_deref() == Some("register") {
        ensure!(!file.try_exists()?, "already registered");
        let mut input = String::new();
        std::io::stdin().take(4096).read_to_string(&mut input)?;
        ensure!(!input.trim().is_empty(), "empty registration token");
        let info = client
            .register(RegisterRequest {
                token: input.trim().into(),
                name: NAME.into(),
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
            name: NAME.into(),
            version: VERSION.into(),
            labels,
            ephemeral: false,
        };
        state.save(file)?;
        eprintln!("registered {NAME} id={}", info.id);
        return Ok(());
    }
    ensure!(env::args().len() == 1, "invalid invocation");
    let sha = env::var("KG_PINNED_SHA")?;
    ensure!(
        sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid pin"
    );
    let state = RunnerState::load(file)?.context("not registered")?;
    ensure!(
        state.labels == labels && state.name == NAME && !state.ephemeral,
        "wrong identity"
    );
    let declared = client
        .declare(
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
    eprintln!("declared {NAME} label={LABEL}");
    let mut version = 0;
    loop {
        let response = client.fetch_task(&state, version).await?;
        version = response.tasks_version;
        if let Some(task) = response.task {
            handle(&client, &state, &sha, task).await?;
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
