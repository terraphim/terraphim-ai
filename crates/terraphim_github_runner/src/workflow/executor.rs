//! Workflow execution with step-by-step snapshots
//!
//! Executes parsed workflows in a VM, creating snapshots after each successful step.

use crate::error::Result;
use crate::models::{ExecutionStatus, ExecutionStep, SnapshotId, WorkflowContext, WorkflowResult};
use crate::session::{Session, SessionManager, SessionState};
use crate::workflow::parser::{ParsedWorkflow, WorkflowStep};
use async_trait::async_trait;
use chrono::Utc;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// Trait for executing commands in a VM
#[async_trait]
pub trait CommandExecutor: Send + Sync {
    /// Execute a shell command in the VM
    async fn execute(
        &self,
        session: &Session,
        command: &str,
        timeout: Duration,
        working_dir: &str,
    ) -> Result<CommandResult>;

    /// Execute a command with workflow-provided environment values.
    async fn execute_with_environment(
        &self,
        session: &Session,
        command: &str,
        timeout: Duration,
        working_dir: &str,
        _environment: &std::collections::HashMap<String, String>,
    ) -> Result<CommandResult> {
        self.execute(session, command, timeout, working_dir).await
    }

    /// Create a snapshot of the current VM state
    async fn create_snapshot(&self, session: &Session, name: &str) -> Result<SnapshotId>;

    /// Rollback to a previous snapshot
    async fn rollback(&self, session: &Session, snapshot_id: &SnapshotId) -> Result<()>;
}

/// Result of executing a single command
#[derive(Debug, Clone)]
pub struct CommandResult {
    /// Exit code (0 = success)
    pub exit_code: i32,
    /// Standard output
    pub stdout: String,
    /// Standard error
    pub stderr: String,
    /// Execution duration
    pub duration: Duration,
}

impl CommandResult {
    /// Check if command succeeded
    pub fn success(&self) -> bool {
        self.exit_code == 0
    }
}

/// Mock command executor for testing
pub struct MockCommandExecutor {
    /// Simulated execution delay
    pub execution_delay: Duration,
    /// Commands that should fail (for testing)
    pub failing_commands: Vec<String>,
    /// Snapshot counter
    snapshot_counter: std::sync::atomic::AtomicU64,
}

impl Default for MockCommandExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl MockCommandExecutor {
    /// Create a new mock executor
    pub fn new() -> Self {
        Self {
            execution_delay: Duration::from_millis(10),
            failing_commands: Vec::new(),
            snapshot_counter: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Create an executor where specific commands fail
    pub fn with_failures(commands: Vec<String>) -> Self {
        Self {
            execution_delay: Duration::from_millis(10),
            failing_commands: commands,
            snapshot_counter: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

#[async_trait]
impl CommandExecutor for MockCommandExecutor {
    async fn execute(
        &self,
        _session: &Session,
        command: &str,
        _timeout: Duration,
        _working_dir: &str,
    ) -> Result<CommandResult> {
        // Simulate execution delay
        tokio::time::sleep(self.execution_delay).await;

        // Check if this command should fail
        let should_fail = self.failing_commands.iter().any(|c| command.contains(c));

        if should_fail {
            Ok(CommandResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("Simulated failure for command: {}", command),
                duration: self.execution_delay,
            })
        } else {
            Ok(CommandResult {
                exit_code: 0,
                stdout: format!("Successfully executed: {}", command),
                stderr: String::new(),
                duration: self.execution_delay,
            })
        }
    }

    async fn create_snapshot(&self, _session: &Session, name: &str) -> Result<SnapshotId> {
        let count = self
            .snapshot_counter
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(SnapshotId::new(format!("mock-snap-{}-{}", name, count)))
    }

    async fn rollback(&self, _session: &Session, _snapshot_id: &SnapshotId) -> Result<()> {
        Ok(())
    }
}

/// Command executor that runs commands directly on the host (no VM).
///
/// Used by the native Gitea runner's host route (#1910 M1). Each command runs via
/// `sh -c` in the step's working directory resolved against `base_dir`.
///
/// INVARIANT: this executor does not support snapshots/rollback (`create_snapshot`
/// and `rollback` return errors). Callers MUST construct the [`WorkflowExecutor`]
/// with `snapshot_on_success = false` and `auto_rollback = false`; otherwise every
/// step fails at snapshot time. The native runner sets these in `task_worker`.
///
/// On Unix each command owns a fresh process group so cancellation can kill
/// shell descendants. Runner service units must use systemd
/// `KillMode=control-group`: process-only or parent-PGID stop scripts cannot
/// reach these separate groups after an ungraceful runner termination.
pub struct HostCommandExecutor {
    base_dir: std::path::PathBuf,
    environment: BTreeMap<String, String>,
}

/// Kills an entire host-command process group if its execution future is
/// cancelled. `kill_on_drop` only covers the immediate shell; workflow steps
/// may spawn descendants which would otherwise outlive the runner task.
#[cfg(unix)]
struct ProcessGroupGuard {
    process_group_id: Option<i32>,
}

#[cfg(unix)]
impl ProcessGroupGuard {
    fn new(child_id: Option<u32>) -> Self {
        Self {
            process_group_id: child_id.and_then(|id| i32::try_from(id).ok()),
        }
    }

    fn disarm(&mut self) {
        self.process_group_id = None;
    }
}

#[cfg(unix)]
impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(process_group_id) = self.process_group_id {
            // SAFETY: `process_group_id` comes from the positive PID returned
            // by the child we started in a fresh process group. A negative PID
            // targets precisely that group; SIGKILL is async-signal-safe.
            unsafe {
                libc::kill(-process_group_id, libc::SIGKILL);
            }
        }
    }
}

impl HostCommandExecutor {
    /// Create a host executor whose commands run under `base_dir` (the checkout root).
    pub fn new(base_dir: impl Into<std::path::PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
            environment: BTreeMap::new(),
        }
    }

    /// Add environment defaults to every command spawned by this executor.
    ///
    /// Environment supplied for a workflow step is applied afterwards and
    /// therefore takes precedence over these task-context defaults.
    pub fn with_environment(
        mut self,
        environment: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        self.environment.extend(environment);
        self
    }

    /// Resolve a step `working_dir` against the checkout root.
    ///
    /// The default `/workspace` sentinel (and an empty string) map to `base_dir`;
    /// an absolute path is used as-is; a relative path is joined onto `base_dir`.
    fn resolve_dir(&self, working_dir: &str) -> std::path::PathBuf {
        if working_dir.is_empty() || working_dir == "/workspace" {
            return self.base_dir.clone();
        }
        let p = std::path::Path::new(working_dir);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.base_dir.join(p)
        }
    }
}

#[async_trait]
impl CommandExecutor for HostCommandExecutor {
    async fn execute(
        &self,
        session: &Session,
        command: &str,
        timeout: Duration,
        working_dir: &str,
    ) -> Result<CommandResult> {
        self.execute_with_environment(
            session,
            command,
            timeout,
            working_dir,
            &std::collections::HashMap::new(),
        )
        .await
    }

    async fn execute_with_environment(
        &self,
        _session: &Session,
        command: &str,
        timeout: Duration,
        working_dir: &str,
        environment: &std::collections::HashMap<String, String>,
    ) -> Result<CommandResult> {
        let start = std::time::Instant::now();
        let cwd = self.resolve_dir(working_dir);
        let mut command_process = tokio::process::Command::new("sh");
        command_process
            .arg("-c")
            .arg(command)
            .current_dir(&cwd)
            .envs(&self.environment)
            .envs(environment)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command_process.process_group(0);

        let child = command_process.spawn().map_err(|e| {
            crate::error::GitHubRunnerError::ExecutionFailed {
                command: command.to_string(),
                reason: format!("spawn failed: {e}"),
            }
        })?;

        #[cfg(unix)]
        let mut process_group_guard = ProcessGroupGuard::new(child.id());

        let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => {
                return Err(crate::error::GitHubRunnerError::ExecutionFailed {
                    command: command.to_string(),
                    reason: e.to_string(),
                });
            }
            Err(_) => {
                return Err(crate::error::GitHubRunnerError::Timeout {
                    operation: command.to_string(),
                    duration_ms: timeout.as_millis() as u64,
                });
            }
        };

        #[cfg(unix)]
        process_group_guard.disarm();

        Ok(CommandResult {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            duration: start.elapsed(),
        })
    }

    async fn create_snapshot(&self, _session: &Session, _name: &str) -> Result<SnapshotId> {
        Err(crate::error::GitHubRunnerError::SnapshotFailed(
            "snapshots are unsupported on the host command executor".to_string(),
        ))
    }

    async fn rollback(&self, _session: &Session, snapshot_id: &SnapshotId) -> Result<()> {
        Err(crate::error::GitHubRunnerError::RollbackFailed {
            snapshot_id: snapshot_id.to_string(),
            reason: "rollback is unsupported on the host command executor".to_string(),
        })
    }
}

/// Configuration for workflow execution
#[derive(Debug, Clone)]
pub struct WorkflowExecutorConfig {
    /// Create snapshot after each successful step
    pub snapshot_on_success: bool,
    /// Automatically rollback on failure
    pub auto_rollback: bool,
    /// Stop execution on first failure
    pub stop_on_failure: bool,
    /// Default timeout for steps without explicit timeout
    pub default_timeout: Duration,
    /// Maximum total execution time
    pub max_execution_time: Duration,
}

impl Default for WorkflowExecutorConfig {
    fn default() -> Self {
        Self {
            snapshot_on_success: true,
            auto_rollback: true,
            stop_on_failure: true,
            default_timeout: Duration::from_secs(300),
            max_execution_time: Duration::from_secs(3600),
        }
    }
}

/// Executes parsed workflows with snapshot management
pub struct WorkflowExecutor {
    /// Command executor for running commands in VM
    command_executor: Arc<dyn CommandExecutor>,
    /// Session manager for VM lifecycle
    session_manager: Arc<SessionManager>,
    /// Execution configuration
    config: WorkflowExecutorConfig,
}

impl WorkflowExecutor {
    /// Create a new workflow executor with mock executor (for testing)
    pub fn new(session_manager: Arc<SessionManager>, config: WorkflowExecutorConfig) -> Self {
        Self {
            command_executor: Arc::new(MockCommandExecutor::new()),
            session_manager,
            config,
        }
    }

    /// Create a workflow executor with a custom command executor
    pub fn with_executor(
        command_executor: Arc<dyn CommandExecutor>,
        session_manager: Arc<SessionManager>,
        config: WorkflowExecutorConfig,
    ) -> Self {
        Self {
            command_executor,
            session_manager,
            config,
        }
    }

    /// Execute a complete workflow: creates a session from the GitHub `context`,
    /// then delegates to
    /// [`execute_workflow_in_session`](Self::execute_workflow_in_session).
    pub async fn execute_workflow(
        &self,
        workflow: &ParsedWorkflow,
        context: &WorkflowContext,
    ) -> Result<WorkflowResult> {
        let session = self.session_manager.create_session(context).await?;
        let result = self.execute_workflow_in_session(workflow, &session).await;
        // Always release the VM after execution, regardless of success or failure.
        // Without this, every workflow leaks a Firecracker microVM.
        if let Err(e) = self.session_manager.release_session(&session.id).await {
            log::warn!("Failed to release session {}: {}", session.id, e);
        }
        result
    }

    /// Execute a workflow in a pre-created session.
    ///
    /// Protocol-neutral entrypoint (no GitHub event): the caller owns the session
    /// lifecycle, which lets the native Gitea runner interleave log streaming with
    /// step execution. `execute_workflow` is a thin wrapper that creates the
    /// session first, so step/failure/snapshot semantics are identical.
    pub async fn execute_workflow_in_session(
        &self,
        workflow: &ParsedWorkflow,
        session: &Session,
    ) -> Result<WorkflowResult> {
        let started_at = Utc::now();
        let mut executed_steps = Vec::new();
        let mut snapshots = Vec::new();
        let mut last_snapshot: Option<SnapshotId> = None;

        log::info!(
            "Starting workflow '{}' for session {}",
            workflow.name,
            session.id
        );

        // Update session state to executing
        self.session_manager
            .update_session_state(&session.id, SessionState::Executing)?;

        // Run setup commands first
        for setup_cmd in &workflow.setup_commands {
            log::debug!("Running setup command: {}", setup_cmd);
            let result = self
                .command_executor
                .execute_with_environment(
                    session,
                    setup_cmd,
                    self.config.default_timeout,
                    "/workspace",
                    &workflow.environment,
                )
                .await;

            if let Err(e) = result {
                log::error!("Setup command failed: {}", e);
                return self.build_failed_result(
                    &session.id,
                    executed_steps,
                    snapshots,
                    started_at,
                    format!("Setup failed: {}", e),
                );
            }

            let result = result.unwrap();
            if !result.success() {
                log::error!("Setup command failed with exit code {}", result.exit_code);
                return self.build_failed_result(
                    &session.id,
                    executed_steps,
                    snapshots,
                    started_at,
                    format!("Setup command failed: {}", result.stderr),
                );
            }
        }

        // Execute main workflow steps
        for (index, step) in workflow.steps.iter().enumerate() {
            log::info!(
                "Executing step {}/{}: {}",
                index + 1,
                workflow.steps.len(),
                step.name
            );

            let step_result = self.execute_step(
                session,
                step,
                index,
                &workflow.environment,
                &mut last_snapshot,
                &mut snapshots,
            );
            let step_result = step_result.await;

            match step_result {
                Ok(executed_step) => {
                    let step_succeeded = executed_step.status == ExecutionStatus::Success;
                    executed_steps.push(executed_step);

                    if !step_succeeded && self.config.stop_on_failure && !step.continue_on_error {
                        // Rollback if configured
                        if self.config.auto_rollback
                            && let Some(ref snapshot_id) = last_snapshot
                        {
                            log::info!("Rolling back to snapshot {}", snapshot_id);
                            let _ = self.command_executor.rollback(session, snapshot_id).await;
                        }

                        return self.build_failed_result(
                            &session.id,
                            executed_steps,
                            snapshots,
                            started_at,
                            format!("Step '{}' failed", step.name),
                        );
                    }
                }
                Err(e) => {
                    log::error!("Step execution error: {}", e);
                    executed_steps.push(ExecutionStep {
                        id: Uuid::new_v4(),
                        name: step.name.clone(),
                        command: step.command.clone(),
                        status: ExecutionStatus::Failed,
                        exit_code: None,
                        stdout: String::new(),
                        stderr: e.to_string(),
                        duration_ms: 0,
                        snapshot_id: None,
                        started_at: Utc::now(),
                        completed_at: Some(Utc::now()),
                    });

                    if self.config.stop_on_failure && !step.continue_on_error {
                        // Rollback if configured
                        if self.config.auto_rollback
                            && let Some(ref snapshot_id) = last_snapshot
                        {
                            log::info!("Rolling back to snapshot {}", snapshot_id);
                            let _ = self.command_executor.rollback(session, snapshot_id).await;
                        }

                        return self.build_failed_result(
                            &session.id,
                            executed_steps,
                            snapshots,
                            started_at,
                            format!("Step '{}' error: {}", step.name, e),
                        );
                    }
                }
            }
        }

        // Run cleanup commands (ignore failures)
        for cleanup_cmd in &workflow.cleanup_commands {
            log::debug!("Running cleanup command: {}", cleanup_cmd);
            let _ = self
                .command_executor
                .execute_with_environment(
                    session,
                    cleanup_cmd,
                    self.config.default_timeout,
                    "/workspace",
                    &workflow.environment,
                )
                .await;
        }

        // Update session state to completed
        self.session_manager
            .update_session_state(&session.id, SessionState::Completed)?;

        let completed_at = Utc::now();
        let total_duration = (completed_at - started_at).num_milliseconds() as u64;

        log::info!(
            "Workflow '{}' completed successfully in {}ms",
            workflow.name,
            total_duration
        );

        Ok(WorkflowResult {
            session_id: session.id.clone(),
            success: true,
            steps: executed_steps,
            total_duration_ms: total_duration,
            final_snapshot: snapshots.last().cloned(),
            summary: format!(
                "Workflow '{}' completed successfully in {}ms",
                workflow.name, total_duration
            ),
            lessons: Vec::new(),
            suggestions: Vec::new(),
        })
    }

    /// Execute a single workflow step
    async fn execute_step(
        &self,
        session: &Session,
        step: &WorkflowStep,
        index: usize,
        workflow_environment: &std::collections::HashMap<String, String>,
        last_snapshot: &mut Option<SnapshotId>,
        snapshots: &mut Vec<SnapshotId>,
    ) -> Result<ExecutionStep> {
        let timeout = Duration::from_secs(step.timeout_seconds);
        let start_time = std::time::Instant::now();

        // Step values override workflow and job values, which the parser has
        // already combined in declaration order.
        let mut environment = workflow_environment.clone();
        environment.extend(step.environment.clone());
        let result = self
            .command_executor
            .execute_with_environment(
                session,
                &step.command,
                timeout,
                &step.working_dir,
                &environment,
            )
            .await?;

        let duration = start_time.elapsed();
        let success = result.success();

        // Create snapshot on success if configured
        let snapshot_id = if success && self.config.snapshot_on_success {
            let snapshot_name = format!("step-{}-{}", index, sanitize_name(&step.name));
            match self
                .command_executor
                .create_snapshot(session, &snapshot_name)
                .await
            {
                Ok(id) => {
                    log::debug!("Created snapshot {} after step '{}'", id, step.name);
                    // Record snapshot in session manager
                    self.session_manager.add_snapshot(&session.id, id.clone())?;
                    snapshots.push(id.clone());
                    *last_snapshot = Some(id.clone());
                    Some(id)
                }
                Err(e) => {
                    log::warn!(
                        "Failed to create snapshot after step '{}': {}",
                        step.name,
                        e
                    );
                    None
                }
            }
        } else {
            None
        };

        let completed_at = Utc::now();
        Ok(ExecutionStep {
            id: Uuid::new_v4(),
            name: step.name.clone(),
            command: step.command.clone(),
            status: if success {
                ExecutionStatus::Success
            } else {
                ExecutionStatus::Failed
            },
            exit_code: Some(result.exit_code),
            stdout: result.stdout,
            stderr: result.stderr,
            duration_ms: duration.as_millis() as u64,
            snapshot_id,
            started_at: completed_at - chrono::Duration::milliseconds(duration.as_millis() as i64),
            completed_at: Some(completed_at),
        })
    }

    /// Build a failed workflow result
    fn build_failed_result(
        &self,
        session_id: &crate::models::SessionId,
        steps: Vec<ExecutionStep>,
        snapshots: Vec<SnapshotId>,
        started_at: chrono::DateTime<Utc>,
        error_message: String,
    ) -> Result<WorkflowResult> {
        // Update session state to failed
        let _ = self
            .session_manager
            .update_session_state(session_id, SessionState::Failed);

        let completed_at = Utc::now();
        let total_duration = (completed_at - started_at).num_milliseconds() as u64;

        Ok(WorkflowResult {
            session_id: session_id.clone(),
            success: false,
            steps,
            total_duration_ms: total_duration,
            final_snapshot: snapshots.last().cloned(),
            summary: format!("Workflow failed: {}", error_message),
            lessons: Vec::new(),
            suggestions: Vec::new(),
        })
    }

    /// Get the session manager
    pub fn session_manager(&self) -> &Arc<SessionManager> {
        &self.session_manager
    }

    /// Get the current configuration
    pub fn config(&self) -> &WorkflowExecutorConfig {
        &self.config
    }
}

/// Sanitize a name for use in snapshot identifiers
fn sanitize_name(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{GitHubEvent, GitHubEventType, RepositoryInfo};
    use crate::session::SessionManagerConfig;
    use std::collections::HashMap;

    fn create_test_event() -> GitHubEvent {
        GitHubEvent {
            event_type: GitHubEventType::PullRequest,
            action: Some("opened".to_string()),
            repository: RepositoryInfo {
                full_name: "test/repo".to_string(),
                clone_url: None,
                default_branch: Some("main".to_string()),
            },
            pull_request: None,
            git_ref: None,
            sha: Some("abc123".to_string()),
            extra: HashMap::new(),
        }
    }

    fn create_simple_workflow() -> ParsedWorkflow {
        ParsedWorkflow {
            name: "Test Workflow".to_string(),
            trigger: "push".to_string(),
            environment: HashMap::new(),
            setup_commands: vec!["echo setup".to_string()],
            steps: vec![
                WorkflowStep {
                    name: "Build".to_string(),
                    command: "cargo build".to_string(),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: false,
                    timeout_seconds: 300,
                    environment: Default::default(),
                    source_index: 0,
                },
                WorkflowStep {
                    name: "Test".to_string(),
                    command: "cargo test".to_string(),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: false,
                    timeout_seconds: 300,
                    environment: Default::default(),
                    source_index: 0,
                },
            ],
            cleanup_commands: vec!["echo cleanup".to_string()],
            cache_paths: vec![],
            total_source_steps: 2,
        }
    }

    #[tokio::test]
    async fn test_execute_workflow_success() {
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let executor = WorkflowExecutor::new(session_manager, WorkflowExecutorConfig::default());

        let workflow = create_simple_workflow();
        let context = WorkflowContext::new(create_test_event());

        let result = executor
            .execute_workflow(&workflow, &context)
            .await
            .unwrap();

        assert!(result.success);
        assert_eq!(result.steps.len(), 2);
        // Should have a final snapshot from the last successful step
        assert!(result.final_snapshot.is_some());
        // Verify each step has a snapshot
        assert!(result.steps.iter().all(|s| s.snapshot_id.is_some()));
    }

    #[tokio::test]
    async fn test_execute_workflow_with_failure() {
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let mock_executor = Arc::new(MockCommandExecutor::with_failures(vec![
            "cargo test".to_string(),
        ]));

        let executor = WorkflowExecutor::with_executor(
            mock_executor,
            session_manager,
            WorkflowExecutorConfig::default(),
        );

        let workflow = create_simple_workflow();
        let context = WorkflowContext::new(create_test_event());

        let result = executor
            .execute_workflow(&workflow, &context)
            .await
            .unwrap();

        assert!(!result.success);
        assert!(result.summary.contains("failed"));
        // First step succeeded, second failed
        assert_eq!(result.steps.len(), 2);
        assert_eq!(result.steps[0].status, ExecutionStatus::Success);
        assert_eq!(result.steps[1].status, ExecutionStatus::Failed);
        // First step should have snapshot, second shouldn't
        assert!(result.steps[0].snapshot_id.is_some());
        assert!(result.steps[1].snapshot_id.is_none());
    }

    #[tokio::test]
    async fn test_execute_workflow_continue_on_error() {
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let mock_executor = Arc::new(MockCommandExecutor::with_failures(vec![
            "cargo test".to_string(),
        ]));

        let executor = WorkflowExecutor::with_executor(
            mock_executor,
            session_manager,
            WorkflowExecutorConfig {
                stop_on_failure: false,
                ..Default::default()
            },
        );

        let workflow = ParsedWorkflow {
            name: "Test Workflow".to_string(),
            trigger: "push".to_string(),
            environment: HashMap::new(),
            setup_commands: vec![],
            steps: vec![
                WorkflowStep {
                    name: "Build".to_string(),
                    command: "cargo build".to_string(),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: true,
                    timeout_seconds: 300,
                    environment: Default::default(),
                    source_index: 0,
                },
                WorkflowStep {
                    name: "Test".to_string(),
                    command: "cargo test".to_string(),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: true, // Continue even if this fails
                    timeout_seconds: 300,
                    environment: Default::default(),
                    source_index: 0,
                },
                WorkflowStep {
                    name: "Deploy".to_string(),
                    command: "deploy.sh".to_string(),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: false,
                    timeout_seconds: 300,
                    environment: Default::default(),
                    source_index: 0,
                },
            ],
            cleanup_commands: vec![],
            cache_paths: vec![],
            total_source_steps: 0,
        };

        let context = WorkflowContext::new(create_test_event());

        let result = executor
            .execute_workflow(&workflow, &context)
            .await
            .unwrap();

        // All steps executed even though one failed
        assert_eq!(result.steps.len(), 3);
        assert_eq!(result.steps[0].status, ExecutionStatus::Success);
        assert_eq!(result.steps[1].status, ExecutionStatus::Failed);
        assert_eq!(result.steps[2].status, ExecutionStatus::Success);
    }

    #[tokio::test]
    async fn test_setup_command_failure() {
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let mock_executor = Arc::new(MockCommandExecutor::with_failures(vec![
            "setup-fail".to_string(),
        ]));

        let executor = WorkflowExecutor::with_executor(
            mock_executor,
            session_manager,
            WorkflowExecutorConfig::default(),
        );

        let workflow = ParsedWorkflow {
            name: "Test Workflow".to_string(),
            trigger: "push".to_string(),
            environment: HashMap::new(),
            setup_commands: vec!["setup-fail".to_string()],
            steps: vec![WorkflowStep {
                name: "Build".to_string(),
                command: "cargo build".to_string(),
                working_dir: "/workspace".to_string(),
                continue_on_error: false,
                timeout_seconds: 300,
                environment: Default::default(),
                source_index: 0,
            }],
            cleanup_commands: vec![],
            cache_paths: vec![],
            total_source_steps: 0,
        };

        let context = WorkflowContext::new(create_test_event());

        let result = executor
            .execute_workflow(&workflow, &context)
            .await
            .unwrap();

        assert!(!result.success);
        assert!(result.summary.contains("Setup"));
        // No main steps executed
        assert_eq!(result.steps.len(), 0);
    }

    #[tokio::test]
    async fn test_snapshot_creation_on_success() {
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let executor = WorkflowExecutor::new(
            session_manager.clone(),
            WorkflowExecutorConfig {
                snapshot_on_success: true,
                ..Default::default()
            },
        );

        let workflow = create_simple_workflow();
        let context = WorkflowContext::new(create_test_event());

        let result = executor
            .execute_workflow(&workflow, &context)
            .await
            .unwrap();

        assert!(result.success);
        // Should have a final snapshot
        assert!(result.final_snapshot.is_some());

        // Verify each step has a snapshot_id
        for step in &result.steps {
            assert!(step.snapshot_id.is_some());
        }
    }

    #[tokio::test]
    async fn test_no_snapshot_when_disabled() {
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let executor = WorkflowExecutor::new(
            session_manager,
            WorkflowExecutorConfig {
                snapshot_on_success: false,
                ..Default::default()
            },
        );

        let workflow = create_simple_workflow();
        let context = WorkflowContext::new(create_test_event());

        let result = executor
            .execute_workflow(&workflow, &context)
            .await
            .unwrap();

        assert!(result.success);
        // No final snapshot
        assert!(result.final_snapshot.is_none());
        // No snapshots on individual steps
        assert!(result.steps.iter().all(|s| s.snapshot_id.is_none()));
    }

    #[test]
    fn test_sanitize_name() {
        assert_eq!(sanitize_name("Build Step"), "build-step");
        assert_eq!(sanitize_name("Test 123!"), "test-123-");
        assert_eq!(sanitize_name("cargo-build"), "cargo-build");
        assert_eq!(
            sanitize_name("Step_With_Underscores"),
            "step-with-underscores"
        );
    }

    #[test]
    fn test_command_result_success() {
        let result = CommandResult {
            exit_code: 0,
            stdout: "ok".to_string(),
            stderr: String::new(),
            duration: Duration::from_millis(100),
        };
        assert!(result.success());

        let failed_result = CommandResult {
            exit_code: 1,
            stdout: String::new(),
            stderr: "error".to_string(),
            duration: Duration::from_millis(100),
        };
        assert!(!failed_result.success());
    }

    /// Stop-on-failure returns a result *prefix*, so the caller cannot tell from
    /// `WorkflowResult.steps` alone which source rows exist. Parsing a workflow
    /// whose first executable step fails must still expose the correct source
    /// indices and the full YAML step count (Refs #101, terraphim/gitea#96).
    #[tokio::test]
    async fn failing_first_step_keeps_source_indices_and_total_count() {
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let mock_executor = Arc::new(MockCommandExecutor::with_failures(vec![
            "echo A".to_string(),
        ]));
        let executor = WorkflowExecutor::with_executor(
            mock_executor,
            session_manager,
            WorkflowExecutorConfig {
                snapshot_on_success: false,
                auto_rollback: false,
                stop_on_failure: true,
                ..Default::default()
            },
        );

        // checkout (dropped) -> A (fails) -> B (never executed)
        let yaml = "jobs:\n  j:\n    steps:\n      - uses: actions/checkout@v4\n      - name: A\n        run: echo A\n      - name: B\n        run: echo B\n";
        let workflow = crate::workflow::parser::parse_single_workflow_yaml(yaml).unwrap();
        assert_eq!(workflow.source_steps(), vec![1, 2]);
        assert_eq!(workflow.total_source_steps(), 3);

        let context = WorkflowContext::new(create_test_event());
        let result = executor
            .execute_workflow(&workflow, &context)
            .await
            .unwrap();

        assert!(!result.success, "first step failed so the job failed");
        assert_eq!(
            result.steps.len(),
            1,
            "stop-on-failure yields a prefix only"
        );
        // The data S3 needs to paint the right rows: the failed row is source
        // ordinal 1, and ordinals 0 and 2 were not executed by this loop.
        assert_eq!(workflow.steps[0].source_index, 1);
        assert_eq!(workflow.total_source_steps(), 3);
    }
}
