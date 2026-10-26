use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use serde_json::json;
use terraphim_gitea_runner::types::Task;
use terraphim_gitea_runner::workflow_payload;
use terraphim_github_runner::{
    CommandExecutor, HostCommandExecutor, HostVmProvider, SessionId, SessionManager,
    SessionManagerConfig, SessionStartSpec,
};

fn task_payload(command: &str) -> serde_json::Value {
    let yaml = format!(
        "name: native-ci\njobs:\n  build:\n    runs-on: terraphim-native\n    steps:\n      - name: Context\n        run: {command}\n"
    );
    json!({
        "id": "3533",
        "workflowPayload": base64::engine::general_purpose::STANDARD.encode(yaml),
        "context": {
            "github": {
                "sha": "0123456789abcdef0123456789abcdef01234567",
                "ref": "refs/heads/task/3533-runner-github-sha",
                "event_name": "push",
                "repository": "terraphim/terraphim-ai"
            }
        },
        "secrets": {},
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
async fn task_context_is_exported_by_the_real_host_executor() {
    let task: Task = serde_json::from_value(task_payload(
        r#"printf '%s|%s|%s|%s|%s' "$GITHUB_SHA" "$GITEA_SHA" "$GITHUB_REF" "$GITHUB_EVENT_NAME" "$GITHUB_REPOSITORY""#,
    ))
    .expect("real task payload");
    let workflow = workflow_payload::compile_task(&task).expect("compiled workflow payload");
    let (_manager, session, checkout) = host_session().await;
    let executor = HostCommandExecutor::new(checkout.path())
        .with_environment(workflow_payload::step_environment(&task));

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
refs/heads/task/3533-runner-github-sha|push|terraphim/terraphim-ai"
    );
}

#[tokio::test]
async fn workflow_assignment_overrides_task_context_default() {
    let task: Task = serde_json::from_value(task_payload(
        r#"GITHUB_SHA=workflow-value sh -c 'printf %s "$GITHUB_SHA"'"#,
    ))
    .expect("real task payload");
    let workflow = workflow_payload::compile_task(&task).expect("compiled workflow payload");
    let (_manager, session, checkout) = host_session().await;
    let executor = HostCommandExecutor::new(checkout.path())
        .with_environment(workflow_payload::step_environment(&task));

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
    assert_eq!(result.stdout, "workflow-value");
}
