//! Synthetic workflow_dispatch recovery proof. No GitHub API or webhook traffic.
use serde_json::json;
use std::{env, process::ExitCode, sync::Arc};
use terraphim_github_runner::{
    GitHubEvent, GitHubEventType, RepositoryInfo, SessionManager, SessionManagerConfig,
    WorkflowContext, WorkflowExecutor, parse_single_workflow_yaml, workflow::kg::KgClient,
};

const WORKFLOW: &str = "name: KG
jobs:
  canary:
    runs-on: terraphim-fc-canary
    steps:
      - name: Step 1
        run: bash kg-step build
      - name: Step 2
        run: bash kg-step test
";
const FAILURE: &str = "test manifest::tests::load_fixture_toml ... FAILED (101)";
const PASSED: &str = "test result: ok. 11 passed; 0 failed;";

async fn proof() -> Option<Vec<&'static str>> {
    if env::var("RUNNER_KG_CHECKPOINTS").as_deref() != Ok("1") {
        return None;
    }
    let client = Arc::new(
        KgClient::new(
            &env::var("FCCTL_URL").ok()?,
            env::var("FIRECRACKER_AUTH_TOKEN").ok()?,
            env::var("FCCTL_KG_LEASE").ok()?,
        )
        .ok()?,
    );
    let manager = Arc::new(SessionManager::with_provider(
        client.clone(),
        SessionManagerConfig {
            default_vm_type: "kg-canary".into(),
            ..Default::default()
        },
    ));
    let executor =
        WorkflowExecutor::with_executor(client, manager, Default::default()).with_kg_checkpoints();
    let context = WorkflowContext::new(GitHubEvent {
        event_type: GitHubEventType::WorkflowDispatch,
        repository: RepositoryInfo {
            full_name: "terraphim/terraphim-kg-agents".into(),
            clone_url: None,
            default_branch: None,
        },
        action: None,
        pull_request: None,
        git_ref: None,
        sha: None,
        extra: Default::default(),
    });
    // The shared fixture parser defaults its trigger metadata to Gitea.
    let mut workflow = parse_single_workflow_yaml(WORKFLOW).ok()?;
    workflow.trigger = "workflow_dispatch".into();
    let result = executor.execute_workflow(&workflow, &context).await.ok()?;
    let [build, test] = result.steps.as_slice() else {
        return None;
    };
    if !result.success
        || build.exit_code != Some(0)
        || build.snapshot_id.is_none()
        || test.exit_code != Some(0)
    {
        return None;
    }

    // Only publish matched diagnostics, never raw guest output or session metadata.
    let mut lines = test.stdout.lines();
    let failure = lines.next()?;
    if failure.starts_with(PASSED) && lines.next().is_none() {
        return Some(vec![PASSED]);
    }
    let retry = lines.next()?.strip_prefix("retry: ")?;
    (failure == FAILURE && retry.starts_with(PASSED) && lines.next().is_none())
        .then_some(vec![FAILURE, PASSED])
}

#[tokio::main]
async fn main() -> ExitCode {
    let Some(logs) = proof().await else {
        println!("{}", json!({"success": false, "logs": []}));
        return ExitCode::FAILURE;
    };
    println!("{}", json!({"success": true, "logs": logs}));
    ExitCode::SUCCESS
}
