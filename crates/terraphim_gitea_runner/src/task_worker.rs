//! End-to-end task execution: compile -> policy -> host execution -> logs -> result.

use crate::actions::{
    ActionResolverConfig, has_trusted_setup_node, is_node_command, prepare_workflow_steps,
    resolve_workflow_actions,
};
use crate::checkout;
use crate::client::GiteaRunnerClient;
use crate::local_fc;
use crate::logs::LogStreamer;
use crate::policy::PolicyPlanner;
use crate::state::RunnerState;
use crate::status::{SingleStatusWriter, StatusState};
use crate::task_journal::TaskJournal;
use crate::types::{Task, TaskState, UpdateTaskRequest, result};
use crate::{Result, RunnerError, workflow_payload};
use base64::Engine;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use terraphim_github_runner::{
    FcctlWebProvider, HostCommandExecutor, HostVmProvider, SessionId, SessionManager,
    SessionManagerConfig, SessionStartSpec, UnitCgroup, VmCommandExecutor, WorkflowExecutor,
    WorkflowExecutorConfig,
};

/// Executes a single fetched task through the reused host stack under policy.
pub struct TaskWorker<C: GiteaRunnerClient, P: PolicyPlanner> {
    client: Arc<C>,
    planner: Arc<P>,
    /// Clone base URL (Gitea `instance_url`) used to fetch the target repo.
    instance_url: String,
    /// Checkout root: per-repo working trees live at `<root>/<owner>/<repo>`.
    /// Also the fallback working dir for tasks that carry no repository/sha.
    checkout_dir: PathBuf,
    /// Explicit trust and materialisation policy for `uses:` steps.
    action_resolver: ActionResolverConfig,
    /// Persistent runner-owned tool cache used by setup actions.
    tool_cache_dir: PathBuf,
    /// Optional legacy commit-status mirror (writer, context) for migration.
    legacy: Option<(Arc<SingleStatusWriter>, String)>,
    /// Dedicated API token for native commit-status posts (RUNNER_STATUS_TOKEN /
    /// GITEA_TOKEN). Per-job `github.token` often lacks statuses scope on private repos.
    status_fallback: Option<Arc<SingleStatusWriter>>,
    /// VM execution mode (Host = fail-open default, Firecracker = hermetic VMs).
    vm_mode: crate::config::VmMode,
    /// fcctl-web base URL when vm_mode is Firecracker.
    fcctl_url: String,
    /// VM type to allocate from fcctl-web (e.g. "rust-ci").
    fcctl_vm_type: String,
    /// `fcctl` settings when vm_mode is LocalFirecracker.
    local_fc: crate::config::LocalFcConfig,
    /// Frequency of nonterminal task updates while a claimed workflow runs.
    heartbeat_interval: Duration,
    /// Consecutive heartbeat failures tolerated before failing closed.
    heartbeat_failure_attempts: u32,
    /// Per-process bound for checkout Git operations.
    checkout_timeout: Duration,
    /// Per-request bound for best-effort commit-status publication.
    status_request_timeout: Duration,
    /// Armed cgroup cleanup: a timed-out step and the end of every task kill
    /// whatever the workflow left in the runner's cgroup (#3688).
    unit_cgroup: Option<Arc<UnitCgroup>>,
}

impl<C: GiteaRunnerClient + 'static, P: PolicyPlanner> TaskWorker<C, P> {
    /// Create a worker bound to a client, planner, clone base URL, and checkout
    /// root. `instance_url` is the Gitea base the target repository is fetched
    /// from before the build runs; `checkout_dir` is the root under which
    /// per-repo working trees are materialised (and the fallback working dir for
    /// tasks that carry no repository/sha).
    pub fn new(
        client: Arc<C>,
        planner: Arc<P>,
        instance_url: impl Into<String>,
        checkout_dir: impl Into<PathBuf>,
    ) -> Self {
        let checkout_dir = checkout_dir.into();
        Self {
            client,
            planner,
            instance_url: instance_url.into(),
            tool_cache_dir: checkout_dir.join(".terraphim-tool-cache"),
            checkout_dir,
            action_resolver: ActionResolverConfig::default(),
            legacy: None,
            status_fallback: None,
            vm_mode: crate::config::VmMode::Host,
            fcctl_url: "http://127.0.0.1:8080".to_string(),
            fcctl_vm_type: "rust-ci".to_string(),
            local_fc: crate::config::LocalFcConfig::default(),
            heartbeat_interval: crate::config::DEFAULT_HEARTBEAT_INTERVAL,
            heartbeat_failure_attempts: crate::config::DEFAULT_HEARTBEAT_FAILURE_ATTEMPTS,
            checkout_timeout: crate::config::DEFAULT_GIT_OPERATION_TIMEOUT,
            status_request_timeout: crate::config::DEFAULT_HTTP_REQUEST_TIMEOUT,
            unit_cgroup: None,
        }
    }

    /// Arm cgroup cleanup (see [`UnitCgroup::detect`], which refuses a cgroup
    /// shared with the parent process). Host mode only.
    pub fn with_unit_cgroup(mut self, unit_cgroup: Option<Arc<UnitCgroup>>) -> Self {
        self.unit_cgroup = unit_cgroup;
        self
    }

    /// Task end: nothing the workflow started may outlive it. A leftover keeps
    /// the runner's cgroup non-empty, which busy checks read as a running job.
    fn kill_task_leftovers(&self, task_id: i64) {
        let Some(unit_cgroup) = &self.unit_cgroup else {
            return;
        };
        match unit_cgroup.kill_all_but_self() {
            Ok(0) => {}
            Ok(killed) => log::warn!(
                "task {task_id}: killed {killed} process(es) the workflow left in {}",
                unit_cgroup.procs_path().display()
            ),
            Err(error) => log::error!("task {task_id}: cgroup cleanup failed: {error}"),
        }
    }

    /// Configure trusted action resolution. Remote actions remain disabled
    /// unless their exact pinned reference is listed here.
    pub fn with_action_resolver(mut self, action_resolver: ActionResolverConfig) -> Self {
        self.action_resolver = action_resolver;
        self
    }

    /// Configure the persistent runner-owned tool cache exported to workflows.
    pub fn with_tool_cache_dir(mut self, tool_cache_dir: impl Into<PathBuf>) -> Self {
        self.tool_cache_dir = tool_cache_dir.into();
        self
    }

    /// Override the claimed-task heartbeat interval.
    ///
    /// Production construction passes [`crate::config::RunnerConfig::heartbeat_interval`];
    /// tests use a short interval with deterministic workflow synchronization.
    pub fn with_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.heartbeat_interval = interval;
        self
    }

    /// Override the consecutive heartbeat failure budget.
    pub fn with_heartbeat_failure_attempts(mut self, attempts: u32) -> Self {
        assert!(attempts > 0, "heartbeat failure attempts must be non-zero");
        self.heartbeat_failure_attempts = attempts;
        self
    }

    /// Override the timeout applied to each checkout Git subprocess.
    pub fn with_checkout_timeout(mut self, timeout: Duration) -> Self {
        assert!(!timeout.is_zero(), "checkout timeout must be non-zero");
        self.checkout_timeout = timeout;
        self
    }

    /// Bound best-effort commit-status HTTP requests.
    pub fn with_status_request_timeout(mut self, timeout: Duration) -> Self {
        self.status_request_timeout = timeout;
        self
    }

    /// Attach a legacy commit-status mirror (e.g. `adf/build`) posted alongside
    /// the native protocol result during migration.
    pub fn with_legacy_mirror(mut self, writer: Arc<SingleStatusWriter>, context: String) -> Self {
        self.legacy = Some((writer, context));
        self
    }

    /// Attach a fallback writer for native commit-status posts when the per-job
    /// token is missing or returns HTTP 401.
    pub fn with_status_fallback(mut self, writer: Arc<SingleStatusWriter>) -> Self {
        self.status_fallback = Some(writer);
        self
    }

    /// Configure VM execution mode (Host = fail-open default, Firecracker = hermetic VMs).
    pub fn with_vm_config(
        mut self,
        vm_mode: crate::config::VmMode,
        fcctl_url: impl Into<String>,
        fcctl_vm_type: impl Into<String>,
    ) -> Self {
        self.vm_mode = vm_mode;
        self.fcctl_url = fcctl_url.into();
        self.fcctl_vm_type = fcctl_vm_type.into();
        self
    }

    /// Configure the `fcctl` invocation used by `VmMode::LocalFirecracker`.
    pub fn with_local_fc_config(mut self, cfg: crate::config::LocalFcConfig) -> Self {
        self.local_fc = cfg;
        self
    }

    /// Post branch-protection commit status using the per-job token (Refs #2464).
    ///
    /// Context format matches Gitea Actions: `{workflow} / {job} ({event})`.
    async fn post_native_commit_status(
        &self,
        task: &Task,
        workflow: &terraphim_github_runner::ParsedWorkflow,
        state: StatusState,
        desc: &str,
    ) {
        let (full, sha) = match (
            workflow_payload::repository(task),
            workflow_payload::head_sha(task),
        ) {
            (Ok(Some(full)), Ok(Some(sha))) => (full, sha),
            (Err(error), _) | (_, Err(error)) => {
                log::warn!("native commit status context is malformed: {error}");
                return;
            }
            _ => return,
        };
        let mut parts = full.splitn(2, '/');
        let (Some(owner), Some(repo)) = (parts.next(), parts.next()) else {
            return;
        };
        let context = match workflow_payload::commit_status_context(task, workflow) {
            Ok(context) => context,
            Err(error) => {
                log::warn!("native commit status identity is malformed: {error}");
                return;
            }
        };

        // Prefer the dedicated status token when configured: per-job github.token
        // can authenticate checkout but still return HTTP 401 on /statuses for private repos.
        if let Some(fallback) = &self.status_fallback {
            match fallback
                .post(owner, repo, &sha, state, &context, desc)
                .await
            {
                Ok(()) => return,
                Err(e) => log::warn!(
                    "native commit status post via runner status token failed for {owner}/{repo}@{sha}: {e}"
                ),
            }
        }

        let token = match workflow_payload::job_token(task) {
            Ok(token) => token,
            Err(error) => {
                log::warn!("native commit status token context is malformed: {error}");
                return;
            }
        };
        let Some(token) = token else {
            if self.status_fallback.is_none() {
                log::warn!(
                    "native commit status skipped: no per-job token on task {}",
                    task.id
                );
            }
            return;
        };
        let writer = SingleStatusWriter::new_with_timeout(
            &self.instance_url,
            token,
            self.status_request_timeout,
        );
        if let Err(e) = writer.post(owner, repo, &sha, state, &context, desc).await {
            log::warn!("native commit status post failed for {owner}/{repo}@{sha}: {e}");
        }
    }

    /// Post to the legacy mirror if configured and the task carries `owner/repo`+sha.
    async fn mirror(&self, task: &Task, state: StatusState, desc: &str) {
        let Some((writer, context)) = &self.legacy else {
            return;
        };
        let (full, sha) = match (
            workflow_payload::repository(task),
            workflow_payload::head_sha(task),
        ) {
            (Ok(Some(full)), Ok(Some(sha))) => (full, sha),
            (Err(error), _) | (_, Err(error)) => {
                log::warn!("legacy commit status context is malformed: {error}");
                return;
            }
            _ => return,
        };
        let mut parts = full.splitn(2, '/');
        if let (Some(owner), Some(repo)) = (parts.next(), parts.next())
            && let Err(e) = writer.post(owner, repo, &sha, state, context, desc).await
        {
            log::warn!("legacy status mirror failed: {e}");
        }
    }

    /// Resolve the working directory the build should run in.
    ///
    /// If the task carries `owner/repo` + sha, the target repo is checked out at
    /// that commit under `checkout_dir` and the resolved tree is returned.
    ///
    /// **Fail closed (Refs #3222).** A task that names a repository and sha but
    /// whose checkout fails returns an error rather than the bare `checkout_dir`.
    /// The previous fallback let a build run — and report SUCCESS — against a
    /// working tree that was not the commit under test, which is the worst
    /// possible outcome for a merge gate. Tasks with an absent checkout
    /// coordinate (existing proof/one-step tasks, which have nothing to fetch)
    /// run only in the dedicated `checkout_dir`, never the daemon CWD.
    async fn resolve_work_dir(&self, _state: &RunnerState, task: &Task) -> Result<PathBuf> {
        let repository = workflow_payload::repository(task)
            .map_err(|error| RunnerError::Checkout(error.to_string()))?;
        let sha = workflow_payload::head_sha(task)
            .map_err(|error| RunnerError::Checkout(error.to_string()))?;
        let (full, sha) = match (repository, sha) {
            (Some(full), Some(sha)) => (full, sha),
            (repository, sha) => {
                // Keys only -- the context Struct carries a token, so never log values.
                let keys: Vec<&str> = task
                    .context
                    .as_object()
                    .map(|o| o.keys().map(String::as_str).collect())
                    .unwrap_or_default();
                log::info!(
                    "task {} has no complete repository/sha checkout coordinate; running in dedicated checkout_dir without checkout (repository={}, sha={}, context keys: {:?})",
                    task.id,
                    repository.is_some(),
                    sha.is_some(),
                    keys
                );
                return Ok(self.checkout_dir.clone());
            }
        };

        let mut parts = full.splitn(2, '/');
        let (Some(owner), Some(repo)) = (parts.next(), parts.next()) else {
            // The task *claims* a repository but the value is unusable. Running
            // anyway would evaluate the wrong tree, so fail closed.
            return Err(RunnerError::Checkout(format!(
                "task {} repository `{full}` is not `owner/repo`",
                task.id
            )));
        };

        // Authenticate only with the per-job repository token Gitea puts in
        // the task. The runner registration token is never exposed to Git.
        let job_token = workflow_payload::job_token(task)?.ok_or_else(|| {
            RunnerError::Checkout(
                "runner-owned checkout requires the per-job repository token".to_string(),
            )
        })?;
        match checkout::ensure_checkout(
            &self.instance_url,
            owner,
            repo,
            &sha,
            Some(job_token.as_str()),
            &self.checkout_dir,
            self.checkout_timeout,
        )
        .await
        {
            Ok(dir) => {
                log::info!("checked out {owner}/{repo}@{sha} into {}", dir.display());
                Ok(dir)
            }
            Err(e) => Err(RunnerError::Checkout(format!("{owner}/{repo}@{sha}: {e}"))),
        }
    }

    /// Directory under which per-task journals are kept.
    ///
    /// One runner, one journal root: a second process cannot legally use the
    /// same root because journals are append-only and a racing restart would
    /// truncate committed history. The directory lives under `checkout_dir`
    /// for the same reason -- it is per-runner, already private, and survives
    /// across runs.
    fn journal_root(&self) -> std::path::PathBuf {
        self.checkout_dir.join(".terraphim-journal")
    }

    /// Run `task` to completion; returns whether it succeeded.
    ///
    /// # Terminal-lifecycle ownership (Refs #3222)
    ///
    /// `FetchTask` has already *claimed* the task by the time this is called, so
    /// returning an error without reporting one leaves the Gitea job pending
    /// until the server-side zombie timeout — the 12m52s stall observed in run
    /// 23137. This method is therefore the sole finalizer for the task: whatever
    /// stage fails (payload compile, policy, checkout, session creation,
    /// execution, log or status delivery), a terminal `UpdateTask` is attempted
    /// exactly once with bounded retries before the original error is returned.
    /// The poller logs the result and continues; it must not terminalize again.
    pub async fn run(&self, state: &RunnerState, task: Task) -> Result<bool> {
        let mut terminalized = false;
        // Owned here so a repair path can append to the *same* log stream: a
        // fresh streamer would restart at row index 0 and overwrite rows the
        // server already acked. The redactor runs every line at `add_line` time
        // so secret material never reaches the wire (Refs #101); the journal
        // makes the same guarantee across a process restart.
        let mut logs = LogStreamer::new(task.id).with_redactor({
            let state = state.clone();
            let task = task.clone();
            move |line: &str| redact(line, &state, &task)
        });
        if let Ok(journal) = TaskJournal::open(
            &self.journal_root(),
            task.id,
            crate::task_journal::JournalMeta {
                runner_uuid: state.uuid.clone(),
                repository: workflow_payload::repository(&task).ok().flatten(),
                sha: workflow_payload::head_sha(&task).ok().flatten(),
                ..Default::default()
            },
        ) {
            logs = logs.with_journal(journal);
        } else {
            // Losing the journal does not lose the running stream -- rows still
            // buffer and ack in memory -- but it drops restart durability, which
            // is exactly what #101 adds. Surface it loudly rather than letting a
            // full or unwritable journal root degrade silently.
            log::error!(
                "task {}: could not open log journal at {}; restart durability is \
                 disabled for this task (delivery continues from the in-memory buffer)",
                task.id,
                self.journal_root().display()
            );
        }
        let outcome = self
            .run_claimed(state, &task, &mut logs, &mut terminalized)
            .await;
        self.kill_task_leftovers(task.id);
        match outcome {
            Ok(success) => Ok(success),
            Err(e) if terminalized => {
                // The terminal result was already delivered; nothing to repair.
                Err(e)
            }
            Err(RunnerError::Cancelled(task_id)) => {
                match self.report_cancelled(state, &task, &mut logs).await {
                    Ok(()) => Err(RunnerError::Cancelled(task_id)),
                    Err(report_err) => Err(RunnerError::Protocol(format!(
                        "task {task_id} was cancelled by the server and the terminal \
                         result could not be delivered: {}",
                        redact(&report_err.to_string(), state, &task),
                    ))),
                }
            }
            Err(e) => match self
                .report_claimed_failure(state, &task, &mut logs, &e)
                .await
            {
                Ok(()) => Err(e),
                Err(report_err) => Err(RunnerError::Protocol(format!(
                    "task {} failed ({}) and the terminal result could not be delivered: {}",
                    task.id,
                    redact(&e.to_string(), state, &task),
                    redact(&report_err.to_string(), state, &task),
                ))),
            },
        }
    }

    /// Repair path for a claimed task that failed before it could terminalize
    /// itself: emit a bounded, redacted failure line, post the failure commit
    /// status while the per-job token is still valid (#2464), then deliver the
    /// terminal `UpdateTask`. Log and status delivery are best-effort — losing a
    /// log line is survivable, losing the terminal result strands the job.
    async fn report_claimed_failure(
        &self,
        state: &RunnerState,
        task: &Task,
        logs: &mut LogStreamer,
        err: &RunnerError,
    ) -> Result<()> {
        let detail = redact(&err.to_string(), state, task);
        let status_detail = failure_status_description(&detail);
        log::error!("task {} failed after claim: {detail}", task.id);

        if logs.is_sealed() {
            log::warn!(
                "failure occurred after task {} log stream was sealed; preserving the closed stream",
                task.id
            );
        } else {
            logs.add_line(format!("runner error: {detail}"));
            if let Err(e) = logs.flush(&*self.client, state, true).await {
                log::warn!(
                    "failure log delivery for task {} failed: {}",
                    task.id,
                    redact(&e.to_string(), state, task)
                );
            }
        }

        self.mirror(task, StatusState::Failure, &status_detail)
            .await;
        let workflow = workflow_payload::compile_task(task).unwrap_or_default();
        self.post_native_commit_status(task, &workflow, StatusState::Failure, &status_detail)
            .await;

        self.send_terminal_update(state, task.id, result::FAILURE)
            .await
            .map(drop)
    }

    /// Conclude a task the server cancelled while the runner held it
    /// (Refs #3724). By the time this runs, the workflow has been aborted and
    /// joined, so its process group is gone.
    ///
    /// The runner's own native commit status is concluded as a failure,
    /// "cancelled by the server". Gitea posts a separate "Canceled" status for
    /// the job: it hashes its context together with the workflow path, so the
    /// two rows never replace each other. Without this post, the runner's
    /// "build started" row would stay pending forever. The legacy mirror
    /// context is concluded the same way. The terminal `UpdateTask` reports
    /// `RESULT_CANCELLED`; the server already holds the task as cancelled and
    /// accepts it unchanged.
    async fn report_cancelled(
        &self,
        state: &RunnerState,
        task: &Task,
        logs: &mut LogStreamer,
    ) -> Result<()> {
        log::info!(
            "task {} was cancelled by the server; the workflow was stopped",
            task.id
        );
        if !logs.is_sealed() {
            logs.add_line("cancelled by the server; the runner stopped the workflow".to_string());
            if let Err(e) = logs.flush(&*self.client, state, true).await {
                log::warn!(
                    "cancellation log delivery for task {} failed: {}",
                    task.id,
                    redact(&e.to_string(), state, task)
                );
            }
        }
        self.conclude_cancelled_status(task).await;
        self.send_terminal_update(state, task.id, result::CANCELLED)
            .await
            .map(drop)
    }

    /// Mark the runner's native and legacy status rows as cancelled
    /// (Refs #3724).
    ///
    /// By now Gitea holds the task as cancelled, and an actions job token
    /// authenticates only while its task is Running. The correction therefore
    /// lands only through the runner status token (`RUNNER_STATUS_TOKEN`),
    /// which `post_native_commit_status` tries first. With the job token alone
    /// the post is refused and logged, and the runner's row keeps its last
    /// state.
    async fn conclude_cancelled_status(&self, task: &Task) {
        self.mirror(task, StatusState::Failure, CANCELLED_STATUS_DESC)
            .await;
        let workflow = workflow_payload::compile_task(task).unwrap_or_default();
        self.post_native_commit_status(
            task,
            &workflow,
            StatusState::Failure,
            CANCELLED_STATUS_DESC,
        )
        .await;
    }

    /// Finalize a claimed task the runner will not execute (Refs #3222).
    ///
    /// `FetchTask` claims a task before the poller's coexistence guard can reject
    /// it, so the claim still has to be concluded. Routing that through the same
    /// terminal-update path as every other claimed task keeps `TaskWorker` the
    /// single lifecycle owner: result 4 (`SKIPPED`, terminal and not counted as a
    /// run) with `stoppedAt`, delivered under the same bounded retry budget. The
    /// caller only logs the outcome.
    pub async fn finalize_skipped(&self, state: &RunnerState, task_id: i64) -> Result<()> {
        self.send_terminal_update(state, task_id, result::SKIPPED)
            .await
            .map(drop)
    }

    /// Deliver a terminal `UpdateTask` with a bounded retry budget. Gitea holds
    /// the job open until it sees this, so a transient 5xx/network blip must not
    /// abandon the task; a persistent outage returns the last error to the caller.
    /// The accepted response is returned so the caller can see the server's
    /// final view of the task.
    async fn send_terminal_update(
        &self,
        state: &RunnerState,
        task_id: i64,
        result_code: i32,
    ) -> Result<crate::types::UpdateTaskResponse> {
        let mut last_err = None;
        for attempt in 1..=TERMINAL_UPDATE_ATTEMPTS {
            match self
                .client
                .update_task(state, terminal_task_state(task_id, result_code))
                .await
            {
                Ok(response) => return Ok(response),
                Err(e) => {
                    log::warn!(
                        "terminal UpdateTask attempt {attempt}/{TERMINAL_UPDATE_ATTEMPTS} \
                         for task {task_id} failed: {e}"
                    );
                    last_err = Some(e);
                    if attempt < TERMINAL_UPDATE_ATTEMPTS {
                        tokio::time::sleep(TERMINAL_UPDATE_BACKOFF * attempt).await;
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            RunnerError::Protocol(format!("terminal UpdateTask for task {task_id} never ran"))
        }))
    }

    /// Execute an already-claimed task. Sets `terminalized` once the terminal
    /// `UpdateTask` has been accepted by the server; every error path out of
    /// here is repaired by [`TaskWorker::run`].
    async fn run_claimed(
        &self,
        state: &RunnerState,
        task: &Task,
        logs: &mut LogStreamer,
        terminalized: &mut bool,
    ) -> Result<bool> {
        let task = task.clone();
        // FetchTask has already claimed the task. Start lease maintenance before
        // payload compilation and observe it across every subsequent await,
        // including checkout and session/Firecracker setup.
        let mut heartbeat = TaskHeartbeat::spawn(
            self.client.clone(),
            state.clone(),
            task.id,
            self.heartbeat_interval,
            self.heartbeat_failure_attempts,
        );
        // Decode first, then materialise the repository and resolve every
        // `uses:` step before command policy sees the workflow. This preserves
        // action provenance instead of pretending trusted Node entrypoints are
        // ordinary repo-authored `node` commands.
        let workflow = match workflow_payload::compile_task(&task).and_then(|workflow| {
            workflow_payload::validate_pr230_context(&task, &workflow)?;
            prepare_workflow_steps(workflow, &task)
        }) {
            Ok(workflow) => workflow,
            Err(error) => {
                heartbeat.cancel_and_join().await?;
                return Err(error);
            }
        };
        let status_workflow = workflow.clone();
        let has_actions = workflow.steps.iter().any(|step| step.uses.is_some());
        if self.vm_mode == crate::config::VmMode::Firecracker && has_actions {
            heartbeat.cancel_and_join().await?;
            return Err(RunnerError::Compile(
                "action steps are not yet supported in Firecracker mode; refusing host-side action execution"
                    .to_string(),
            ));
        }

        // Preserve the existing run-step security ordering: ordinary commands
        // are rejected before checkout. Mixed workflows preflight their run
        // rows now, then receive a final provenance-aware compile after action
        // resolution.
        let precompiled_plan = if has_actions {
            let mut run_steps = workflow.clone();
            run_steps.steps.retain(|step| step.uses.is_none());
            if has_trusted_setup_node(&workflow, &self.action_resolver) {
                run_steps.steps.retain(|step| {
                    !is_node_command(step.policy_command.as_deref().unwrap_or(&step.command))
                });
            }
            if !run_steps.steps.is_empty() {
                race_heartbeat_result(&mut heartbeat, self.planner.compile(run_steps)).await?;
            }
            None
        } else {
            Some(
                race_heartbeat_result(&mut heartbeat, self.planner.compile(workflow.clone()))
                    .await?,
            )
        };

        // Check out the target repo at the task's sha so the build runs against
        // real repo content. Tasks that carry no repository/sha (e.g. existing
        // protocol-proof / one-step tasks) skip checkout and run in the bare
        // `checkout_dir`; a checkout that is attempted and fails is fatal.
        let work_dir =
            race_heartbeat_result(&mut heartbeat, self.resolve_work_dir(state, &task)).await?;
        let mut plan = if let Some(plan) = precompiled_plan {
            plan
        } else {
            let workflow = race_heartbeat_result(
                &mut heartbeat,
                resolve_workflow_actions(workflow, &task, &work_dir, &self.action_resolver),
            )
            .await?;
            race_heartbeat_result(&mut heartbeat, self.planner.compile(workflow)).await?
        };

        if self.vm_mode == crate::config::VmMode::LocalFirecracker {
            return self
                .run_local_firecracker(
                    state,
                    &task,
                    &status_workflow,
                    work_dir,
                    heartbeat,
                    logs,
                    terminalized,
                )
                .await;
        }

        // Build the execution stack. In Host mode (default, fail-open), commands
        // run directly on the host. In Firecracker mode, commands run inside
        // ephemeral Firecracker microVMs via fcctl-web.
        let http_client = Arc::new(terraphim_types::http_client::client());
        let mut step_environment = workflow_payload::step_environment(&task)?;
        if let Some(token) = workflow_payload::job_token(&task)?
            && let Some(origin) = checkout::origin_url(&work_dir, self.checkout_timeout).await?
        {
            step_environment.extend(workflow_payload::workflow_git_auth_environment(
                &origin, &token,
            )?);
        }
        plan.workflow.environment.extend(step_environment.clone());
        let (provider, executor): (
            Arc<dyn terraphim_github_runner::VmProvider>,
            Arc<dyn terraphim_github_runner::CommandExecutor>,
        ) = match self.vm_mode {
            crate::config::VmMode::Firecracker => {
                log::info!(
                    "vm_mode=Firecracker: using fcctl-web at {} (vm_type={})",
                    self.fcctl_url,
                    self.fcctl_vm_type
                );
                let auth_token = std::env::var("FIRECRACKER_AUTH_TOKEN").ok();
                (
                    Arc::new(FcctlWebProvider::new(self.fcctl_url.clone(), auth_token)),
                    Arc::new(VmCommandExecutor::new(self.fcctl_url.clone(), http_client)),
                )
            }
            crate::config::VmMode::Host => (
                Arc::new(HostVmProvider),
                Arc::new(
                    HostCommandExecutor::new(work_dir)
                        .with_unit_cgroup(self.unit_cgroup.clone())
                        .with_tool_cache_dir(&self.tool_cache_dir)
                        .map_err(|error| RunnerError::Execution(error.to_string()))?
                        .with_environment(step_environment)
                        .with_event_payload(
                            &workflow_payload::event_payload(&task)?
                                .unwrap_or_else(|| serde_json::json!({})),
                        )
                        .map_err(|error| RunnerError::Execution(error.to_string()))?,
                ),
            ),
            crate::config::VmMode::LocalFirecracker => {
                return Err(RunnerError::Execution(
                    "LocalFirecracker jobs must not reach the session executor".to_string(),
                ));
            }
        };
        let session_manager = Arc::new(SessionManager::with_provider(
            provider,
            SessionManagerConfig {
                default_vm_type: self.fcctl_vm_type.clone(),
                ..Default::default()
            },
        ));
        let exec = Arc::new(WorkflowExecutor::with_executor(
            executor.clone(),
            session_manager.clone(),
            WorkflowExecutorConfig {
                snapshot_on_success: false,
                auto_rollback: false,
                stop_on_failure: true,
                default_timeout: Duration::from_secs(1800),
                max_execution_time: Duration::from_secs(7200),
            },
        ));
        let session = complete_session_allocation(&mut heartbeat, async {
            session_manager
                .create_session_from_spec(&SessionStartSpec {
                    session_id: SessionId::new(),
                    vm_type: None,
                })
                .await
                .map_err(|e| RunnerError::Execution(e.to_string()))
        })
        .await?;

        // Everything after session creation runs inside this block so the session
        // is released on *every* exit path -- an error that escaped here used to
        // leak the allocated session (a live VM in Firecracker mode).
        let run_result: Result<bool> = async {
            // Allocation cannot be select-cancelled because an already-created
            // Firecracker VM would have no owner capable of releasing it. Observe
            // lease loss only after the returned session enters this release-owned
            // block, then fail promptly before starting any subsequent work.
            if heartbeat.is_finished() {
                return Err(heartbeat
                    .wait()
                    .await
                    .expect_err("heartbeat cannot stop while its owner holds the stop sender"));
            }

            // In Firecracker mode, clone the repo inside the VM before running
            // the workflow.  The host checkout is skipped (sources live in the VM).
            if self.vm_mode == crate::config::VmMode::Firecracker {
                if let (Some(full), Some(sha)) = (
                    workflow_payload::repository(&task)?,
                    workflow_payload::head_sha(&task)?,
                ) {
                    let base = self.instance_url.trim_end_matches('/');
                    let clone_url = format!("{base}/{full}.git");
                    let job_token = workflow_payload::job_token(&task)?.ok_or_else(|| {
                        RunnerError::Checkout(
                            "Firecracker checkout requires the per-job repository token"
                                .to_string(),
                        )
                    })?;
                    let git_environment: HashMap<String, String> =
                        workflow_payload::workflow_git_auth_environment(&clone_url, &job_token)?
                            .into_iter()
                            .collect();
                    let clone_cmd = format!(
                        "rm -rf /workspace && git init /workspace && cd /workspace && \
                         git remote add origin {} && \
                         git fetch --depth 1 origin {} && \
                         git checkout FETCH_HEAD",
                        shell_quote(&clone_url),
                        shell_quote(&sha)
                    );
                    log::info!(
                        "Firecracker: cloning {full}@{sha:.8} into VM {} at /workspace",
                        session.vm_id
                    );
                    match race_heartbeat(
                        &mut heartbeat,
                        executor.execute_with_environment(
                            &session,
                            &clone_cmd,
                            Duration::from_secs(120),
                            "/root",
                            &git_environment,
                        ),
                    )
                    .await?
                    {
                        Ok(result) if result.success() => log::info!(
                            "Firecracker: repo cloned in {:?} (exit {})",
                            result.duration,
                            result.exit_code
                        ),
                        Ok(result) => log::error!(
                            "Firecracker: git clone failed (exit {}): {}",
                            result.exit_code,
                            result.stderr
                        ),
                        Err(error) => log::error!("Firecracker: git clone error: {error}"),
                    }
                } else {
                    log::info!("Firecracker: task has no repo/sha; running workflow without clone");
                }
            }

            // Report running.
            race_heartbeat_result(&mut heartbeat, async {
                let response = self
                    .client
                    .update_task(state, started_task_state(task.id))
                    .await?;
                if response.is_cancelled() {
                    return Err(RunnerError::Cancelled(task.id));
                }
                Ok(())
            })
            .await?;
            race_heartbeat_result(&mut heartbeat, async {
                self.mirror(&task, StatusState::Pending, "build started")
                    .await;
                self.post_native_commit_status(
                    &task,
                    &status_workflow,
                    StatusState::Pending,
                    "build started",
                )
                .await;
                Ok(())
            })
            .await?;

            // The workflow runs in an owned task so heartbeat lease loss can
            // cancel and join it before the repair path publishes FAILURE.
            // Host commands are kill-on-drop process-group owners; Firecracker
            // commands are bounded by the session release after this block.
            let workflow = plan.workflow.clone();
            let execution_session = session.clone();
            let mut execution = OwnedWorkflowExecution::spawn(async move {
                exec.execute_workflow_in_session(&workflow, &execution_session)
                    .await
            });

            let outcome = tokio::select! {
                biased;
                heartbeat_result = heartbeat.wait() => {
                    let heartbeat_error = heartbeat_result.expect_err(
                        "heartbeat cannot stop while its owner still holds the stop sender"
                    );
                    execution.cancel_and_join().await?;
                    return Err(heartbeat_error);
                }
                execution_result = execution.wait() => match execution_result {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        heartbeat.cancel_and_join().await?;
                        return Err(RunnerError::Execution(format!(
                            "workflow execution task failed to join: {error}"
                        )));
                    }
                }
            };

            let log_delivery: Result<bool> = async {
                let success = match &outcome {
                    Ok(wf) => {
                        for step in &wf.steps {
                            logs.add_line(format!(
                                "[{:?}] {} (exit {:?})",
                                step.status, step.name, step.exit_code
                            ));
                            for line in step.stdout.lines() {
                                logs.add_line(line.to_string());
                            }
                            for line in step.stderr.lines() {
                                logs.add_line(line.to_string());
                            }
                            // Preserve #3387's durable, monotonic per-step log batches.
                            // Do not select-cancel an in-flight flush on lease loss:
                            // its exclusive ack cursor would become unknowable. Each
                            // RPC has the configured HTTP timeout and no-progress is
                            // bounded; observe heartbeat failure after the batch loop.
                            logs.flush(&*self.client, state, false).await?;
                            propagate_lease_failure_after_allocation(&mut heartbeat).await?;
                        }
                        logs.add_line(wf.summary.clone());
                        wf.success
                    }
                    Err(e) => {
                        logs.add_line(format!("execution error: {e}"));
                        false
                    }
                };

                // Seal monotonically. As above, never cancel UpdateLog mid-flight;
                // observe lease loss immediately after its bounded batch loop.
                logs.flush(&*self.client, state, true).await?;
                if heartbeat.is_finished() {
                    return Err(heartbeat.wait().await.expect_err(
                        "heartbeat cannot stop while its owner holds the stop sender",
                    ));
                }
                Ok(success)
            }
            .await;

            let success = match log_delivery {
                Ok(success) => success,
                Err(error) => {
                    heartbeat.cancel_and_join().await?;
                    return Err(error);
                }
            };

            // Post terminal commit status before UpdateTask: Gitea revokes the
            // per-job token after terminal publication (Refs #2464).
            let status_delivery = async {
                let terminal_state = if success {
                    StatusState::Success
                } else {
                    StatusState::Failure
                };
                let terminal_desc = if success {
                    "native build passed"
                } else {
                    TERMINAL_FAILURE_DESC
                };
                self.mirror(&task, terminal_state, terminal_desc).await;
                self.post_native_commit_status(
                    &task,
                    &status_workflow,
                    terminal_state,
                    terminal_desc,
                )
                .await;
                Ok::<(), RunnerError>(())
            };

            heartbeat = await_status_delivery(heartbeat, status_delivery).await?;

            // Last safe point: join before publishing terminal state, so no
            // heartbeat can race after SUCCESS/FAILURE.
            heartbeat.stop_and_join().await?;
            let response = self
                .send_terminal_update(
                    state,
                    task.id,
                    if success {
                        result::SUCCESS
                    } else {
                        result::FAILURE
                    },
                )
                .await?;
            // From here on the task is finished on the server: the repair path in
            // `run` must not send a second terminal result.
            *terminalized = true;

            // A cancel that landed after the last heartbeat is only visible
            // here: Gitea keeps the task cancelled and answers the terminal
            // update with RESULT_CANCELLED. Report the server's outcome, not
            // the local one, and correct the status row this runner just
            // posted (Refs #3724).
            if response.is_cancelled() {
                self.conclude_cancelled_status(&task).await;
                return Err(RunnerError::Cancelled(task.id));
            }
            Ok(success)
        }
        .await;

        let _ = session_manager.release_session(&session.id).await;
        run_result
    }

    /// Build the `fcctl` request for a checked-out task.
    ///
    /// `workflow` is the workflow as authored. Policy has already approved it,
    /// but the planner's `rch exec --` rewrite targets the host and would fail in
    /// the guest, so the rewritten copy is not used.
    fn local_fc_request(
        &self,
        job_fc: &crate::config::LocalFcConfig,
        state: &RunnerState,
        task: &Task,
        workflow: &terraphim_github_runner::ParsedWorkflow,
        work_dir: &std::path::Path,
    ) -> Result<local_fc::CiRunRequest> {
        let (Some(repo), Some(sha)) = (
            workflow_payload::repository(task)?,
            workflow_payload::head_sha(task)?,
        ) else {
            return Err(RunnerError::Execution(format!(
                "task {} carries no repository/sha; LocalFirecracker needs both",
                task.id
            )));
        };
        // RUNNER_CHECKOUT_DIR may be relative; the contract needs an absolute path.
        let workspace = std::path::absolute(work_dir).map_err(|e| {
            RunnerError::Execution(format!("resolve workspace {}: {e}", work_dir.display()))
        })?;
        let request = local_fc::build_request(
            job_fc,
            &workspace,
            &repo,
            &sha,
            &workflow.steps,
            local_fc::sanitize_env(workflow.environment.clone()),
        )?;
        // A secret can also arrive as a value, under a harmless name or inside a
        // command. Refuse it rather than pass it to the guest.
        let secrets = known_secrets(state, task);
        let carries_secret = |text: &str| secrets.iter().any(|secret| text.contains(secret));
        if request
            .steps
            .iter()
            .any(|step| carries_secret(&step.name) || carries_secret(&step.command))
            || request.env.values().any(|value| carries_secret(value))
        {
            return Err(RunnerError::Execution(
                "workflow contains a credential value; refusing to send it to the guest"
                    .to_string(),
            ));
        }
        Ok(request)
    }

    /// Run a checked-out task in a local microVM and terminalize it.
    ///
    /// The `fcctl` future is polled here rather than spawned: returning early on
    /// lease loss drops it, which kills the child, and a slow log sink applies
    /// back-pressure to the child's stderr instead of growing a queue.
    #[allow(clippy::too_many_arguments)]
    async fn run_local_firecracker(
        &self,
        state: &RunnerState,
        task: &Task,
        workflow: &terraphim_github_runner::ParsedWorkflow,
        work_dir: PathBuf,
        mut heartbeat: TaskHeartbeat,
        logs: &mut LogStreamer,
        terminalized: &mut bool,
    ) -> Result<bool> {
        let runs_on = workflow_payload::job_runs_on(task);
        let timeout_mins = workflow_payload::job_timeout_minutes(task);
        let job_fc = local_fc::resolve_job_config(&self.local_fc, &runs_on, timeout_mins);
        let request = match self.local_fc_request(&job_fc, state, task, workflow, &work_dir) {
            Ok(request) => request,
            Err(error) => {
                heartbeat.cancel_and_join().await?;
                return Err(error);
            }
        };

        race_heartbeat_result(&mut heartbeat, async {
            self.client
                .update_task(state, started_task_state(task.id))
                .await?;
            self.mirror(task, StatusState::Pending, "build started")
                .await;
            self.post_native_commit_status(task, workflow, StatusState::Pending, "build started")
                .await;
            Ok(())
        })
        .await?;

        let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let outcome = {
            let run = local_fc::run_local_fc(&job_fc, &request, move |line| {
                let _ = line_tx.send(line.to_string());
            });
            tokio::pin!(run);
            let mut flush_tick = tokio::time::interval(LIVE_LOG_FLUSH_INTERVAL);
            flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    // Received lines go first, so the queue empties before the
                    // child is polled for more.
                    biased;
                    heartbeat_result = heartbeat.wait() => {
                        return Err(heartbeat_result.expect_err(
                            "heartbeat cannot stop while its owner still holds the stop sender"
                        ));
                    }
                    Some(line) = line_rx.recv() => logs.add_line(line),
                    _ = flush_tick.tick() => {
                        // Rows stay buffered until acknowledged and the sealing
                        // flush below is authoritative, so a transient failure
                        // must not abort a healthy build.
                        if let Err(error) = logs.flush(&*self.client, state, false).await {
                            log::warn!(
                                "live log flush for task {} failed: {}",
                                task.id,
                                redact(&error.to_string(), state, task)
                            );
                        }
                    }
                    outcome = &mut run => break outcome,
                }
            }
        };
        while let Ok(line) = line_rx.try_recv() {
            logs.add_line(line);
        }

        let success = match outcome {
            Ok(report) => {
                for step in &report.steps {
                    logs.add_line(format!(
                        "[{}] exit {} in {} ms",
                        step.name, step.exit_code, step.duration_ms
                    ));
                }
                logs.add_line(format!(
                    "fcctl: passed in {:.2} guest seconds (boot_id {}, deps cache hit: {})",
                    report.guest_seconds, report.boot_id, report.deps_cache_hit
                ));
                true
            }
            Err(error) => {
                for line in error.to_string().lines() {
                    logs.add_line(line);
                }
                false
            }
        };

        // As in the session path, never cancel UpdateLog mid-flight; observe
        // lease loss immediately after its bounded batch loop.
        if let Err(error) = logs.flush(&*self.client, state, true).await {
            heartbeat.cancel_and_join().await?;
            return Err(error);
        }
        propagate_lease_failure_after_allocation(&mut heartbeat).await?;

        // Commit status precedes UpdateTask because Gitea revokes the per-job
        // token after terminal publication (Refs #2464).
        let (status, description, result_code) = if success {
            (StatusState::Success, "native build passed", result::SUCCESS)
        } else {
            (StatusState::Failure, TERMINAL_FAILURE_DESC, result::FAILURE)
        };
        let mut heartbeat = await_status_delivery(heartbeat, async {
            self.mirror(task, status, description).await;
            self.post_native_commit_status(task, workflow, status, description)
                .await;
            Ok(())
        })
        .await?;
        heartbeat.stop_and_join().await?;
        let response = self
            .send_terminal_update(state, task.id, result_code)
            .await?;
        *terminalized = true;
        if response.is_cancelled() {
            self.conclude_cancelled_status(task).await;
            return Err(RunnerError::Cancelled(task.id));
        }
        Ok(success)
    }
}

/// Interval between live log deliveries while `fcctl` runs.
const LIVE_LOG_FLUSH_INTERVAL: Duration = Duration::from_secs(1);

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Description attached to every terminal failure status/mirror post.
const TERMINAL_FAILURE_DESC: &str = "native build failed";

/// Description of the status the runner posts for a task Gitea cancelled.
const CANCELLED_STATUS_DESC: &str = "cancelled by the server";

/// Preserve a redacted post-seal failure explanation in commit status, because
/// #3387 correctly forbids appending another row after `UpdateLog(no_more=true)`.
fn failure_status_description(detail: &str) -> String {
    format!("runner failure: {detail}")
}

/// Attempts allowed for delivering a terminal `UpdateTask` (1 try + 2 retries).
const TERMINAL_UPDATE_ATTEMPTS: u32 = 3;

/// Base backoff between terminal `UpdateTask` attempts; scaled by attempt number.
const TERMINAL_UPDATE_BACKOFF: Duration = Duration::from_millis(200);

/// Owned heartbeat task. Its lifecycle owner joins it before terminal state.
struct TaskHeartbeat {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    join: tokio::task::JoinHandle<Result<()>>,
    joined: bool,
}

impl TaskHeartbeat {
    fn spawn<C: GiteaRunnerClient + 'static>(
        client: Arc<C>,
        state: RunnerState,
        task_id: i64,
        interval: Duration,
        failure_attempts: u32,
    ) -> Self {
        let (stop, mut stop_rx) = tokio::sync::oneshot::channel();
        let join = tokio::spawn(async move {
            let mut consecutive_failures = 0;
            loop {
                tokio::select! {
                    biased;
                    _ = &mut stop_rx => return Ok(()),
                    _ = tokio::time::sleep(interval) => {}
                }

                match client
                    .update_task(&state, heartbeat_task_state(task_id))
                    .await
                {
                    // Gitea answers every UpdateTask with the task's current
                    // status. A task it has cancelled (a newer PR head
                    // superseded it, or a user cancelled the run) reports
                    // RESULT_CANCELLED; ending the heartbeat with `Cancelled`
                    // makes the owner stop the workflow (Refs #3724).
                    Ok(response) if response.is_cancelled() => {
                        return Err(RunnerError::Cancelled(task_id));
                    }
                    Ok(_) => consecutive_failures = 0,
                    Err(error) => {
                        consecutive_failures += 1;
                        log::warn!(
                            "claimed-task heartbeat attempt {consecutive_failures}/\
                             {failure_attempts} for task {task_id} failed: {error}"
                        );
                        if consecutive_failures >= failure_attempts {
                            return Err(RunnerError::Protocol(format!(
                                "claimed-task heartbeat for task {task_id} failed \
                                 {failure_attempts} consecutive times; failing closed: \
                                 {error}"
                            )));
                        }
                    }
                }
            }
        });
        Self {
            stop: Some(stop),
            join,
            joined: false,
        }
    }

    async fn stop_and_join(&mut self) -> Result<()> {
        if self.joined {
            return Ok(());
        }
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let joined = (&mut self.join).await.map_err(|error| {
            RunnerError::Protocol(format!(
                "claimed-task heartbeat task failed to join: {error}"
            ))
        })?;
        self.joined = true;
        joined
    }

    async fn cancel_and_join(&mut self) -> Result<()> {
        self.stop.take();
        if self.joined {
            return Ok(());
        }
        if !self.join.is_finished() {
            self.join.abort();
        }
        let joined = match (&mut self.join).await {
            Ok(result) => result,
            Err(error) if error.is_cancelled() => Ok(()),
            Err(error) => Err(RunnerError::Protocol(format!(
                "cancelled claimed-task heartbeat failed to join: {error}"
            ))),
        };
        self.joined = true;
        joined
    }

    fn is_finished(&self) -> bool {
        self.join.is_finished()
    }

    async fn wait(&mut self) -> Result<()> {
        let joined = (&mut self.join).await;
        self.joined = true;
        joined.map_err(|error| {
            RunnerError::Protocol(format!(
                "claimed-task heartbeat task failed to join: {error}"
            ))
        })?
    }
}

impl Drop for TaskHeartbeat {
    fn drop(&mut self) {
        if !self.joined {
            self.join.abort();
        }
    }
}

async fn race_heartbeat<F, T>(heartbeat: &mut TaskHeartbeat, operation: F) -> Result<T>
where
    F: Future<Output = T>,
{
    tokio::pin!(operation);
    tokio::select! {
        biased;
        heartbeat_result = heartbeat.wait() => {
            Err(heartbeat_result.expect_err(
                "heartbeat cannot stop while its owner still holds the stop sender"
            ))
        }
        value = &mut operation => Ok(value),
    }
}

/// Race a fallible post-claim operation against lease loss. An operation error
/// cancels and joins the heartbeat before repair terminalization begins.
async fn race_heartbeat_result<F, T>(heartbeat: &mut TaskHeartbeat, operation: F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    tokio::pin!(operation);
    tokio::select! {
        biased;
        heartbeat_result = heartbeat.wait() => {
            Err(heartbeat_result.expect_err(
                "heartbeat cannot stop while its owner still holds the stop sender"
            ))
        }
        operation_result = &mut operation => match operation_result {
            Ok(value) => Ok(value),
            Err(error) => {
                heartbeat.cancel_and_join().await?;
                Err(error)
            }
        }
    }
}

async fn complete_session_allocation<F, T>(
    heartbeat: &mut TaskHeartbeat,
    allocation: F,
) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    match allocation.await {
        Ok(value) => Ok(value),
        Err(error) => {
            heartbeat.cancel_and_join().await?;
            Err(error)
        }
    }
}

async fn propagate_lease_failure_after_allocation(heartbeat: &mut TaskHeartbeat) -> Result<()> {
    if heartbeat.is_finished() {
        return Err(heartbeat
            .wait()
            .await
            .expect_err("heartbeat cannot stop while its owner holds the stop sender"));
    }
    Ok(())
}

async fn await_status_delivery<F>(
    mut heartbeat: TaskHeartbeat,
    status_delivery: F,
) -> Result<TaskHeartbeat>
where
    F: Future<Output = Result<()>>,
{
    tokio::pin!(status_delivery);
    tokio::select! {
        biased;
        heartbeat_result = heartbeat.wait() => {
            return Err(heartbeat_result.expect_err(
                "heartbeat cannot stop while its owner still holds the stop sender"
            ));
        }
        status_result = &mut status_delivery => {
            if let Err(error) = status_result {
                heartbeat.cancel_and_join().await?;
                return Err(error);
            }
        }
    }
    Ok(heartbeat)
}

type WorkflowTaskResult = terraphim_github_runner::Result<terraphim_github_runner::WorkflowResult>;

/// Owned workflow cancellation boundary. Lease loss aborts and joins it so
/// process-group guards run before terminal failure publication.
struct OwnedWorkflowExecution {
    join: tokio::task::JoinHandle<WorkflowTaskResult>,
}

impl OwnedWorkflowExecution {
    fn spawn(future: impl Future<Output = WorkflowTaskResult> + Send + 'static) -> Self {
        Self {
            join: tokio::spawn(future),
        }
    }

    async fn wait(&mut self) -> std::result::Result<WorkflowTaskResult, tokio::task::JoinError> {
        (&mut self.join).await
    }

    async fn cancel_and_join(mut self) -> Result<()> {
        self.join.abort();
        match (&mut self.join).await {
            Ok(_) => Ok(()),
            Err(error) if error.is_cancelled() => Ok(()),
            Err(error) => Err(RunnerError::Execution(format!(
                "cancelled workflow task failed to join: {error}"
            ))),
        }
    }
}

impl Drop for OwnedWorkflowExecution {
    fn drop(&mut self) {
        self.join.abort();
    }
}

/// First nonterminal update: records when execution began.
fn started_task_state(task_id: i64) -> UpdateTaskRequest {
    UpdateTaskRequest {
        state: TaskState {
            id: task_id,
            result: result::UNSPECIFIED,
            started_at: Some(chrono::Utc::now().to_rfc3339()),
            stopped_at: None,
            steps: Vec::new(),
        },
        outputs: BTreeMap::new(),
    }
}

/// Periodic lease refresh: minimal and explicitly nonterminal.
fn heartbeat_task_state(task_id: i64) -> UpdateTaskRequest {
    UpdateTaskRequest {
        state: TaskState {
            id: task_id,
            result: result::UNSPECIFIED,
            started_at: None,
            stopped_at: None,
            steps: Vec::new(),
        },
        outputs: BTreeMap::new(),
    }
}

/// Minimal terminal `UpdateTask` payload: a result code plus `stopped_at`, which
/// is what Gitea needs to move the job out of running.
fn terminal_task_state(task_id: i64, result_code: i32) -> UpdateTaskRequest {
    UpdateTaskRequest {
        state: TaskState {
            id: task_id,
            result: result_code,
            started_at: None,
            stopped_at: Some(chrono::Utc::now().to_rfc3339()),
            steps: Vec::new(),
        },
        outputs: BTreeMap::new(),
    }
}

/// Strip credentials from text that is about to be logged or returned.
///
/// Error strings can carry the runner registration token or the per-job
/// repository token (checkout errors embed the authenticated clone URL), and
/// task secrets can appear in command output. Every known secret value is
/// replaced by a fixed marker; nothing else about the message is altered.
fn redact(text: &str, state: &RunnerState, task: &Task) -> String {
    let mut out = text.to_string();
    let mut redactions = Vec::new();
    for secret in known_secrets(state, task) {
        let basic =
            base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{secret}"));
        redactions.push(format!("Authorization: Basic {basic}"));
        redactions.push(basic);
        redactions.push(secret);
    }
    redactions.sort_by_key(|value| std::cmp::Reverse(value.len()));
    redactions.dedup();
    for secret in redactions {
        out = out.replace(&secret, "***");
    }
    out
}

/// Every credential value known for this task. Values under eight characters are
/// left out because they would match ordinary text.
fn known_secrets(state: &RunnerState, task: &Task) -> Vec<String> {
    let mut secrets: Vec<String> = vec![state.token.clone()];
    if let Some(job_token) = workflow_payload::job_token(task).ok().flatten() {
        secrets.push(job_token);
    }
    secrets.extend(task.secrets.values().cloned());
    secrets.retain(|secret| secret.len() >= 8);
    secrets
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;

    struct BlockingHeartbeatClient {
        heartbeat_started: Arc<Notify>,
        heartbeat_cancelled: Arc<AtomicBool>,
    }

    struct FailingHeartbeatClient;

    struct CancellationProof(Arc<AtomicBool>);

    impl Drop for CancellationProof {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl GiteaRunnerClient for BlockingHeartbeatClient {
        async fn register(
            &self,
            _: crate::types::RegisterRequest,
        ) -> Result<crate::types::RunnerInfo> {
            unreachable!()
        }

        async fn declare(
            &self,
            _: &RunnerState,
            _: crate::types::DeclareRequest,
        ) -> Result<crate::types::DeclareResponse> {
            unreachable!()
        }

        async fn fetch_task(
            &self,
            _: &RunnerState,
            _: i64,
        ) -> Result<crate::types::FetchTaskResponse> {
            unreachable!()
        }

        async fn update_task(
            &self,
            _: &RunnerState,
            _: UpdateTaskRequest,
        ) -> Result<crate::types::UpdateTaskResponse> {
            let _proof = CancellationProof(self.heartbeat_cancelled.clone());
            self.heartbeat_started.notify_one();
            std::future::pending().await
        }

        async fn update_log(
            &self,
            _: &RunnerState,
            _: crate::types::UpdateLogRequest,
        ) -> Result<crate::types::UpdateLogResponse> {
            unreachable!()
        }
    }

    #[async_trait]
    impl GiteaRunnerClient for FailingHeartbeatClient {
        async fn register(
            &self,
            _: crate::types::RegisterRequest,
        ) -> Result<crate::types::RunnerInfo> {
            unreachable!()
        }

        async fn declare(
            &self,
            _: &RunnerState,
            _: crate::types::DeclareRequest,
        ) -> Result<crate::types::DeclareResponse> {
            unreachable!()
        }

        async fn fetch_task(
            &self,
            _: &RunnerState,
            _: i64,
        ) -> Result<crate::types::FetchTaskResponse> {
            unreachable!()
        }

        async fn update_task(
            &self,
            _: &RunnerState,
            _: UpdateTaskRequest,
        ) -> Result<crate::types::UpdateTaskResponse> {
            Err(RunnerError::Protocol("deterministic lease failure".into()))
        }

        async fn update_log(
            &self,
            _: &RunnerState,
            _: crate::types::UpdateLogRequest,
        ) -> Result<crate::types::UpdateLogResponse> {
            unreachable!()
        }
    }

    fn test_state() -> RunnerState {
        RunnerState {
            uuid: "test-uuid".into(),
            token: "test-token".into(),
            name: "test-runner".into(),
            version: "test-version".into(),
            labels: vec![],
            ephemeral: false,
        }
    }

    #[tokio::test]
    async fn malformed_claimed_repository_never_falls_back_to_runner_cwd() {
        let checkout = tempfile::tempdir().unwrap();
        let worker = TaskWorker::new(
            Arc::new(FailingHeartbeatClient),
            Arc::new(crate::taxonomy_policy::TaxonomyPlanner::default_policy(
                true,
            )),
            "https://gitea.invalid",
            checkout.path(),
        );
        let task = Task {
            id: 3427,
            context: serde_json::json!({
                "github": {
                    "repository": {"owner": "terraphim", "name": "gitea"},
                    "sha": "0123456789abcdef0123456789abcdef01234567"
                }
            }),
            ..Task::default()
        };
        let error = worker
            .resolve_work_dir(&test_state(), &task)
            .await
            .expect_err("a malformed claimed repository must fail closed");
        assert!(error.to_string().contains("repository"), "{error}");
    }

    #[tokio::test]
    async fn absent_repository_coordinates_use_the_dedicated_checkout_root() {
        let checkout = tempfile::tempdir().unwrap();
        let worker = TaskWorker::new(
            Arc::new(FailingHeartbeatClient),
            Arc::new(crate::taxonomy_policy::TaxonomyPlanner::default_policy(
                true,
            )),
            "https://gitea.invalid",
            checkout.path(),
        );
        for context in [
            serde_json::json!({"repository": "terraphim/gitea"}),
            serde_json::json!({"sha": "0123456789abcdef0123456789abcdef01234567"}),
        ] {
            let task = Task {
                id: 3427,
                context,
                ..Task::default()
            };
            let work_dir = worker
                .resolve_work_dir(&test_state(), &task)
                .await
                .expect("an absent coordinate is not malformed");
            assert_eq!(work_dir, checkout.path());
        }
    }

    #[test]
    fn redaction_covers_raw_and_derived_basic_credentials() {
        let state = test_state();
        let task = Task {
            context: serde_json::json!({"token": "job-token-credential"}),
            ..Task::default()
        };
        let environment = workflow_payload::workflow_git_auth_environment(
            "https://gitea.invalid/terraphim/gitea.git",
            "job-token-credential",
        )
        .unwrap();
        let header = environment["GIT_CONFIG_VALUE_0"].clone();
        let encoded = header.trim_start_matches("Authorization: Basic ");
        let text = format!("raw=job-token-credential header={header} encoded={encoded}");
        let redacted = redact(&text, &state, &task);
        assert!(!redacted.contains("job-token-credential"));
        assert!(!redacted.contains(encoded));
        assert!(!redacted.contains(&header));
    }

    #[tokio::test]
    async fn status_delivery_error_joins_an_in_flight_heartbeat_before_propagating() {
        let heartbeat_started = Arc::new(Notify::new());
        let heartbeat_cancelled = Arc::new(AtomicBool::new(false));
        let client = Arc::new(BlockingHeartbeatClient {
            heartbeat_started: heartbeat_started.clone(),
            heartbeat_cancelled: heartbeat_cancelled.clone(),
        });
        let heartbeat =
            TaskHeartbeat::spawn(client, test_state(), 3390, Duration::from_millis(1), 3);
        let status_delivery = async move {
            heartbeat_started.notified().await;
            Err(RunnerError::Protocol(
                "deterministic status-delivery failure".into(),
            ))
        };

        let error = match await_status_delivery(heartbeat, status_delivery).await {
            Err(error) => error,
            Ok(_) => panic!("status-delivery failure must propagate"),
        };

        assert!(error.to_string().contains("status-delivery failure"));
        assert!(
            heartbeat_cancelled.load(Ordering::SeqCst),
            "status error returned before the in-flight heartbeat was cancelled and joined"
        );
    }

    #[tokio::test]
    async fn session_allocation_completes_before_lease_failure_is_observed() {
        let mut heartbeat = TaskHeartbeat::spawn(
            Arc::new(FailingHeartbeatClient),
            test_state(),
            3390,
            Duration::from_millis(1),
            1,
        );
        let allocation_completed = Arc::new(AtomicBool::new(false));
        let completed = allocation_completed.clone();

        let session = complete_session_allocation(&mut heartbeat, async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            completed.store(true, Ordering::SeqCst);
            Ok("owned-session")
        })
        .await;

        assert!(
            allocation_completed.load(Ordering::SeqCst),
            "lease loss must not cancel an allocation that may already own a VM"
        );
        assert_eq!(
            session.expect("the acquired session must reach the release-owned scope"),
            "owned-session"
        );
        let lease_error = propagate_lease_failure_after_allocation(&mut heartbeat)
            .await
            .expect_err("the release-owned scope must promptly propagate pending lease loss");
        assert!(
            lease_error
                .to_string()
                .contains("deterministic lease failure"),
            "{lease_error}"
        );
    }
}
