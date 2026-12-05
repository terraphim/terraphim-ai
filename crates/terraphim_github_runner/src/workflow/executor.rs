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
use std::io::{Read, Seek};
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
    step_outputs: tokio::sync::Mutex<BTreeMap<String, BTreeMap<String, String>>>,
    file_environment: tokio::sync::Mutex<BTreeMap<String, String>>,
    file_paths: tokio::sync::Mutex<Vec<String>>,
    action_state: tokio::sync::Mutex<BTreeMap<String, BTreeMap<String, String>>>,
    job_temp: std::path::PathBuf,
    /// When armed, a timed-out or cancelled step also kills every process left
    /// in the runner's cgroup, which reaches descendants that left the step's
    /// process group (#3688).
    unit_cgroup: Option<std::sync::Arc<super::unit_cgroup::UnitCgroup>>,
}

const INTERNAL_STEP_ID_ENV: &str = "TERRAPHIM_INTERNAL_STEP_ID";
const INTERNAL_ACTION_KEY_ENV: &str = "TERRAPHIM_INTERNAL_ACTION_KEY";
const INTERNAL_POST_ENV: &str = "TERRAPHIM_INTERNAL_ACTION_POST";
const INTERNAL_ACTION_REPOSITORY_ENV: &str = "TERRAPHIM_INTERNAL_ACTION_REPOSITORY";
const INTERNAL_ACTION_REVISION_ENV: &str = "TERRAPHIM_INTERNAL_ACTION_REVISION";
const INTERNAL_ACTION_MAIN_PATH_ENV: &str = "TERRAPHIM_INTERNAL_ACTION_MAIN_PATH";
const INTERNAL_ACTION_MAIN_OBJECT_ENV: &str = "TERRAPHIM_INTERNAL_ACTION_MAIN_OBJECT";
const INTERNAL_ACTION_POST_PATH_ENV: &str = "TERRAPHIM_INTERNAL_ACTION_POST_PATH";
const INTERNAL_ACTION_POST_OBJECT_ENV: &str = "TERRAPHIM_INTERNAL_ACTION_POST_OBJECT";
const INTERNAL_ACTION_PROGRAM_ENV: &str = "TERRAPHIM_INTERNAL_ACTION_PROGRAM";
const INTERNAL_ACTION_MAIN_ENTRYPOINT_ENV: &str = "TERRAPHIM_INTERNAL_ACTION_MAIN_ENTRYPOINT";
const INTERNAL_ACTION_POST_ENTRYPOINT_ENV: &str = "TERRAPHIM_INTERNAL_ACTION_POST_ENTRYPOINT";
const MAX_FILE_COMMAND_BYTES: u64 = 1024 * 1024;

struct GitHubOutputFile {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl GitHubOutputFile {
    fn create(directory: &std::path::Path, name: &str) -> Result<Self> {
        let path = directory.join(format!("{name}-{}", Uuid::new_v4()));
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(|error| {
            crate::error::GitHubRunnerError::ExecutionFailed {
                command: "workflow output setup".to_string(),
                reason: format!("create private workflow file-command file: {error}"),
            }
        })?;
        Ok(Self { path, file })
    }

    fn read_key_values(mut self, label: &str) -> Result<BTreeMap<String, String>> {
        self.file.rewind().map_err(output_read_error)?;
        let mut bytes = Vec::new();
        self.file
            .by_ref()
            .take(MAX_FILE_COMMAND_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(output_read_error)?;
        if bytes.len() as u64 > MAX_FILE_COMMAND_BYTES {
            return Err(crate::error::GitHubRunnerError::ExecutionFailed {
                command: "workflow output capture".to_string(),
                reason: format!(
                    "{label} exceeds the {MAX_FILE_COMMAND_BYTES}-byte native runner limit"
                ),
            });
        }
        let contents = String::from_utf8(bytes).map_err(|_| {
            crate::error::GitHubRunnerError::ExecutionFailed {
                command: "workflow output capture".to_string(),
                reason: format!("{label} is not valid UTF-8"),
            }
        })?;
        parse_file_command_key_values(&contents, label)
    }

    fn read_lines(mut self, label: &str) -> Result<Vec<String>> {
        self.file.rewind().map_err(output_read_error)?;
        let mut bytes = Vec::new();
        self.file
            .by_ref()
            .take(MAX_FILE_COMMAND_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(output_read_error)?;
        if bytes.len() as u64 > MAX_FILE_COMMAND_BYTES {
            return Err(crate::error::GitHubRunnerError::ExecutionFailed {
                command: "workflow file command capture".to_string(),
                reason: format!(
                    "{label} exceeds the {MAX_FILE_COMMAND_BYTES}-byte native runner limit"
                ),
            });
        }
        let contents = String::from_utf8(bytes).map_err(|_| {
            crate::error::GitHubRunnerError::ExecutionFailed {
                command: "workflow file command capture".to_string(),
                reason: format!("{label} is not valid UTF-8"),
            }
        })?;
        let mut values = Vec::new();
        for (line, value) in contents.lines().enumerate() {
            if value.is_empty()
                || value.contains('\0')
                || value.contains(':')
                || !std::path::Path::new(value).is_absolute()
            {
                return Err(crate::error::GitHubRunnerError::ExecutionFailed {
                    command: "workflow file command capture".to_string(),
                    reason: format!("malformed {label} line {}", line + 1),
                });
            }
            values.push(value.to_string());
        }
        Ok(values)
    }
}

impl Drop for GitHubOutputFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn output_read_error(error: std::io::Error) -> crate::error::GitHubRunnerError {
    crate::error::GitHubRunnerError::ExecutionFailed {
        command: "workflow output capture".to_string(),
        reason: format!("read GITHUB_OUTPUT: {error}"),
    }
}

fn parse_file_command_key_values(contents: &str, label: &str) -> Result<BTreeMap<String, String>> {
    let mut outputs = BTreeMap::new();
    let mut offset = 0;
    let mut line_number = 1;
    while offset < contents.len() {
        let (line, next_offset) = file_command_line(contents, offset);
        if line.is_empty() {
            offset = next_offset;
            line_number += 1;
            continue;
        }

        let equals = line.find('=');
        let heredoc = line.find("<<");
        if let Some(heredoc) =
            heredoc.filter(|heredoc| equals.is_none_or(|equals| *heredoc < equals))
        {
            let name = &line[..heredoc];
            let delimiter = &line[heredoc + 2..];
            if !valid_output_component(name) || delimiter.is_empty() || delimiter.contains('\0') {
                return Err(malformed_file_command(label, line_number, None));
            }

            let command_line = line_number;
            let value_start = next_offset;
            let mut delimiter_offset = next_offset;
            let mut delimiter_line = line_number + 1;
            loop {
                if delimiter_offset >= contents.len() {
                    return Err(malformed_file_command(
                        label,
                        command_line,
                        Some("unterminated"),
                    ));
                }
                let (candidate, candidate_next) = file_command_line(contents, delimiter_offset);
                if candidate == delimiter {
                    let value_end =
                        strip_file_command_separator(contents, value_start, delimiter_offset);
                    insert_file_command_value(
                        &mut outputs,
                        name,
                        &contents[value_start..value_end],
                        label,
                        command_line,
                    )?;
                    offset = candidate_next;
                    line_number = delimiter_line + 1;
                    break;
                }
                delimiter_offset = candidate_next;
                delimiter_line += 1;
            }
            continue;
        }

        let (name, value) = line.split_once('=').ok_or_else(|| {
            crate::error::GitHubRunnerError::ExecutionFailed {
                command: "workflow output capture".to_string(),
                reason: format!("malformed {label} line {}; expected key=value", line_number),
            }
        })?;
        if !valid_output_component(name) || value.contains('\0') {
            return Err(malformed_file_command(label, line_number, None));
        }
        insert_file_command_value(&mut outputs, name, value, label, line_number)?;
        offset = next_offset;
        line_number += 1;
    }
    Ok(outputs)
}

fn file_command_line(contents: &str, offset: usize) -> (&str, usize) {
    let remainder = &contents[offset..];
    let (raw_line, next_offset) = match remainder.find('\n') {
        Some(end) => (&remainder[..end], offset + end + 1),
        None => (remainder, contents.len()),
    };
    (raw_line.strip_suffix('\r').unwrap_or(raw_line), next_offset)
}

fn strip_file_command_separator(contents: &str, value_start: usize, value_end: usize) -> usize {
    if value_end == value_start {
        return value_end;
    }
    if contents[..value_end].ends_with("\r\n") {
        value_end - 2
    } else if contents.as_bytes()[value_end - 1] == b'\n' {
        value_end - 1
    } else {
        value_end
    }
}

fn insert_file_command_value(
    outputs: &mut BTreeMap<String, String>,
    name: &str,
    value: &str,
    label: &str,
    line_number: usize,
) -> Result<()> {
    if value.contains('\0') {
        return Err(malformed_file_command(label, line_number, None));
    }
    if outputs.contains_key(name) {
        return Err(crate::error::GitHubRunnerError::ExecutionFailed {
            command: "workflow output capture".to_string(),
            reason: format!("duplicate {label} name at line {line_number}"),
        });
    }
    outputs.insert(name.to_string(), value.to_string());
    Ok(())
}

fn malformed_file_command(
    label: &str,
    line_number: usize,
    kind: Option<&str>,
) -> crate::error::GitHubRunnerError {
    let reason = match kind {
        Some("unterminated") => format!("unterminated {label} command at line {line_number}"),
        _ => format!("malformed {label} line {line_number}"),
    };
    crate::error::GitHubRunnerError::ExecutionFailed {
        command: "workflow output capture".to_string(),
        reason,
    }
}

fn valid_output_component(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn resolve_step_output_value(
    value: &str,
    outputs: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<String> {
    if !value.contains("${{") {
        return Ok(value.to_string());
    }
    let expression = value
        .strip_prefix("${{")
        .and_then(|value| value.strip_suffix("}}"))
        .map(str::trim)
        .ok_or_else(|| crate::error::GitHubRunnerError::ExecutionFailed {
            command: "workflow output substitution".to_string(),
            reason:
                "embedded step-output expressions are unsupported; use a whole-value expression"
                    .to_string(),
        })?;
    let segments: Vec<&str> = expression.split('.').collect();
    if segments.len() != 4
        || segments[0] != "steps"
        || segments[2] != "outputs"
        || !valid_output_component(segments[1])
        || !valid_output_component(segments[3])
    {
        return Err(crate::error::GitHubRunnerError::ExecutionFailed {
            command: "workflow output substitution".to_string(),
            reason: "unsupported step-output expression; expected steps.<id>.outputs.<name>"
                .to_string(),
        });
    }
    outputs
        .get(segments[1])
        .and_then(|step| step.get(segments[3]))
        .cloned()
        .ok_or_else(|| crate::error::GitHubRunnerError::ExecutionFailed {
            command: "workflow output substitution".to_string(),
            reason: format!(
                "step output `steps.{}.outputs.{}` is unavailable",
                segments[1], segments[3]
            ),
        })
}

/// Kills an entire host-command process group if its execution future times
/// out or is cancelled. `kill_on_drop` only covers the immediate shell;
/// workflow steps may spawn descendants which would otherwise outlive the
/// runner task. The process group is the first line of defence; a descendant
/// that moved to its own process group (nextest runs every test that way) is
/// reached only by the armed cgroup cleanup that follows it (#3688).
#[cfg(unix)]
struct ProcessGroupGuard {
    process_group_id: Option<i32>,
    unit_cgroup: Option<std::sync::Arc<super::unit_cgroup::UnitCgroup>>,
}

#[cfg(unix)]
impl ProcessGroupGuard {
    fn new(
        child_id: Option<u32>,
        unit_cgroup: Option<std::sync::Arc<super::unit_cgroup::UnitCgroup>>,
    ) -> Self {
        Self {
            process_group_id: child_id.and_then(|id| i32::try_from(id).ok()),
            unit_cgroup,
        }
    }

    /// The step finished on its own: leave its background processes alone,
    /// since a later step may use them. Task end cleans them up.
    fn disarm(&mut self) {
        self.process_group_id = None;
        self.unit_cgroup = None;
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
        if let Some(unit_cgroup) = self.unit_cgroup.take() {
            match unit_cgroup.kill_all_but_self() {
                Ok(0) => {}
                Ok(killed) => log::warn!(
                    "step timed out or was cancelled: killed {killed} process(es) left in {}",
                    unit_cgroup.procs_path().display()
                ),
                Err(error) => log::error!("step cleanup could not empty the cgroup: {error}"),
            }
        }
    }
}

impl HostCommandExecutor {
    /// Create a host executor whose commands run under `base_dir` (the checkout root).
    pub fn new(base_dir: impl Into<std::path::PathBuf>) -> Self {
        let base_dir = base_dir.into();
        let job_temp =
            std::env::temp_dir().join(format!("terraphim-runner-job-{}", Uuid::new_v4()));
        let _ = std::fs::create_dir(&job_temp);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&job_temp, std::fs::Permissions::from_mode(0o700));
        }
        let mut environment = BTreeMap::new();
        environment.insert(
            "RUNNER_TEMP".to_string(),
            job_temp.to_string_lossy().into_owned(),
        );
        environment.insert(
            "GITHUB_WORKSPACE".to_string(),
            base_dir.to_string_lossy().into_owned(),
        );
        Self {
            base_dir,
            environment,
            step_outputs: tokio::sync::Mutex::new(BTreeMap::new()),
            file_environment: tokio::sync::Mutex::new(BTreeMap::new()),
            file_paths: tokio::sync::Mutex::new(Vec::new()),
            action_state: tokio::sync::Mutex::new(BTreeMap::new()),
            job_temp,
            unit_cgroup: None,
        }
    }

    /// Arm cgroup cleanup on step timeout and cancellation. Pass the result of
    /// [`super::unit_cgroup::UnitCgroup::detect`], which refuses a cgroup this
    /// process shares with its parent. Without it only the step's process
    /// group is killed.
    pub fn with_unit_cgroup(
        mut self,
        unit_cgroup: Option<std::sync::Arc<super::unit_cgroup::UnitCgroup>>,
    ) -> Self {
        self.unit_cgroup = unit_cgroup;
        self
    }

    /// Configure the absolute, runner-owned persistent tool cache used by
    /// setup actions. The cache survives per-job cleanup and is restricted to
    /// the runner OS account.
    pub fn with_tool_cache_dir(mut self, path: impl AsRef<std::path::Path>) -> Result<Self> {
        let path = prepare_runner_tool_cache(path.as_ref())?;
        self.environment.insert(
            "RUNNER_TOOL_CACHE".to_string(),
            path.to_string_lossy().into_owned(),
        );
        Ok(self)
    }

    /// Store the job event in the private per-job directory for JavaScript
    /// actions using `@actions/github` context discovery.
    pub fn with_event_payload(mut self, payload: &serde_json::Value) -> Result<Self> {
        let bytes = serde_json::to_vec(payload).map_err(|error| {
            crate::error::GitHubRunnerError::ExecutionFailed {
                command: "workflow event setup".to_string(),
                reason: format!("serialize event payload: {error}"),
            }
        })?;
        if bytes.len() as u64 > MAX_FILE_COMMAND_BYTES {
            return Err(crate::error::GitHubRunnerError::ExecutionFailed {
                command: "workflow event setup".to_string(),
                reason: format!(
                    "GITHUB_EVENT_PATH payload exceeds the {MAX_FILE_COMMAND_BYTES}-byte native runner limit"
                ),
            });
        }
        let path = self.job_temp.join("event.json");
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        use std::io::Write;
        options
            .open(&path)
            .and_then(|mut file| file.write_all(&bytes))
            .map_err(|error| crate::error::GitHubRunnerError::ExecutionFailed {
                command: "workflow event setup".to_string(),
                reason: format!("write private GITHUB_EVENT_PATH file: {error}"),
            })?;
        self.environment.insert(
            "GITHUB_EVENT_PATH".to_string(),
            path.to_string_lossy().into_owned(),
        );
        Ok(self)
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
        let mut step_environment = environment.clone();
        let step_id = step_environment.remove(INTERNAL_STEP_ID_ENV);
        let action_key = step_environment.remove(INTERNAL_ACTION_KEY_ENV);
        let is_post = step_environment.remove(INTERNAL_POST_ENV).is_some();
        let action_program = step_environment.remove(INTERNAL_ACTION_PROGRAM_ENV);
        let is_action_runtime = action_program.is_some();
        let action_entrypoint = step_environment.remove(if is_post {
            INTERNAL_ACTION_POST_ENTRYPOINT_ENV
        } else {
            INTERNAL_ACTION_MAIN_ENTRYPOINT_ENV
        });
        step_environment.remove(if is_post {
            INTERNAL_ACTION_MAIN_ENTRYPOINT_ENV
        } else {
            INTERNAL_ACTION_POST_ENTRYPOINT_ENV
        });
        verify_action_integrity(&mut step_environment, is_post).await?;
        let known_outputs = self.step_outputs.lock().await.clone();
        if command.contains("${{") {
            return Err(crate::error::GitHubRunnerError::ExecutionFailed {
                command: command.to_string(),
                reason: "Actions expressions in `run` commands are unsupported; pass step outputs through an environment value"
                    .to_string(),
            });
        }
        for value in step_environment.values_mut() {
            *value = resolve_step_output_value(value, &known_outputs)?;
        }
        step_environment.extend(self.file_environment.lock().await.clone());
        for (name, value) in &self.environment {
            if is_runner_reserved_git_environment(name)
                || is_runner_reserved_context_environment(name)
            {
                step_environment.insert(name.clone(), value.clone());
            }
        }
        if is_action_runtime && step_environment.contains_key("NODE_OPTIONS") {
            return Err(crate::error::GitHubRunnerError::ExecutionFailed {
                command: "trusted JavaScript action environment".to_string(),
                reason: "NODE_OPTIONS is reserved and cannot be supplied to action runtimes"
                    .to_string(),
            });
        }
        if let Some(action_key) = action_key.as_ref().filter(|_| is_post)
            && let Some(state) = self.action_state.lock().await.get(action_key).cloned()
        {
            step_environment.extend(
                state
                    .into_iter()
                    .map(|(key, value)| (format!("STATE_{key}"), value)),
            );
        }
        let paths = self.file_paths.lock().await.clone();
        if !paths.is_empty() {
            let inherited = step_environment
                .get("PATH")
                .cloned()
                .or_else(|| self.environment.get("PATH").cloned())
                .or_else(|| std::env::var("PATH").ok())
                .unwrap_or_default();
            step_environment.insert(
                "PATH".to_string(),
                paths
                    .into_iter()
                    .chain(std::iter::once(inherited))
                    .collect::<Vec<_>>()
                    .join(":"),
            );
        }
        let output_file = GitHubOutputFile::create(&self.job_temp, "output")?;
        let environment_file = GitHubOutputFile::create(&self.job_temp, "env")?;
        let path_file = GitHubOutputFile::create(&self.job_temp, "path")?;
        let state_file = GitHubOutputFile::create(&self.job_temp, "state")?;
        step_environment.insert(
            "GITHUB_OUTPUT".to_string(),
            output_file.path.to_string_lossy().into_owned(),
        );
        step_environment.insert(
            "GITHUB_ENV".to_string(),
            environment_file.path.to_string_lossy().into_owned(),
        );
        step_environment.insert(
            "GITHUB_PATH".to_string(),
            path_file.path.to_string_lossy().into_owned(),
        );
        step_environment.insert(
            "GITHUB_STATE".to_string(),
            state_file.path.to_string_lossy().into_owned(),
        );
        let mut command_process =
            if let (Some(program), Some(entrypoint)) = (action_program, action_entrypoint) {
                let mut process = tokio::process::Command::new(program);
                process.arg(entrypoint);
                process
            } else {
                let mut process = tokio::process::Command::new("sh");
                process.args(["-e", "-c"]).arg(command);
                process
            };
        command_process
            .current_dir(&cwd)
            .envs(&self.environment)
            .envs(&step_environment)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        if is_action_runtime {
            command_process.env_remove("NODE_OPTIONS");
        }
        #[cfg(unix)]
        command_process.process_group(0);

        let child = command_process.spawn().map_err(|e| {
            crate::error::GitHubRunnerError::ExecutionFailed {
                command: command.to_string(),
                reason: format!("spawn failed: {e}"),
            }
        })?;

        #[cfg(unix)]
        let mut process_group_guard = ProcessGroupGuard::new(child.id(), self.unit_cgroup.clone());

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

        let outputs = output_file.read_key_values("GITHUB_OUTPUT")?;
        if let Some(step_id) = step_id.as_ref() {
            self.step_outputs
                .lock()
                .await
                .insert(step_id.clone(), outputs);
        }
        let new_environment = environment_file.read_key_values("GITHUB_ENV")?;
        for name in new_environment.keys() {
            if !valid_environment_name(name)
                || name.starts_with("GITHUB_")
                || name.starts_with("RUNNER_")
                || is_internal_action_environment(name)
                || is_runner_reserved_git_environment(name)
                || name == "NODE_OPTIONS"
            {
                return Err(crate::error::GitHubRunnerError::ExecutionFailed {
                    command: "workflow environment capture".to_string(),
                    reason: format!("GITHUB_ENV variable `{name}` is invalid or reserved"),
                });
            }
        }
        self.file_environment.lock().await.extend(new_environment);
        let new_paths = path_file.read_lines("GITHUB_PATH")?;
        self.file_paths.lock().await.splice(0..0, new_paths);
        if let Some(action_key) = action_key {
            self.action_state
                .lock()
                .await
                .insert(action_key, state_file.read_key_values("GITHUB_STATE")?);
        } else {
            let _ = state_file.read_key_values("GITHUB_STATE")?;
        }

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

fn valid_environment_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn is_runner_reserved_git_environment(name: &str) -> bool {
    name.starts_with("GIT_CONFIG_")
        || matches!(
            name,
            "GIT_TERMINAL_PROMPT" | "GIT_ASKPASS" | "GCM_INTERACTIVE"
        )
}

fn is_runner_reserved_context_environment(name: &str) -> bool {
    matches!(
        name,
        "RUNNER_TEMP"
            | "RUNNER_TOOL_CACHE"
            | "GITHUB_WORKSPACE"
            | "GITHUB_EVENT_PATH"
            | "GITHUB_API_URL"
            | "GITHUB_GRAPHQL_URL"
            | "GITHUB_SERVER_URL"
            | "GITHUB_REPOSITORY"
            | "GITHUB_SHA"
            | "GITEA_SHA"
            | "GITHUB_REF"
            | "GITHUB_EVENT_NAME"
    )
}

/// Create and validate a persistent runner tool cache.
pub fn prepare_runner_tool_cache(path: &std::path::Path) -> Result<std::path::PathBuf> {
    if !path.is_absolute() {
        return Err(crate::error::GitHubRunnerError::ExecutionFailed {
            command: "runner tool-cache setup".to_string(),
            reason: "RUNNER_TOOL_CACHE must be an absolute path".to_string(),
        });
    }
    if let Ok(metadata) = std::fs::symlink_metadata(path)
        && (metadata.file_type().is_symlink() || !metadata.is_dir())
    {
        return Err(crate::error::GitHubRunnerError::ExecutionFailed {
            command: "runner tool-cache setup".to_string(),
            reason: "RUNNER_TOOL_CACHE must be a real directory, not a symlink or file".to_string(),
        });
    }
    std::fs::create_dir_all(path).map_err(|error| {
        crate::error::GitHubRunnerError::ExecutionFailed {
            command: "runner tool-cache setup".to_string(),
            reason: format!("create RUNNER_TOOL_CACHE: {error}"),
        }
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(
            |error| crate::error::GitHubRunnerError::ExecutionFailed {
                command: "runner tool-cache setup".to_string(),
                reason: format!("protect RUNNER_TOOL_CACHE: {error}"),
            },
        )?;
        let metadata = std::fs::symlink_metadata(path).map_err(|error| {
            crate::error::GitHubRunnerError::ExecutionFailed {
                command: "runner tool-cache setup".to_string(),
                reason: format!("inspect RUNNER_TOOL_CACHE: {error}"),
            }
        })?;
        // SAFETY: `geteuid` has no arguments or memory-safety preconditions.
        let runner_uid = unsafe { libc::geteuid() };
        if metadata.mode() & 0o777 != 0o700 || metadata.uid() != runner_uid {
            return Err(crate::error::GitHubRunnerError::ExecutionFailed {
                command: "runner tool-cache setup".to_string(),
                reason: "RUNNER_TOOL_CACHE must be owned by the runner user with mode 0700"
                    .to_string(),
            });
        }
    }
    std::fs::canonicalize(path).map_err(|error| crate::error::GitHubRunnerError::ExecutionFailed {
        command: "runner tool-cache setup".to_string(),
        reason: format!("resolve RUNNER_TOOL_CACHE: {error}"),
    })
}

async fn action_git(
    repository: &std::path::Path,
    arguments: &[&str],
) -> std::io::Result<std::process::Output> {
    tokio::process::Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .output()
        .await
}

async fn verify_action_integrity(
    environment: &mut std::collections::HashMap<String, String>,
    is_post: bool,
) -> Result<()> {
    let entrypoint_kind = if is_post { "post" } else { "main" };
    let repository = environment.remove(INTERNAL_ACTION_REPOSITORY_ENV);
    let revision = environment.remove(INTERNAL_ACTION_REVISION_ENV);
    let main_path = environment.remove(INTERNAL_ACTION_MAIN_PATH_ENV);
    let main_object = environment.remove(INTERNAL_ACTION_MAIN_OBJECT_ENV);
    let post_path = environment.remove(INTERNAL_ACTION_POST_PATH_ENV);
    let post_object = environment.remove(INTERNAL_ACTION_POST_OBJECT_ENV);
    let Some(repository) = repository else {
        return Ok(());
    };
    let (Some(revision), Some(path), Some(object)) = (
        revision,
        if is_post { post_path } else { main_path },
        if is_post { post_object } else { main_object },
    ) else {
        return Err(integrity_error(
            "trusted action integrity metadata is incomplete",
        ));
    };
    let repository = std::fs::canonicalize(repository)
        .map_err(|_| integrity_error("action checkout is unavailable"))?;
    let relative = std::path::Path::new(&path);
    if relative.is_absolute()
        || relative.components().any(|component| {
            !matches!(
                component,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        return Err(integrity_error("trusted action entrypoint path is invalid"));
    }
    let file = std::fs::canonicalize(repository.join(relative))
        .map_err(|_| integrity_error("action entrypoint is unavailable"))?;
    if !file.starts_with(&repository) || !file.is_file() {
        return Err(integrity_error("action entrypoint escapes its checkout"));
    }

    let head = action_git(&repository, &["rev-parse", "HEAD"])
        .await
        .map_err(|_| integrity_error("cannot read action checkout HEAD"))?;
    let pinned_spec = format!("{revision}:{path}");
    let pinned = action_git(&repository, &["rev-parse", &pinned_spec])
        .await
        .map_err(|_| integrity_error("cannot resolve pinned action object"))?;
    let hash = action_git(
        &repository,
        &[
            "hash-object",
            "--no-filters",
            file.to_string_lossy().as_ref(),
        ],
    )
    .await
    .map_err(|_| integrity_error("cannot hash action entrypoint"))?;
    let blob = action_git(&repository, &["cat-file", "blob", &object])
        .await
        .map_err(|_| integrity_error("cannot read pinned action blob"))?;
    let bytes = tokio::fs::read(&file)
        .await
        .map_err(|_| integrity_error("cannot read action entrypoint"))?;
    let output_value =
        |output: &std::process::Output| String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !head.status.success() {
        return Err(integrity_error("cannot read action checkout HEAD"));
    }
    if !pinned.status.success() {
        return Err(integrity_error(&format!(
            "cannot resolve {entrypoint_kind} action entrypoint at pinned revision"
        )));
    }
    if !hash.status.success() {
        return Err(integrity_error(&format!(
            "cannot hash {entrypoint_kind} action worktree entrypoint"
        )));
    }
    if !blob.status.success() {
        return Err(integrity_error(&format!(
            "cannot read {entrypoint_kind} pinned action blob"
        )));
    }
    if !output_value(&head).eq_ignore_ascii_case(&revision) {
        return Err(integrity_error("action checkout HEAD differs from pin"));
    }
    if output_value(&pinned) != object {
        return Err(integrity_error(&format!(
            "{entrypoint_kind} action object metadata differs from pinned revision"
        )));
    }
    if output_value(&hash) != object {
        return Err(integrity_error(&format!(
            "{entrypoint_kind} action worktree hash differs from pinned object"
        )));
    }
    if blob.stdout != bytes {
        return Err(integrity_error(&format!(
            "{entrypoint_kind} action raw blob bytes differ from worktree entrypoint"
        )));
    }
    Ok(())
}

fn integrity_error(reason: &str) -> crate::error::GitHubRunnerError {
    crate::error::GitHubRunnerError::ExecutionFailed {
        command: "pinned action entrypoint integrity".to_string(),
        reason: reason.to_string(),
    }
}

impl Drop for HostCommandExecutor {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.job_temp);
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

        // JavaScript action post hooks run in reverse registration order. The
        // resolver only admits `post-if: success()`, so reaching this loop is
        // the complete condition evaluation for the supported subset.
        for (index, step) in workflow.steps.iter().enumerate().rev() {
            let Some(post_command) = step.post_command.as_deref() else {
                continue;
            };
            require_action_execution_metadata(step, true)?;
            let mut environment = workflow.environment.clone();
            environment.retain(|name, _| !is_internal_action_environment(name));
            environment.extend(step.environment.clone());
            environment.insert(INTERNAL_ACTION_KEY_ENV.to_string(), format!("step-{index}"));
            environment.insert(INTERNAL_POST_ENV.to_string(), "1".to_string());
            let result = self
                .command_executor
                .execute_with_environment(
                    session,
                    post_command,
                    Duration::from_secs(step.timeout_seconds),
                    &step.working_dir,
                    &environment,
                )
                .await?;
            if !result.success() {
                return self.build_failed_result(
                    &session.id,
                    executed_steps,
                    snapshots,
                    started_at,
                    format!("Post hook for '{}' failed", step.name),
                );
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
        require_action_execution_metadata(step, false)?;

        // Step values override workflow and job values, which the parser has
        // already combined in declaration order.
        let mut environment = workflow_environment.clone();
        environment.retain(|name, _| !is_internal_action_environment(name));
        environment.extend(step.environment.clone());
        environment.remove(INTERNAL_STEP_ID_ENV);
        environment.remove(INTERNAL_ACTION_KEY_ENV);
        environment.remove(INTERNAL_POST_ENV);
        if step.action_runtime != Some(crate::workflow::parser::ActionRuntime::JavaScript) {
            for name in [
                INTERNAL_ACTION_PROGRAM_ENV,
                INTERNAL_ACTION_MAIN_ENTRYPOINT_ENV,
                INTERNAL_ACTION_POST_ENTRYPOINT_ENV,
                INTERNAL_ACTION_REPOSITORY_ENV,
                INTERNAL_ACTION_REVISION_ENV,
                INTERNAL_ACTION_MAIN_PATH_ENV,
                INTERNAL_ACTION_MAIN_OBJECT_ENV,
                INTERNAL_ACTION_POST_PATH_ENV,
                INTERNAL_ACTION_POST_OBJECT_ENV,
            ] {
                environment.remove(name);
            }
        }
        environment.insert(INTERNAL_ACTION_KEY_ENV.to_string(), format!("step-{index}"));
        if let Some(step_id) = &step.id {
            environment.insert(INTERNAL_STEP_ID_ENV.to_string(), step_id.clone());
        }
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

fn is_internal_action_environment(name: &str) -> bool {
    name.starts_with("TERRAPHIM_INTERNAL_")
}

fn require_action_execution_metadata(step: &WorkflowStep, is_post: bool) -> Result<()> {
    if step.action_runtime != Some(crate::workflow::parser::ActionRuntime::JavaScript) {
        return Ok(());
    }
    let entrypoint = if is_post {
        INTERNAL_ACTION_POST_ENTRYPOINT_ENV
    } else {
        INTERNAL_ACTION_MAIN_ENTRYPOINT_ENV
    };
    for name in [INTERNAL_ACTION_PROGRAM_ENV, entrypoint] {
        if step
            .environment
            .get(name)
            .is_none_or(|value| value.is_empty())
        {
            return Err(integrity_error(
                "trusted action execution metadata is incomplete",
            ));
        }
    }
    let Some(reference) = step.uses.as_deref() else {
        return Ok(());
    };
    if reference.starts_with("./") {
        return Ok(());
    }
    let mut required = vec![INTERNAL_ACTION_REPOSITORY_ENV, INTERNAL_ACTION_REVISION_ENV];
    if is_post {
        required.extend([
            INTERNAL_ACTION_POST_PATH_ENV,
            INTERNAL_ACTION_POST_OBJECT_ENV,
        ]);
    } else {
        required.extend([
            INTERNAL_ACTION_MAIN_PATH_ENV,
            INTERNAL_ACTION_MAIN_OBJECT_ENV,
        ]);
    }
    if required.iter().any(|name| {
        step.environment
            .get(*name)
            .is_none_or(|value| value.is_empty())
    }) {
        return Err(integrity_error(
            "trusted action integrity metadata is incomplete",
        ));
    }
    Ok(())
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

    struct TestDirectory(std::path::PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("terraphim-output-test-{}", Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct PinnedActionFixture {
        repository: std::path::PathBuf,
        revision: String,
        main_path: String,
        main_object: String,
        post_path: Option<String>,
        post_object: Option<String>,
    }

    fn pinned_action_fixture(
        root: &std::path::Path,
        name: &str,
        main_path: &str,
        post_path: Option<&str>,
    ) -> PinnedActionFixture {
        let repository = root.join(name);
        std::fs::create_dir_all(repository.join(main_path).parent().unwrap()).unwrap();
        std::fs::write(repository.join(main_path), "#!/bin/sh\nexit 0\n").unwrap();
        if let Some(post_path) = post_path {
            std::fs::create_dir_all(repository.join(post_path).parent().unwrap()).unwrap();
            std::fs::write(
                repository.join(post_path),
                "#!/bin/sh\n# post hook\nexit 0\n",
            )
            .unwrap();
        }
        let git = |arguments: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&repository)
                .args(arguments)
                .env("GIT_AUTHOR_NAME", "Integrity Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "Integrity Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {arguments:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "fixture",
        ]);
        let revision = git(&["rev-parse", "HEAD"]);
        let main_object = git(&["rev-parse", &format!("{revision}:{main_path}")]);
        let post_object = post_path.map(|path| git(&["rev-parse", &format!("{revision}:{path}")]));
        PinnedActionFixture {
            repository,
            revision,
            main_path: main_path.to_string(),
            main_object,
            post_path: post_path.map(str::to_string),
            post_object,
        }
    }

    fn pinned_action_environment(
        fixture: &PinnedActionFixture,
    ) -> std::collections::HashMap<String, String> {
        let mut environment = HashMap::from([
            (
                INTERNAL_ACTION_REPOSITORY_ENV.to_string(),
                fixture.repository.display().to_string(),
            ),
            (
                INTERNAL_ACTION_REVISION_ENV.to_string(),
                fixture.revision.clone(),
            ),
            (
                INTERNAL_ACTION_MAIN_PATH_ENV.to_string(),
                fixture.main_path.clone(),
            ),
            (
                INTERNAL_ACTION_MAIN_OBJECT_ENV.to_string(),
                fixture.main_object.clone(),
            ),
        ]);
        if let (Some(path), Some(object)) = (&fixture.post_path, &fixture.post_object) {
            environment.insert(INTERNAL_ACTION_POST_PATH_ENV.to_string(), path.clone());
            environment.insert(INTERNAL_ACTION_POST_OBJECT_ENV.to_string(), object.clone());
        }
        environment
    }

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
                    policy_command: Some("cargo build".to_string()),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: false,
                    timeout_seconds: 300,
                    environment: Default::default(),
                    source_index: 0,
                    uses: None,
                    inputs: Default::default(),
                    condition: None,
                    job_condition: None,
                    shell: None,
                    action_runtime: None,
                    post_command: None,
                    id: None,
                },
                WorkflowStep {
                    name: "Test".to_string(),
                    command: "cargo test".to_string(),
                    policy_command: Some("cargo test".to_string()),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: false,
                    timeout_seconds: 300,
                    environment: Default::default(),
                    source_index: 0,
                    uses: None,
                    inputs: Default::default(),
                    condition: None,
                    job_condition: None,
                    shell: None,
                    action_runtime: None,
                    post_command: None,
                    id: None,
                },
            ],
            cleanup_commands: vec!["echo cleanup".to_string()],
            cache_paths: vec![],
            total_source_steps: 2,
            prepared: false,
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
                    policy_command: Some("cargo build".to_string()),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: true,
                    timeout_seconds: 300,
                    environment: Default::default(),
                    source_index: 0,
                    uses: None,
                    inputs: Default::default(),
                    condition: None,
                    job_condition: None,
                    shell: None,
                    action_runtime: None,
                    post_command: None,
                    id: None,
                },
                WorkflowStep {
                    name: "Test".to_string(),
                    command: "cargo test".to_string(),
                    policy_command: Some("cargo test".to_string()),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: true, // Continue even if this fails
                    timeout_seconds: 300,
                    environment: Default::default(),
                    source_index: 0,
                    uses: None,
                    inputs: Default::default(),
                    condition: None,
                    job_condition: None,
                    shell: None,
                    action_runtime: None,
                    post_command: None,
                    id: None,
                },
                WorkflowStep {
                    name: "Deploy".to_string(),
                    command: "deploy.sh".to_string(),
                    policy_command: Some("deploy.sh".to_string()),
                    working_dir: "/workspace".to_string(),
                    continue_on_error: false,
                    timeout_seconds: 300,
                    environment: Default::default(),
                    source_index: 0,
                    uses: None,
                    inputs: Default::default(),
                    condition: None,
                    job_condition: None,
                    shell: None,
                    action_runtime: None,
                    post_command: None,
                    id: None,
                },
            ],
            cleanup_commands: vec![],
            cache_paths: vec![],
            total_source_steps: 0,
            prepared: false,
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
                policy_command: Some("cargo build".to_string()),
                working_dir: "/workspace".to_string(),
                continue_on_error: false,
                timeout_seconds: 300,
                environment: Default::default(),
                source_index: 0,
                uses: None,
                inputs: Default::default(),
                condition: None,
                job_condition: None,
                shell: None,
                action_runtime: None,
                post_command: None,
                id: None,
            }],
            cleanup_commands: vec![],
            cache_paths: vec![],
            total_source_steps: 0,
            prepared: false,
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

    #[test]
    fn github_output_parses_realistic_labeler_multiline_commands() {
        let contents = include_str!("../../tests/fixtures/actions-labeler-github-output.txt");
        let outputs = parse_file_command_key_values(contents, "GITHUB_OUTPUT").unwrap();

        assert_eq!(outputs["new-labels"], r#"["area: ci","rust"]"#);
        assert_eq!(
            outputs["all-labels"],
            r#"["area: ci","rust","status: review"]"#
        );
    }

    #[test]
    fn github_output_multiline_preserves_value_bytes() {
        let outputs = parse_file_command_key_values(
            "report<<BOUNDARY\nfirst line\n\nthird=line\nBOUNDARY\n",
            "GITHUB_OUTPUT",
        )
        .unwrap();

        assert_eq!(outputs["report"], "first line\n\nthird=line");

        let outputs = parse_file_command_key_values(
            "report<<BOUNDARY\r\nfirst line\r\n\r\nthird=line\r\nBOUNDARY\r\n",
            "GITHUB_OUTPUT",
        )
        .unwrap();
        assert_eq!(outputs["report"], "first line\r\n\r\nthird=line");
    }

    #[test]
    fn github_output_rejects_duplicate_names_across_command_forms() {
        for contents in [
            "result=first\nresult=second\n",
            "result=first\nresult<<END\nsecond\nEND\n",
            "result<<END\nfirst\nEND\nresult=second\n",
        ] {
            let error = parse_file_command_key_values(contents, "GITHUB_OUTPUT").unwrap_err();
            assert!(error.to_string().contains("duplicate GITHUB_OUTPUT name"));
        }
    }

    #[test]
    fn github_output_rejects_malformed_and_unterminated_multiline_commands() {
        for (contents, expected) in [
            (
                "bad name<<END\nvalue\nEND\n",
                "malformed GITHUB_OUTPUT line 1",
            ),
            ("result<<\nvalue\n", "malformed GITHUB_OUTPUT line 1"),
            (
                "result<<END\nprivate-value-must-not-appear\n",
                "unterminated GITHUB_OUTPUT command at line 1",
            ),
            (
                "result<<END\ninvalid\0value\nEND\n",
                "malformed GITHUB_OUTPUT line 1",
            ),
        ] {
            let error = parse_file_command_key_values(contents, "GITHUB_OUTPUT").unwrap_err();
            let diagnostic = error.to_string();
            assert!(diagnostic.contains(expected), "{diagnostic}");
            assert!(!diagnostic.contains("private-value-must-not-appear"));
        }
    }

    #[tokio::test]
    async fn github_output_is_captured_and_substituted_without_logging_the_value() {
        let temporary = TestDirectory::new();
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let executor = WorkflowExecutor::with_executor(
            Arc::new(
                HostCommandExecutor::new(temporary.path())
                    .with_tool_cache_dir(temporary.path().join("tool-cache"))
                    .unwrap(),
            ),
            session_manager,
            WorkflowExecutorConfig {
                snapshot_on_success: false,
                auto_rollback: false,
                ..Default::default()
            },
        );
        let workflow = crate::workflow::parser::parse_single_workflow_yaml(
            r#"jobs:
  guard:
    steps:
      - id: pin
        name: publish output
        env:
          PRIVATE_VALUE: private-output-value
        run: printf 'guard-dir=%s\n' "$PRIVATE_VALUE" >> "$GITHUB_OUTPUT"
      - name: consume
        env:
          GUARD_DIR: ${{ steps.pin.outputs.guard-dir }}
        run: test -n "$GUARD_DIR"
"#,
        )
        .unwrap();
        let result = executor
            .execute_workflow(&workflow, &WorkflowContext::new(create_test_event()))
            .await
            .unwrap();

        assert!(result.success, "{}: {:?}", result.summary, result.steps);
        assert_eq!(result.steps.len(), 2);
        assert!(result.steps.iter().all(|step| {
            !step.stdout.contains("private-output-value")
                && !step.stderr.contains("private-output-value")
        }));
    }

    #[tokio::test]
    async fn malformed_github_output_fails_closed_without_echoing_its_contents() {
        let temporary = TestDirectory::new();
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let executor = WorkflowExecutor::with_executor(
            Arc::new(HostCommandExecutor::new(temporary.path())),
            session_manager,
            WorkflowExecutorConfig {
                snapshot_on_success: false,
                auto_rollback: false,
                ..Default::default()
            },
        );
        let workflow = crate::workflow::parser::parse_single_workflow_yaml(
            "jobs:\n  j:\n    steps:\n      - id: bad\n        name: malformed output\n        env:\n          PRIVATE_VALUE: malformed-private-value\n        run: printf '%s\\n' \"$PRIVATE_VALUE\" >> \"$GITHUB_OUTPUT\"\n",
        )
        .unwrap();
        let result = executor
            .execute_workflow(&workflow, &WorkflowContext::new(create_test_event()))
            .await
            .unwrap();
        assert!(!result.success);
        let diagnostic = format!("{} {}", result.summary, result.steps[0].stderr);
        assert!(diagnostic.contains("malformed GITHUB_OUTPUT"));
        assert!(!diagnostic.contains("malformed-private-value"));
    }

    #[tokio::test]
    async fn github_env_cannot_supply_internal_action_metadata() {
        let temporary = TestDirectory::new();
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let executor = WorkflowExecutor::with_executor(
            Arc::new(HostCommandExecutor::new(temporary.path())),
            session_manager,
            WorkflowExecutorConfig {
                snapshot_on_success: false,
                auto_rollback: false,
                ..Default::default()
            },
        );
        let workflow = crate::workflow::parser::parse_single_workflow_yaml(
            "jobs:\n  j:\n    steps:\n      - name: forge metadata\n        env:\n          PRIVATE_VALUE: private-internal-value\n        run: printf 'TERRAPHIM_INTERNAL_ACTION_REVISION=%s\\n' \"$PRIVATE_VALUE\" >> \"$GITHUB_ENV\"\n",
        )
        .unwrap();
        let result = executor
            .execute_workflow(&workflow, &WorkflowContext::new(create_test_event()))
            .await
            .unwrap();

        assert!(!result.success);
        let diagnostic = format!("{} {}", result.summary, result.steps[0].stderr);
        assert!(diagnostic.contains("invalid or reserved"));
        assert!(!diagnostic.contains("private-internal-value"));
    }

    #[tokio::test]
    async fn oversized_github_output_fails_closed() {
        let temporary = TestDirectory::new();
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let executor = WorkflowExecutor::with_executor(
            Arc::new(HostCommandExecutor::new(temporary.path())),
            session_manager,
            WorkflowExecutorConfig {
                snapshot_on_success: false,
                auto_rollback: false,
                ..Default::default()
            },
        );
        let workflow = crate::workflow::parser::parse_single_workflow_yaml(
            "jobs:\n  j:\n    steps:\n      - id: huge\n        name: oversized output\n        run: head -c 1048577 /dev/zero >> \"$GITHUB_OUTPUT\"\n",
        )
        .unwrap();
        let result = executor
            .execute_workflow(&workflow, &WorkflowContext::new(create_test_event()))
            .await
            .unwrap();
        assert!(!result.success);
        let diagnostic = format!("{} {}", result.summary, result.steps[0].stderr);
        assert!(diagnostic.contains("GITHUB_OUTPUT exceeds"));
    }

    #[tokio::test]
    async fn file_commands_and_runner_directories_persist_securely_per_job() {
        let temporary = TestDirectory::new();
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let executor = WorkflowExecutor::with_executor(
            Arc::new(
                HostCommandExecutor::new(temporary.path())
                    .with_tool_cache_dir(temporary.path().join("tool-cache"))
                    .unwrap()
                    .with_environment([(
                        "GITHUB_API_URL".to_string(),
                        "https://gitea.invalid/api/v1".to_string(),
                    )])
                    .with_event_payload(&serde_json::json!({"pull_request": {"number": 230}}))
                    .unwrap(),
            ),
            session_manager,
            WorkflowExecutorConfig {
                snapshot_on_success: false,
                auto_rollback: false,
                ..Default::default()
            },
        );
        let mut workflow = crate::workflow::parser::parse_single_workflow_yaml(
            r#"jobs:
  j:
    steps:
      - run: |
          test -n "$RUNNER_TEMP"
          test -n "$RUNNER_TOOL_CACHE"
          test -d "$RUNNER_TOOL_CACHE"
          test "$GITHUB_WORKSPACE" = "$PWD"
          test "$GITHUB_API_URL" = "https://gitea.invalid/api/v1"
          grep -q '"number":230' "$GITHUB_EVENT_PATH"
          printf 'PERSISTED=from-env\n' >> "$GITHUB_ENV"
          mkdir -p "$RUNNER_TEMP/bin"
          printf '#!/bin/sh\necho path-ok\n' > "$RUNNER_TEMP/bin/file-command-tool"
          chmod +x "$RUNNER_TEMP/bin/file-command-tool"
          printf '%s\n' "$RUNNER_TEMP/bin" >> "$GITHUB_PATH"
          printf 'cache=ready\n' >> "$GITHUB_STATE"
      - run: test "$PERSISTED" = from-env && test "$(file-command-tool)" = path-ok
"#,
        )
        .unwrap();
        workflow.steps[0].post_command = Some("test \"$STATE_cache\" = ready".to_string());
        let result = executor
            .execute_workflow(&workflow, &WorkflowContext::new(create_test_event()))
            .await
            .unwrap();
        assert!(result.success, "{}", result.summary);
    }

    #[test]
    fn runner_tool_cache_survives_job_cleanup_for_preseeded_reuse() {
        let temporary = TestDirectory::new();
        let configured = temporary.path().join("persistent-tool-cache");
        let executor = HostCommandExecutor::new(temporary.path())
            .with_tool_cache_dir(&configured)
            .unwrap();
        let tool_cache = std::path::PathBuf::from(&executor.environment["RUNNER_TOOL_CACHE"]);
        assert!(tool_cache.is_absolute());
        std::fs::write(tool_cache.join("preseeded-node24"), "ready").unwrap();
        drop(executor);
        assert!(tool_cache.is_dir(), "tool cache was deleted with the job");
        assert_eq!(
            std::fs::read_to_string(tool_cache.join("preseeded-node24")).unwrap(),
            "ready"
        );
    }

    #[test]
    fn runner_tool_cache_rejects_relative_file_and_symlink_paths() {
        assert!(prepare_runner_tool_cache(std::path::Path::new("relative-cache")).is_err());
        let temporary = TestDirectory::new();
        let file = temporary.path().join("cache-file");
        std::fs::write(&file, "not a directory").unwrap();
        assert!(prepare_runner_tool_cache(&file).is_err());
        #[cfg(unix)]
        {
            let target = temporary.path().join("target");
            std::fs::create_dir(&target).unwrap();
            let link = temporary.path().join("cache-link");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(prepare_runner_tool_cache(&link).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn runner_tool_cache_enforces_mode_0700() {
        use std::os::unix::fs::PermissionsExt;
        let temporary = TestDirectory::new();
        let cache = temporary.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o755)).unwrap();
        let canonical = prepare_runner_tool_cache(&cache).unwrap();
        assert_eq!(
            std::fs::metadata(canonical).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[tokio::test]
    async fn runner_github_context_cannot_be_overridden_by_step_environment() {
        let temporary = TestDirectory::new();
        let tool_cache = temporary.path().join("tool-cache");
        let executor = HostCommandExecutor::new(temporary.path())
            .with_tool_cache_dir(&tool_cache)
            .unwrap()
            .with_environment([
                (
                    "GITHUB_API_URL".to_string(),
                    "https://gitea.invalid/api/v1".to_string(),
                ),
                (
                    "GITHUB_REPOSITORY".to_string(),
                    "terraphim/gitea".to_string(),
                ),
            ])
            .with_event_payload(&serde_json::json!({"pull_request": {"number": 230}}))
            .unwrap();
        let session = Session {
            id: crate::models::SessionId::new(),
            vm_id: "host".to_string(),
            vm_type: "host".to_string(),
            started_at: Utc::now(),
            state: SessionState::Active,
            snapshots: Vec::new(),
            last_activity: Utc::now(),
        };
        let result = executor
            .execute_with_environment(
                &session,
                &format!(
                    "test \"$GITHUB_API_URL\" = https://gitea.invalid/api/v1 && test \"$GITHUB_REPOSITORY\" = terraphim/gitea && test \"$RUNNER_TOOL_CACHE\" = {} && grep -q '\"number\":230' \"$GITHUB_EVENT_PATH\"",
                    tool_cache.display()
                ),
                Duration::from_secs(10),
                "/workspace",
                &HashMap::from([
                    (
                        "GITHUB_API_URL".to_string(),
                        "https://attacker.invalid/api".to_string(),
                    ),
                    (
                        "GITHUB_REPOSITORY".to_string(),
                        "attacker/repository".to_string(),
                    ),
                    (
                        "GITHUB_EVENT_PATH".to_string(),
                        "/etc/passwd".to_string(),
                    ),
                    (
                        "RUNNER_TOOL_CACHE".to_string(),
                        "/tmp/attacker-cache".to_string(),
                    ),
                ]),
            )
            .await
            .unwrap();
        assert!(result.success(), "{}", result.stderr);
    }

    #[tokio::test]
    async fn javascript_action_rejects_declared_node_options() {
        let temporary = TestDirectory::new();
        let script = temporary.path().join("action.sh");
        std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        let executor = WorkflowExecutor::with_executor(
            Arc::new(
                HostCommandExecutor::new(temporary.path())
                    .with_tool_cache_dir(temporary.path().join("tool-cache"))
                    .unwrap(),
            ),
            Arc::new(SessionManager::new(SessionManagerConfig::default())),
            WorkflowExecutorConfig {
                snapshot_on_success: false,
                auto_rollback: false,
                ..Default::default()
            },
        );
        let mut workflow = crate::workflow::parser::parse_single_workflow_yaml(
            "jobs:\n  j:\n    steps:\n      - run: action-placeholder\n",
        )
        .unwrap();
        workflow.steps[0].environment.insert(
            INTERNAL_ACTION_PROGRAM_ENV.to_string(),
            "/bin/sh".to_string(),
        );
        workflow.steps[0].environment.insert(
            INTERNAL_ACTION_MAIN_ENTRYPOINT_ENV.to_string(),
            script.display().to_string(),
        );
        workflow.steps[0].environment.insert(
            "NODE_OPTIONS".to_string(),
            "--require=/tmp/injected.js".to_string(),
        );
        workflow.steps[0].action_runtime = Some(crate::workflow::parser::ActionRuntime::JavaScript);
        let result = executor
            .execute_workflow(&workflow, &WorkflowContext::new(create_test_event()))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(
            result.summary.contains("NODE_OPTIONS"),
            "{}",
            result.summary
        );
    }

    #[tokio::test]
    async fn setup_node_post_hook_succeeds_with_caching_explicitly_disabled() {
        let temporary = TestDirectory::new();
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let executor = WorkflowExecutor::with_executor(
            Arc::new(
                HostCommandExecutor::new(temporary.path())
                    .with_tool_cache_dir(temporary.path().join("tool-cache"))
                    .unwrap(),
            ),
            session_manager,
            WorkflowExecutorConfig {
                snapshot_on_success: false,
                auto_rollback: false,
                ..Default::default()
            },
        );
        let mut workflow = crate::workflow::parser::parse_single_workflow_yaml(
            "jobs:\n  j:\n    steps:\n      - run: action-placeholder\n",
        )
        .unwrap();
        let node = std::process::Command::new("sh")
            .args(["-c", "command -v node"])
            .output()
            .unwrap();
        assert!(node.status.success());
        let node = String::from_utf8(node.stdout).unwrap().trim().to_string();
        let script = temporary.path().join("cache-disabled.js");
        std::fs::write(
            &script,
            "if (process.env['INPUT_PACKAGE-MANAGER-CACHE'] !== 'false' || !process.env.RUNNER_TOOL_CACHE) process.exit(9);\n",
        )
        .unwrap();
        workflow.steps[0].environment.insert(
            "INPUT_PACKAGE-MANAGER-CACHE".to_string(),
            "false".to_string(),
        );
        workflow.steps[0]
            .environment
            .insert(INTERNAL_ACTION_PROGRAM_ENV.to_string(), node);
        workflow.steps[0].environment.insert(
            INTERNAL_ACTION_MAIN_ENTRYPOINT_ENV.to_string(),
            script.display().to_string(),
        );
        workflow.steps[0].environment.insert(
            INTERNAL_ACTION_POST_ENTRYPOINT_ENV.to_string(),
            script.display().to_string(),
        );
        workflow.steps[0].action_runtime = Some(crate::workflow::parser::ActionRuntime::JavaScript);
        workflow.steps[0].post_command = Some("action-post-placeholder".to_string());
        let result = executor
            .execute_workflow(&workflow, &WorkflowContext::new(create_test_event()))
            .await
            .unwrap();
        assert!(result.success, "{}: {:?}", result.summary, result.steps);
    }

    #[tokio::test]
    async fn runner_git_auth_cannot_be_overridden_by_step_environment() {
        let temporary = TestDirectory::new();
        let executor = HostCommandExecutor::new(temporary.path()).with_environment([
            ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
            (
                "GIT_CONFIG_KEY_0".to_string(),
                "http.https://gitea.invalid/owner/repo.git.extraHeader".to_string(),
            ),
            (
                "GIT_CONFIG_VALUE_0".to_string(),
                "Authorization: Basic redacted-fixture".to_string(),
            ),
        ]);
        let session = Session {
            id: crate::models::SessionId::new(),
            vm_id: "host".to_string(),
            vm_type: "host".to_string(),
            started_at: Utc::now(),
            state: SessionState::Active,
            snapshots: Vec::new(),
            last_activity: Utc::now(),
        };
        let result = executor
            .execute_with_environment(
                &session,
                "test \"$GIT_CONFIG_COUNT\" = 1 && test \"$GIT_CONFIG_KEY_0\" = http.https://gitea.invalid/owner/repo.git.extraHeader",
                Duration::from_secs(10),
                "/workspace",
                &HashMap::from([
                    ("GIT_CONFIG_COUNT".to_string(), "0".to_string()),
                    ("GIT_CONFIG_KEY_0".to_string(), "http.extraHeader".to_string()),
                ]),
            )
            .await
            .unwrap();
        assert!(result.success());
    }

    #[tokio::test]
    async fn action_integrity_rejects_modified_pinned_entrypoint_before_execution() {
        let temporary = TestDirectory::new();
        let repository = temporary.path().join("action");
        std::fs::create_dir(&repository).unwrap();
        let run_git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&repository)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Integrity Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "Integrity Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        run_git(&["init", "-q"]);
        std::fs::write(repository.join("index.js"), "exit 0\n").unwrap();
        std::fs::write(repository.join("post.js"), "exit 0\n").unwrap();
        run_git(&["add", "index.js", "post.js"]);
        run_git(&[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "fixture",
        ]);
        let revision = run_git(&["rev-parse", "HEAD"]);
        let object = run_git(&["rev-parse", &format!("{revision}:index.js")]);
        let post_object = run_git(&["rev-parse", &format!("{revision}:post.js")]);
        std::fs::write(repository.join("index.js"), "exit 7\n").unwrap();

        let executor = HostCommandExecutor::new(temporary.path());
        let session = Session {
            id: crate::models::SessionId::new(),
            vm_id: "host".to_string(),
            vm_type: "host".to_string(),
            started_at: Utc::now(),
            state: SessionState::Active,
            snapshots: Vec::new(),
            last_activity: Utc::now(),
        };
        let environment = HashMap::from([
            (
                INTERNAL_ACTION_REPOSITORY_ENV.to_string(),
                repository.display().to_string(),
            ),
            (INTERNAL_ACTION_REVISION_ENV.to_string(), revision),
            (
                INTERNAL_ACTION_MAIN_PATH_ENV.to_string(),
                "index.js".to_string(),
            ),
            (INTERNAL_ACTION_MAIN_OBJECT_ENV.to_string(), object.clone()),
        ]);
        let error = executor
            .execute_with_environment(
                &session,
                "sh index.js",
                Duration::from_secs(10),
                "/workspace",
                &environment,
            )
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("main action worktree hash differs from pinned object")
        );

        run_git(&["checkout", "--", "index.js"]);
        std::fs::write(repository.join("post.js"), "exit 9\n").unwrap();
        let post_environment = HashMap::from([
            (
                INTERNAL_ACTION_REPOSITORY_ENV.to_string(),
                repository.display().to_string(),
            ),
            (
                INTERNAL_ACTION_REVISION_ENV.to_string(),
                run_git(&["rev-parse", "HEAD"]),
            ),
            (
                INTERNAL_ACTION_MAIN_PATH_ENV.to_string(),
                "index.js".to_string(),
            ),
            (INTERNAL_ACTION_MAIN_OBJECT_ENV.to_string(), object),
            (
                INTERNAL_ACTION_POST_PATH_ENV.to_string(),
                "post.js".to_string(),
            ),
            (INTERNAL_ACTION_POST_OBJECT_ENV.to_string(), post_object),
            (INTERNAL_POST_ENV.to_string(), "1".to_string()),
        ]);
        let error = executor
            .execute_with_environment(
                &session,
                "sh post.js",
                Duration::from_secs(10),
                "/workspace",
                &post_environment,
            )
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("post action worktree hash differs from pinned object")
        );
    }

    #[tokio::test]
    async fn action_integrity_hashes_raw_worktree_bytes_without_clean_filters() {
        let temporary = TestDirectory::new();
        let repository = temporary.path().join("filtered-action");
        let entrypoint = "dist/setup/index.js";
        std::fs::create_dir_all(repository.join("dist/setup")).unwrap();
        let run_git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&repository)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Integrity Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "Integrity Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };

        run_git(&["init", "-q"]);
        let raw_entrypoint = b"const integrity_marker = 'pinned';\n";
        std::fs::write(repository.join(entrypoint), raw_entrypoint).unwrap();
        run_git(&["add", entrypoint]);
        run_git(&[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "entrypoint before attributes",
        ]);

        run_git(&[
            "config",
            "filter.integrity-test.clean",
            "sed s/pinned/filtered/g",
        ]);
        std::fs::write(
            repository.join(".gitattributes"),
            format!("{entrypoint} filter=integrity-test\n"),
        )
        .unwrap();
        run_git(&["add", ".gitattributes"]);
        run_git(&[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "enable clean filter",
        ]);

        let revision = run_git(&["rev-parse", "HEAD"]);
        let object = run_git(&["rev-parse", &format!("{revision}:{entrypoint}")]);
        let absolute_entrypoint = repository.join(entrypoint);
        let filtered_hash = run_git(&[
            "hash-object",
            absolute_entrypoint.to_string_lossy().as_ref(),
        ]);
        let raw_hash = run_git(&[
            "hash-object",
            "--no-filters",
            absolute_entrypoint.to_string_lossy().as_ref(),
        ]);
        let pinned_bytes = std::process::Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["cat-file", "blob", &object])
            .output()
            .unwrap();

        assert_ne!(filtered_hash, object, "fixture must exercise clean filters");
        assert_eq!(raw_hash, object, "raw worktree object must remain pinned");
        assert!(pinned_bytes.status.success());
        assert_eq!(pinned_bytes.stdout, raw_entrypoint);
        assert_eq!(std::fs::read(&absolute_entrypoint).unwrap(), raw_entrypoint);

        let fixture = PinnedActionFixture {
            repository,
            revision,
            main_path: entrypoint.to_string(),
            main_object: object,
            post_path: None,
            post_object: None,
        };
        let mut environment = pinned_action_environment(&fixture);
        verify_action_integrity(&mut environment, false)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn workflow_environment_cannot_supply_remote_action_integrity_metadata() {
        let temporary = TestDirectory::new();
        let fixture =
            pinned_action_fixture(temporary.path(), "overlay-action", "dist/index.js", None);
        let mut workflow = crate::workflow::parser::parse_single_workflow_yaml(
            "jobs:\n  j:\n    steps:\n      - uses: owner/action@0123456789012345678901234567890123456789\n",
        )
        .unwrap();
        workflow.environment = pinned_action_environment(&fixture);
        let step = &mut workflow.steps[0];
        step.action_runtime = Some(crate::workflow::parser::ActionRuntime::JavaScript);
        step.command = "action-placeholder".to_string();
        step.environment.insert(
            INTERNAL_ACTION_PROGRAM_ENV.to_string(),
            "/bin/sh".to_string(),
        );
        step.environment.insert(
            INTERNAL_ACTION_MAIN_ENTRYPOINT_ENV.to_string(),
            fixture
                .repository
                .join(&fixture.main_path)
                .display()
                .to_string(),
        );

        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let executor = WorkflowExecutor::with_executor(
            Arc::new(HostCommandExecutor::new(temporary.path())),
            session_manager,
            WorkflowExecutorConfig {
                snapshot_on_success: false,
                auto_rollback: false,
                ..Default::default()
            },
        );
        let result = executor
            .execute_workflow(&workflow, &WorkflowContext::new(create_test_event()))
            .await
            .unwrap();

        assert!(
            !result.success,
            "workflow-level metadata must not authorize a step"
        );
        assert!(
            result.steps[0]
                .stderr
                .contains("trusted action integrity metadata is incomplete")
        );
    }

    #[tokio::test]
    async fn multiple_pinned_actions_keep_main_and_post_integrity_isolated() {
        let temporary = TestDirectory::new();
        let labeler =
            pinned_action_fixture(temporary.path(), "labeler-action", "dist/index.js", None);
        let setup_node = pinned_action_fixture(
            temporary.path(),
            "setup-node-action",
            "dist/setup/index.js",
            Some("dist/cache-save/index.js"),
        );

        let mut labeler_environment = pinned_action_environment(&labeler);
        verify_action_integrity(&mut labeler_environment, false)
            .await
            .unwrap();
        let mut setup_main_environment = pinned_action_environment(&setup_node);
        verify_action_integrity(&mut setup_main_environment, false)
            .await
            .unwrap();
        let mut setup_post_environment = pinned_action_environment(&setup_node);
        verify_action_integrity(&mut setup_post_environment, true)
            .await
            .unwrap();

        let mut collided = pinned_action_environment(&setup_node);
        collided.insert(
            INTERNAL_ACTION_MAIN_OBJECT_ENV.to_string(),
            setup_node.post_object.clone().unwrap(),
        );
        let error = verify_action_integrity(&mut collided, false)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("main action object metadata differs from pinned revision")
        );
    }

    #[tokio::test]
    async fn default_shell_uses_errexit() {
        let temporary = TestDirectory::new();
        let session_manager = Arc::new(SessionManager::new(SessionManagerConfig::default()));
        let executor = WorkflowExecutor::with_executor(
            Arc::new(HostCommandExecutor::new(temporary.path())),
            session_manager,
            WorkflowExecutorConfig {
                snapshot_on_success: false,
                auto_rollback: false,
                ..Default::default()
            },
        );
        let workflow = crate::workflow::parser::parse_single_workflow_yaml(
            "jobs:\n  j:\n    steps:\n      - run: |\n          false\n          true\n",
        )
        .unwrap();
        let result = executor
            .execute_workflow(&workflow, &WorkflowContext::new(create_test_event()))
            .await
            .unwrap();
        assert!(
            !result.success,
            "a failed command must not become a false green"
        );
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

        // blank run (dropped) -> A (fails) -> B (never executed)
        let yaml = "jobs:\n  j:\n    steps:\n      - name: Blank\n        run: |\n      - name: A\n        run: echo A\n      - name: B\n        run: echo B\n";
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
