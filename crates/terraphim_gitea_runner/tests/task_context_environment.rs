use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use serde_json::json;
use terraphim_gitea_runner::types::Task;
use terraphim_gitea_runner::workflow_payload;
use terraphim_github_runner::{
    CommandExecutor, HostCommandExecutor, HostVmProvider, SessionId, SessionManager,
    SessionManagerConfig, SessionStartSpec, WorkflowExecutor, WorkflowExecutorConfig,
};

fn task_payload(yaml: &str) -> serde_json::Value {
    json!({
        "id": "3533",
        "workflowPayload": base64::engine::general_purpose::STANDARD.encode(yaml),
        "context": {
            "github": {
                "sha": "0123456789abcdef0123456789abcdef01234567",
                "ref": "refs/heads/task/3533-runner-github-sha",
                "event_name": "push",
                "repository": "terraphim/terraphim-ai",
                "token": "context-token-must-not-be-exported",
                "untrusted_field": "context-value-must-not-be-exported"
            }
        },
        "secrets": {
            "PAYLOAD_SECRET": "payload-secret-must-not-be-exported",
            "GITHUB_TOKEN": "payload-token-must-not-be-exported"
        },
        "vars": {},
        "needs": {}
    })
}

async fn host_session() -> (
    Arc<SessionManager>,
    terraphim_github_runner::Session,
    tempfile::TempDir,
) {
    let checkout = tempfile::tempdir().expect("temporary checkout");
    let manager = Arc::new(SessionManager::with_provider(
        Arc::new(HostVmProvider),
        SessionManagerConfig::default(),
    ));
    let session = manager
        .create_session_from_spec(&SessionStartSpec {
            session_id: SessionId::new(),
            vm_type: None,
        })
        .await
        .expect("host session");
    (manager, session, checkout)
}

#[tokio::test]
async fn task_context_is_exported_without_payload_credentials() {
    let yaml = r#"name: native-ci
jobs:
  build:
    runs-on: terraphim-native
    steps:
      - name: Context
        run: printf '%s|%s|%s|%s|%s|%s|%s|%s' "$GITHUB_SHA" "$GITEA_SHA" "$GITHUB_REF" "$GITHUB_EVENT_NAME" "$GITHUB_REPOSITORY" "${PAYLOAD_SECRET+x}" "${GITHUB_TOKEN+x}" "${UNTRUSTED_FIELD+x}"
"#;
    let task: Task = serde_json::from_value(task_payload(yaml)).expect("real task payload");
    let workflow = workflow_payload::compile_task(&task).expect("compiled workflow payload");
    let (_manager, session, checkout) = host_session().await;
    let executor = HostCommandExecutor::new(checkout.path())
        .with_environment(workflow_payload::step_environment(&task).unwrap());

    let result = executor
        .execute(
            &session,
            &workflow.steps[0].command,
            Duration::from_secs(10),
            &workflow.steps[0].working_dir,
        )
        .await
        .expect("real host command");

    assert!(result.success(), "stderr: {}", result.stderr);
    assert_eq!(
        result.stdout,
        "0123456789abcdef0123456789abcdef01234567|\
0123456789abcdef0123456789abcdef01234567|\
refs/heads/task/3533-runner-github-sha|push|terraphim/terraphim-ai|||"
    );
}

#[tokio::test]
async fn runner_context_overrides_workflow_job_and_step_spoofing() {
    let yaml = r#"name: native-ci
env:
  GITHUB_SHA: workflow-sha
  GITHUB_REF: workflow-ref
jobs:
  build:
    runs-on: terraphim-native
    env:
      GITHUB_REF: job-ref
      GITEA_SHA: job-sha
    steps:
      - name: Job environment
        run: printf '%s|%s|%s' "$GITHUB_SHA" "$GITHUB_REF" "$GITEA_SHA"
      - name: Step environment
        env:
          GITHUB_SHA: step-sha
        run: printf '%s|%s|%s' "$GITHUB_SHA" "$GITHUB_REF" "$GITEA_SHA"
"#;
    let task: Task = serde_json::from_value(task_payload(yaml)).expect("real task payload");
    let workflow = workflow_payload::compile_task(&task).expect("compiled workflow payload");
    let (manager, session, checkout) = host_session().await;
    let executor = Arc::new(
        HostCommandExecutor::new(checkout.path())
            .with_environment(workflow_payload::step_environment(&task).unwrap()),
    );
    let workflow_executor = WorkflowExecutor::with_executor(
        executor,
        manager,
        WorkflowExecutorConfig {
            snapshot_on_success: false,
            auto_rollback: false,
            ..WorkflowExecutorConfig::default()
        },
    );

    let result = workflow_executor
        .execute_workflow_in_session(&workflow, &session)
        .await
        .expect("real host workflow");

    assert!(result.success);
    assert_eq!(result.steps.len(), 2);
    assert_eq!(
        result.steps[0].stdout,
        "0123456789abcdef0123456789abcdef01234567|refs/heads/task/3533-runner-github-sha|0123456789abcdef0123456789abcdef01234567"
    );
    assert_eq!(result.steps[1].stdout, result.steps[0].stdout);
}
