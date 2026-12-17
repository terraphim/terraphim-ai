//! Runner-owned recovery is a single step attempt, not a second workflow or job.
use super::kg::FAILURE;
use super::{
    CommandExecutor, CommandResult, WorkflowExecutor, WorkflowExecutorConfig,
    parse_single_workflow_yaml,
};
use crate::{
    GitHubRunnerError, Result, Session, SessionId, SessionManager, SessionManagerConfig,
    SessionStartSpec, SnapshotId, WorkflowResult,
};
use async_trait::async_trait;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BUILD: &str = "bash kg-step build";
const TEST: &str = "bash kg-step test";
const YAML: &str = "name: KG\njobs:\n  canary:\n    runs-on: terraphim-fc-canary\n    steps:\n      - name: Step 1\n        run: bash kg-step build\n      - name: Step 2\n        run: bash kg-step test\n";

#[derive(Clone, Copy, Debug)]
enum Call {
    Run(&'static str, i32, &'static str),
    Transport,
    Capture,
    CaptureError,
    ForeignCapture,
    Restore,
    RestoreError,
}
use Call::*;
const BUILT: Call = Run(BUILD, 0, "");
const INJECTED: Call = Run(TEST, 101, FAILURE);
const PASSED: Call = Run(TEST, 0, "");

// Consume the expected sequence: missing, extra, out-of-order and replayed
// operations all fail the test, independently of the reported workflow result.
struct Script {
    vm_id: String,
    calls: Mutex<VecDeque<Call>>,
    mismatches: Mutex<Vec<Call>>,
}
impl Script {
    fn unexpected<T>(&self, call: Call) -> Result<T> {
        self.mismatches.lock().unwrap().push(call);
        Err(GitHubRunnerError::Internal(format!(
            "unexpected call: {call:?}"
        )))
    }
    fn next(&self, session: &Session) -> Call {
        assert_eq!(session.vm_id, self.vm_id);
        self.calls
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected extra call")
    }
}

#[async_trait]
impl CommandExecutor for Script {
    async fn execute(
        &self,
        session: &Session,
        command: &str,
        timeout: Duration,
        dir: &str,
    ) -> Result<CommandResult> {
        assert_eq!((timeout, dir), (Duration::from_secs(1800), "/workspace"));
        match self.next(session) {
            Run(expected, exit_code, stderr) => {
                assert_eq!(command, expected);
                Ok(CommandResult {
                    exit_code,
                    stdout: format!("{command}: {exit_code}"),
                    stderr: stderr.into(),
                    duration: Duration::ZERO,
                })
            }
            Transport => {
                assert_eq!(command, TEST);
                Err(GitHubRunnerError::Internal("transport lost".into()))
            }
            other => self.unexpected(other),
        }
    }
    async fn create_snapshot(&self, session: &Session, _: &str) -> Result<SnapshotId> {
        match self.next(session) {
            Capture => Ok(SnapshotId(format!("{}:build", session.vm_id))),
            ForeignCapture => Ok(SnapshotId("foreign:build".into())),
            CaptureError => Err(GitHubRunnerError::SnapshotFailed("capture refused".into())),
            other => self.unexpected(other),
        }
    }
    async fn rollback(&self, session: &Session, id: &SnapshotId) -> Result<()> {
        assert_eq!(id.0, format!("{}:build", session.vm_id));
        match self.next(session) {
            Restore => Ok(()),
            RestoreError => Err(GitHubRunnerError::Internal("restore refused".into())),
            other => self.unexpected(other),
        }
    }
}

async fn run(kg: bool, expected: &[Call]) -> WorkflowResult {
    let manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
    let session = manager
        .create_session_from_spec(&SessionStartSpec {
            session_id: SessionId::new(),
            vm_type: Some("kg-canary".into()),
        })
        .await
        .unwrap();
    let script = Arc::new(Script {
        vm_id: session.vm_id.clone(),
        calls: Mutex::new(expected.iter().copied().collect()),
        mismatches: Mutex::default(),
    });
    let config = if kg {
        // Match the native worker prior to applying the opt-in builder.
        WorkflowExecutorConfig {
            snapshot_on_success: false,
            auto_rollback: false,
            ..Default::default()
        }
    } else {
        WorkflowExecutorConfig::default()
    };
    let exec = WorkflowExecutor::with_executor(script.clone(), manager.clone(), config);
    let exec = if kg { exec.with_kg_checkpoints() } else { exec };
    let workflow = parse_single_workflow_yaml(YAML).unwrap();
    let result = exec
        .execute_workflow_in_session(&workflow, &session)
        .await
        .unwrap();
    manager.release_session(&session.id).await.unwrap();
    assert!(script.mismatches.lock().unwrap().is_empty());
    assert!(
        script.calls.lock().unwrap().is_empty(),
        "executor skipped a required call"
    );
    result
}

#[tokio::test]
async fn retries_same_test_once_and_retains_the_first_diagnostic() {
    let result = run(true, &[BUILT, Capture, INJECTED, Restore, PASSED]).await;
    assert!(result.success);
    assert_eq!(result.steps.len(), 2);
    let step = &result.steps[1];
    assert_eq!(step.command, TEST);
    assert_eq!(step.exit_code, Some(0));
    assert!(step.stdout.contains("bash kg-step test: 0"));
    assert!(step.stdout.contains(FAILURE));
}

#[tokio::test]
async fn second_injected_failure_is_terminal() {
    let result = run(true, &[BUILT, Capture, INJECTED, Restore, INJECTED]).await;
    assert!(!result.success);
    assert_eq!(result.steps.len(), 2);
    assert_eq!(result.steps[1].exit_code, Some(101));
}

#[tokio::test]
async fn restore_failure_keeps_original_failure_without_replay() {
    let result = run(true, &[BUILT, Capture, INJECTED, RestoreError]).await;
    assert!(!result.success);
    let step = &result.steps[1];
    assert_eq!(step.exit_code, Some(101));
    assert!(step.stderr.contains(FAILURE));
    assert!(step.stderr.contains("restore refused"));
}

#[tokio::test]
async fn capture_failure_stops_before_test() {
    let result = run(true, &[BUILT, CaptureError]).await;
    assert!(!result.success);
    assert_eq!(result.steps.len(), 1);
    assert!(result.steps[0].stderr.contains("capture refused"));
}

#[tokio::test]
async fn foreign_checkpoint_stops_before_replayable_step() {
    let result = run(true, &[BUILT, ForeignCapture]).await;
    assert!(!result.success);
    assert_eq!(result.steps.len(), 1);
    assert!(result.steps[0].snapshot_id.is_none());
}

#[tokio::test]
async fn unexpected_exit_unverified_101_and_transport_are_not_retried() {
    for (call, code) in [
        (Run(TEST, 1, FAILURE), Some(1)),
        (Run(TEST, 101, "unrelated failure"), Some(101)),
        (Transport, None),
    ] {
        let result = run(true, &[BUILT, Capture, call]).await;
        assert!(!result.success);
        assert_eq!(result.steps[1].exit_code, code);
    }
}

#[tokio::test]
async fn ordinary_defaults_snapshot_successes_but_do_not_retry_after_rollback() {
    let ok = run(false, &[BUILT, Capture, PASSED, Capture]).await;
    assert!(ok.success);
    let failed = run(false, &[BUILT, Capture, INJECTED, Restore]).await;
    assert!(!failed.success);
    assert_eq!(failed.steps[1].exit_code, Some(101));
}

#[tokio::test]
async fn dispatch_cannot_report_success_without_confirmed_release() {
    struct LostRelease;
    #[async_trait]
    impl crate::VmProvider for LostRelease {
        async fn allocate(&self, _: &str) -> Result<(String, Duration)> {
            Ok(("fixture".into(), Duration::ZERO))
        }
        async fn release(&self, id: &str) -> Result<()> {
            assert_eq!(id, "fixture");
            Err(GitHubRunnerError::Timeout {
                operation: "release".into(),
                duration_ms: 1000,
            })
        }
    }
    let manager = Arc::new(SessionManager::with_provider(
        Arc::new(LostRelease),
        SessionManagerConfig {
            default_vm_type: "kg-canary".into(),
            ..Default::default()
        },
    ));
    let script = Arc::new(Script {
        vm_id: "fixture".into(),
        calls: Mutex::new([BUILT, Capture, PASSED].into()),
        mismatches: Mutex::default(),
    });
    let executor = WorkflowExecutor::with_executor(script, manager.clone(), Default::default())
        .with_kg_checkpoints();
    let event = crate::GitHubEvent {
        event_type: crate::GitHubEventType::WorkflowDispatch,
        action: None,
        repository: crate::RepositoryInfo {
            full_name: "terraphim/terraphim-kg-agents".into(),
            clone_url: None,
            default_branch: None,
        },
        pull_request: None,
        git_ref: None,
        sha: None,
        extra: Default::default(),
    };
    let result = executor
        .execute_workflow(
            &parse_single_workflow_yaml(YAML).unwrap(),
            &crate::WorkflowContext::new(event),
        )
        .await;
    assert!(matches!(
        result,
        Err(GitHubRunnerError::Timeout {
            duration_ms: 1000,
            ..
        })
    ));
    assert_eq!(manager.active_session_count(), 0);
}
