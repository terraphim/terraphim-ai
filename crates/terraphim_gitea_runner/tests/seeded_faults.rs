//! Seeded fault exploration of the claimed-task lifecycle (Refs #3660).
//!
//! The real [`Poller`], `TaskWorker`, `LogStreamer` and `TaskJournal` run
//! against [`SemanticTwin`], an in-process implementation of
//! [`GiteaRunnerClient`] that models the Gitea `RunnerService` semantics the
//! runner depends on, and injects per-call faults drawn from a seed: delay,
//! 5xx, lost response, no-progress `UpdateLog` ack, request timeout, and a
//! runner restart that resumes from the journal directory. Nothing inside the
//! runner is replaced; only the server is a semantic twin. Workflow steps are
//! real `sh` child processes writing real marker directories, and the journal
//! lives in a real temporary directory.
//!
//! # Invariants
//!
//! * every claimed task reaches exactly one terminal state on the server, and
//!   a terminal `UpdateTask` is only ever re-sent after the runner lost the
//!   reply to an earlier one;
//! * the journal never acknowledges more rows than it produced, never claims a
//!   row that is not on disk, and every row the server committed is the
//!   journal's row at that index, so a restart cannot lose a row; `final.json`,
//!   if present, is never rewritten;
//! * a task that did not execute (no marker directory) never reports
//!   `SUCCESS`, and a workflow whose step failed never reports `SUCCESS`.
//!
//! The journal checks run at every server call: each call is an await point at
//! which the runner process could die, so the on-disk journal at that moment
//! is the image a restart would recover from.
//!
//! # Time
//!
//! Each seed runs on its own current-thread runtime with a paused clock, so
//! backoffs, injected delays and timeouts cost no wall time. Tokio advances a
//! paused clock to the next timer whenever the runtime is idle, and a real
//! child process leaves it idle. The step timeout (1800 s) would therefore
//! fire as soon as a step starts. A 1 ms claimed-task heartbeat keeps a timer
//! that close, so every auto-advance is a 1 ms jump and the 1800 s timeout is
//! only reached if a child runs for seconds of wall time. Heartbeat faults are
//! drawn from their own stream because their count depends on wall time; every
//! other call's fault is a pure function of the seed, task and call ordinal,
//! so a failing seed replays.
//!
//! Replay one seed with:
//!
//! ```text
//! RUNNER_FAULT_SEED=<n> cargo test -p terraphim_gitea_runner --test seeded_faults -- --nocapture
//! ```
//!
//! `RUNNER_FAULT_SEEDS=<count>` overrides the number of seeds (default 200).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use serde_json::json;
use terraphim_gitea_runner::TaxonomyPlanner;
use terraphim_gitea_runner::client::GiteaRunnerClient;
use terraphim_gitea_runner::config::RunnerConfig;
use terraphim_gitea_runner::poller::Poller;
use terraphim_gitea_runner::state::RunnerState;
use terraphim_gitea_runner::task_journal::JournalMeta;
use terraphim_gitea_runner::types::{
    DeclareRequest, DeclareResponse, FetchTaskResponse, LogRow, RegisterRequest, RunnerInfo, Task,
    UpdateLogRequest, UpdateLogResponse, UpdateTaskRequest, UpdateTaskResponse, result,
};
use terraphim_gitea_runner::{Result, RunnerError};

/// Seeds explored by default; each one is a fresh server, runner and journal.
const DEFAULT_SEEDS: u64 = 200;
/// Polls allowed per seed before the run is declared non-convergent.
const MAX_POLLS: usize = 64;
/// Runner restarts the twin may inject into one seed.
const MAX_RESTARTS: u32 = 2;
/// Consecutive uncommitted terminal `UpdateTask` failures the twin allows per
/// task. Kept below the runner's three-attempt budget: these model the
/// transient blips that budget exists to absorb, not a persistent outage.
const TERMINAL_FAILURE_STREAK_CAP: u32 = 2;
/// Modelled per-request timeout (reqwest's `http_request_timeout`).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
/// `FetchTask` bound applied by the poller; shorter than [`REQUEST_TIMEOUT`]
/// so a hung fetch is cancelled by the poller, as in production.
const POLL_TIMEOUT: Duration = Duration::from_secs(1);
/// Claimed-task heartbeat interval; see the module docs on paused time.
const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(1);
/// The only repository the runner accepts; anything else is released SKIPPED.
const ACTIVE_REPO: &str = "proof";
/// A command the default policy rejects before anything executes.
const REJECTED_COMMAND: &str = "./scripts/check-tinyclaw-test-hermeticity.sh";

// ---------------------------------------------------------------------------
// Deterministic randomness
// ---------------------------------------------------------------------------

/// SplitMix64 finaliser: a pure, well-mixed hash of one word.
fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Hash `seed` with a call coordinate; the same inputs always give the same draw.
fn draw(seed: u64, parts: &[u64]) -> u64 {
    parts.iter().fold(mix(seed), |acc, part| mix(acc ^ part))
}

/// Walk a percentage table: returns the first entry whose cumulative weight
/// covers `roll % 100`, or `None` for the remainder.
fn pick<T: Copy>(roll: u64, table: &[(u64, T)]) -> Option<T> {
    let mut point = roll % 100;
    for (weight, value) in table {
        if point < *weight {
            return Some(*value);
        }
        point -= weight;
    }
    None
}

// ---------------------------------------------------------------------------
// Workload
// ---------------------------------------------------------------------------

/// What a queued task is, and therefore what the runner may legitimately do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Runs and succeeds: echo a line, then create its marker directory.
    Pass,
    /// Runs and fails: creates its marker, then a step exits non-zero.
    Fail,
    /// Policy rejects it at compile time, before any step runs.
    Rejected,
    /// The payload cannot be decoded.
    Malformed,
    /// Not in `active_repos`: released SKIPPED without running.
    Foreign,
}

impl Kind {
    /// Whether a correct runner may ever execute a step of this task.
    fn may_execute(self) -> bool {
        matches!(self, Kind::Pass | Kind::Fail)
    }
}

fn marker(id: i64) -> String {
    format!("ran-{id}")
}

fn workflow_yaml(steps: &[String]) -> String {
    let mut yaml =
        String::from("name: seeded\njobs:\n  build:\n    runs-on: terraphim-native\n    steps:\n");
    for (index, run) in steps.iter().enumerate() {
        yaml.push_str(&format!("      - name: Step{index}\n        run: {run}\n"));
    }
    yaml
}

fn build_task(id: i64, kind: Kind) -> Task {
    let mark = marker(id);
    let steps = match kind {
        Kind::Pass | Kind::Foreign => vec![format!("echo out-{id}"), format!("mkdir -p {mark}")],
        Kind::Fail => vec![format!("mkdir -p {mark}"), format!("test -e missing-{id}")],
        Kind::Rejected => vec![format!("mkdir -p {mark}"), REJECTED_COMMAND.to_string()],
        Kind::Malformed => Vec::new(),
    };
    let payload = if kind == Kind::Malformed {
        "!!!! not base64 !!!!".to_string()
    } else {
        base64::engine::general_purpose::STANDARD.encode(workflow_yaml(&steps))
    };
    let repository = if kind == Kind::Foreign {
        "terraphim/elsewhere".to_string()
    } else {
        format!("terraphim/{ACTIVE_REPO}")
    };
    Task {
        id,
        workflow_payload: payload,
        context: json!({"github": {"repository": repository}}),
        needs: json!({}),
        ..Task::default()
    }
}

/// Two to four tasks whose kinds are drawn from the seed.
fn workload(seed: u64) -> Vec<(i64, Kind)> {
    const KINDS: [(u64, Kind); 5] = [
        (40, Kind::Pass),
        (15, Kind::Fail),
        (15, Kind::Rejected),
        (10, Kind::Malformed),
        (20, Kind::Foreign),
    ];
    let count = 2 + draw(seed, &[0xC0_0117]) % 3;
    (0..count)
        .map(|index| {
            let kind = pick(draw(seed, &[0x7A5C, index]), &KINDS).unwrap_or(Kind::Pass);
            (1000 + index as i64, kind)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Fault model
// ---------------------------------------------------------------------------

/// The server call being made, which decides the fault table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Call {
    Fetch,
    Started,
    Heartbeat,
    Terminal,
    Log,
    Seal,
}

impl Call {
    fn code(self) -> u64 {
        self as u64 + 1
    }

    /// Per-call fault table, in percent; the remainder is no fault.
    fn table(self) -> &'static [(u64, Fault)] {
        use Fault::*;
        match self {
            Call::Fetch => &[
                (8, Delay),
                (6, ServerError),
                (4, Timeout { committed: false }),
                (3, Restart { committed: true }),
            ],
            Call::Started => &[
                (6, Delay),
                (6, ServerError),
                (3, LostResponse),
                (3, Timeout { committed: true }),
                (3, Restart { committed: false }),
            ],
            Call::Heartbeat => &[(3, ServerError)],
            Call::Terminal => &[
                (6, Delay),
                (15, ServerError),
                (6, LostResponse),
                (2, Timeout { committed: false }),
                (2, Timeout { committed: true }),
                (2, Restart { committed: false }),
                (2, Restart { committed: true }),
            ],
            Call::Log => &[
                (6, Delay),
                (8, ServerError),
                (4, LostResponse),
                (8, NoProgress),
                (2, Timeout { committed: false }),
                (2, Timeout { committed: true }),
                (2, Restart { committed: false }),
                (2, Restart { committed: true }),
            ],
            Call::Seal => &[
                (5, Delay),
                (6, ServerError),
                (3, Timeout { committed: false }),
                (3, Restart { committed: false }),
            ],
        }
    }
}

/// One injected behaviour for one server call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    None,
    /// Answer correctly after a short delay.
    Delay,
    /// HTTP 5xx before the server applies anything.
    ServerError,
    /// The server applies the request, then the reply is lost.
    LostResponse,
    /// `UpdateLog` answers `ack == index` without committing (dedup bail).
    NoProgress,
    /// The request times out client-side, before or after the server applied it.
    Timeout {
        committed: bool,
    },
    /// The runner process dies at this call, before or after the server applied it.
    Restart {
        committed: bool,
    },
}

impl Fault {
    fn label(self) -> &'static str {
        match self {
            Fault::None => "none",
            Fault::Delay => "delay",
            Fault::ServerError => "5xx",
            Fault::LostResponse => "lost-response",
            Fault::NoProgress => "no-progress",
            Fault::Timeout { .. } => "timeout",
            Fault::Restart { .. } => "restart",
        }
    }

    /// Whether the server applies the request under this fault.
    fn commits(self) -> bool {
        !matches!(
            self,
            Fault::ServerError
                | Fault::NoProgress
                | Fault::Timeout { committed: false }
                | Fault::Restart { committed: false }
        )
    }

    /// Whether the runner receives a successful reply.
    fn replies(self) -> bool {
        matches!(self, Fault::None | Fault::Delay | Fault::NoProgress)
    }
}

// ---------------------------------------------------------------------------
// Server twin
// ---------------------------------------------------------------------------

/// Server-side view of one task.
#[derive(Debug)]
struct TaskRecord {
    kind: Kind,
    claims: u32,
    /// First terminal result the server accepted.
    terminal: Option<i32>,
    /// Whether the runner has received a successful reply to a terminal update.
    terminal_acknowledged: bool,
    /// Consecutive uncommitted terminal failures (for the transient cap).
    terminal_failure_streak: u32,
    /// Rows committed (`task.LogLength` is `log.len()`).
    log: Vec<LogRow>,
    log_sealed: bool,
}

/// Aggregate coverage, so a green run proves the faults actually fired.
#[derive(Debug, Default, Clone)]
struct Stats {
    faults: BTreeMap<&'static str, u64>,
    results: BTreeMap<i32, u64>,
    heartbeats: u64,
    restarts: u64,
    redeliveries: u64,
}

impl Stats {
    fn merge(&mut self, other: &Stats) {
        for (name, count) in &other.faults {
            *self.faults.entry(name).or_default() += count;
        }
        for (code, count) in &other.results {
            *self.results.entry(*code).or_default() += count;
        }
        self.heartbeats += other.heartbeats;
        self.restarts += other.restarts;
        self.redeliveries += other.redeliveries;
    }
}

#[derive(Debug, Default)]
struct Server {
    queue: VecDeque<i64>,
    tasks: BTreeMap<i64, TaskRecord>,
    ordinals: HashMap<(Call, i64), u64>,
    restarts: u32,
    /// `final.json` contents first observed per task.
    finals: HashMap<i64, String>,
    violations: Vec<String>,
    stats: Stats,
}

impl Server {
    fn violation(&mut self, message: String) {
        if self.violations.len() < 16 && !self.violations.contains(&message) {
            self.violations.push(message);
        }
    }
}

/// In-process Gitea `RunnerService` twin with seeded fault injection.
struct SemanticTwin {
    seed: u64,
    checkout_dir: PathBuf,
    server: Mutex<Server>,
    /// Signalled when an injected restart kills the runner process.
    crashed: tokio::sync::Notify,
}

fn server_error(method: &str) -> RunnerError {
    RunnerError::Protocol(format!(
        "{method}: HTTP 500 Internal Server Error: injected"
    ))
}

fn timeout_error(method: &str) -> RunnerError {
    RunnerError::Protocol(format!(
        "{method}: request failed: operation timed out (injected)"
    ))
}

impl SemanticTwin {
    fn new(seed: u64, checkout_dir: PathBuf, tasks: &[(i64, Kind)]) -> Self {
        let mut server = Server::default();
        for (id, kind) in tasks {
            server.queue.push_back(*id);
            server.tasks.insert(
                *id,
                TaskRecord {
                    kind: *kind,
                    claims: 0,
                    terminal: None,
                    terminal_acknowledged: false,
                    terminal_failure_streak: 0,
                    log: Vec::new(),
                    log_sealed: false,
                },
            );
        }
        Self {
            seed,
            checkout_dir,
            server: Mutex::new(server),
            crashed: tokio::sync::Notify::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Server> {
        self.server
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn executed(&self, id: i64) -> bool {
        self.checkout_dir.join(marker(id)).is_dir()
    }

    fn journal_root(&self) -> PathBuf {
        self.checkout_dir.join(".terraphim-journal")
    }

    /// Draw the fault for the next `call` on `task_id`, applying the restart
    /// budget and the transient cap on terminal failures.
    fn decide(&self, call: Call, task_id: i64) -> (Fault, u64) {
        let mut server = self.lock();
        let ordinal = server.ordinals.entry((call, task_id)).or_default();
        *ordinal += 1;
        let roll = draw(self.seed, &[call.code(), task_id as u64, *ordinal]);
        let mut fault = pick(roll, call.table()).unwrap_or(Fault::None);
        // A restart needs budget, and a fetch restart needs a task to claim.
        if matches!(fault, Fault::Restart { .. })
            && (server.restarts >= MAX_RESTARTS || (call == Call::Fetch && server.queue.is_empty()))
        {
            fault = Fault::None;
        }
        if call == Call::Terminal
            && !fault.commits()
            && !matches!(fault, Fault::Restart { .. })
            && let Some(record) = server.tasks.get_mut(&task_id)
        {
            if record.terminal_failure_streak >= TERMINAL_FAILURE_STREAK_CAP {
                fault = Fault::None;
            } else {
                record.terminal_failure_streak += 1;
            }
        }
        if matches!(fault, Fault::Restart { .. }) {
            server.restarts += 1;
        }
        if call == Call::Heartbeat {
            server.stats.heartbeats += 1;
        } else {
            *server.stats.faults.entry(fault.label()).or_default() += 1;
        }
        (fault, roll)
    }

    /// Kill the runner process at this await point. The harness drops the
    /// in-flight poll, so this future is never polled again.
    async fn crash<T>(&self) -> T {
        self.crashed.notify_one();
        std::future::pending().await
    }

    /// Fault behaviour before the server applies the request.
    async fn before(&self, method: &str, (fault, roll): (Fault, u64)) -> Result<()> {
        match fault {
            Fault::Delay => {
                let millis = 1 + (roll >> 32) % 50;
                tokio::time::sleep(Duration::from_millis(millis)).await;
            }
            Fault::ServerError => return Err(server_error(method)),
            Fault::Timeout { committed } => {
                tokio::time::sleep(REQUEST_TIMEOUT).await;
                if !committed {
                    return Err(timeout_error(method));
                }
            }
            Fault::Restart { committed: false } => return self.crash().await,
            _ => {}
        }
        Ok(())
    }

    /// Fault behaviour after the server applied the request.
    async fn after(&self, method: &str, fault: Fault) -> Result<()> {
        match fault {
            Fault::LostResponse => Err(server_error(method)),
            Fault::Timeout { committed: true } => Err(timeout_error(method)),
            Fault::Restart { committed: true } => self.crash().await,
            _ => Ok(()),
        }
    }

    /// The harness restarted the runner: every claimed task that never reached
    /// a terminal state is offered again, so the new process resumes it from
    /// the journal directory under the same id.
    fn on_restart(&self) {
        let mut server = self.lock();
        server.stats.restarts += 1;
        let orphaned: Vec<i64> = server
            .tasks
            .iter()
            .filter(|(id, record)| {
                record.claims > 0 && record.terminal.is_none() && !server.queue.contains(id)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in orphaned.into_iter().rev() {
            server.queue.push_front(id);
            server.stats.redeliveries += 1;
        }
    }

    fn queue_is_empty(&self) -> bool {
        self.lock().queue.is_empty()
    }

    // -- journal image ------------------------------------------------------

    /// Check the on-disk journal as a restart would find it right now.
    fn check_journal_image(&self) {
        let root = self.journal_root();
        let Ok(entries) = std::fs::read_dir(&root) else {
            return;
        };
        let mut server = self.lock();
        for entry in entries.flatten() {
            let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<i64>().ok())
            else {
                continue;
            };
            check_task_journal(&mut server, id, &entry.path());
        }
    }

    // -- semantics ------------------------------------------------------------

    fn claim(&self) -> Option<Task> {
        let mut server = self.lock();
        let id = server.queue.pop_front()?;
        let record = server.tasks.get_mut(&id)?;
        record.claims += 1;
        let kind = record.kind;
        Some(build_task(id, kind))
    }

    fn apply_terminal(&self, id: i64, code: i32, fault: Fault) {
        let executed = self.executed(id);
        let mut server = self.lock();
        let Some(record) = server.tasks.get_mut(&id) else {
            server.violation(format!("terminal UpdateTask for unknown task {id}"));
            return;
        };
        record.terminal_failure_streak = 0;
        let mut problems = Vec::new();
        match record.terminal {
            None => {
                record.terminal = Some(code);
                if code == result::SUCCESS && !executed {
                    problems.push(format!(
                        "task {id} ({:?}) reported SUCCESS but never executed",
                        record.kind
                    ));
                }
                if code == result::SUCCESS && record.kind == Kind::Fail {
                    problems.push(format!("task {id} with a failing step reported SUCCESS"));
                }
            }
            Some(previous) if record.terminal_acknowledged => problems.push(format!(
                "task {id} received a second terminal UpdateTask (result {code}) after \
                 result {previous} was acknowledged"
            )),
            // Gitea ignores updates to a finished task; a retry after a lost
            // reply is the runner's only safe move.
            Some(_) => {}
        }
        if fault.replies() {
            record.terminal_acknowledged = true;
        }
        for problem in problems {
            server.violation(problem);
        }
    }

    fn apply_nonterminal(&self, id: i64, call: Call) {
        let mut server = self.lock();
        let acknowledged = server
            .tasks
            .get(&id)
            .is_some_and(|record| record.terminal_acknowledged);
        if acknowledged {
            server.violation(format!(
                "task {id} sent a {call:?} UpdateTask after its terminal result was acknowledged"
            ));
        }
    }

    /// Gitea's `UpdateLog` arithmetic (see `src/logs.rs`), plus archive state.
    fn apply_log(&self, req: &UpdateLogRequest, fault: Fault) -> Result<i64> {
        let mut server = self.lock();
        let Some(record) = server.tasks.get_mut(&req.task_id) else {
            return Err(RunnerError::Protocol(format!(
                "UpdateLog: unknown task {}",
                req.task_id
            )));
        };
        let ack = record.log.len() as i64;
        let rows = req.rows.len() as i64;
        if rows == 0 || req.index > ack || req.index + rows <= ack {
            if req.no_more && req.index == ack && fault.commits() {
                record.log_sealed = true;
            }
            return Ok(ack);
        }
        if record.log_sealed {
            return Err(RunnerError::Protocol(
                "UpdateLog: HTTP 409 Conflict: log file has been archived".to_string(),
            ));
        }
        if !fault.commits() {
            return Ok(req.index);
        }
        record
            .log
            .extend_from_slice(&req.rows[(ack - req.index) as usize..]);
        Ok(record.log.len() as i64)
    }

    /// End-of-seed checks over the whole server state.
    fn finish(&self, converged: bool) -> (Vec<String>, Stats) {
        self.check_journal_image();
        let mut problems = Vec::new();
        let mut server = self.lock();
        if !converged {
            problems.push(format!(
                "did not converge within {MAX_POLLS} polls; queue {:?}",
                server.queue
            ));
        }
        let mut results = Vec::new();
        for (id, record) in &server.tasks {
            if record.claims == 0 {
                problems.push(format!("task {id} was never claimed"));
                continue;
            }
            match record.terminal {
                None => problems.push(format!(
                    "claimed task {id} ({:?}) never reached a terminal state",
                    record.kind
                )),
                Some(code) => results.push(code),
            }
            if !record.kind.may_execute() && self.executed(*id) {
                problems.push(format!(
                    "task {id} ({:?}) must never execute but its marker exists",
                    record.kind
                ));
            }
        }
        for code in results {
            *server.stats.results.entry(code).or_default() += 1;
        }
        for problem in problems {
            server.violation(problem);
        }
        (server.violations.clone(), server.stats.clone())
    }
}

/// Journal checks for one task directory against the server's committed log.
fn check_task_journal(server: &mut Server, id: i64, dir: &Path) {
    let Ok(text) = std::fs::read_to_string(dir.join("meta.json")) else {
        return;
    };
    let meta: JournalMeta = match serde_json::from_str(&text) {
        Ok(meta) => meta,
        Err(error) => return server.violation(format!("task {id}: corrupt meta.json: {error}")),
    };
    let rows: Vec<LogRow> = std::fs::read_to_string(dir.join("rows.ndjson"))
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let on_disk = rows.len() as i64;
    let committed = server
        .tasks
        .get(&id)
        .map(|r| r.log.clone())
        .unwrap_or_default();
    let mut problems = Vec::new();
    if meta.acked > meta.produced {
        problems.push(format!(
            "journal acked {} exceeds produced {}",
            meta.acked, meta.produced
        ));
    }
    if on_disk != meta.produced {
        problems.push(format!(
            "journal claims {} rows produced but {on_disk} are on disk",
            meta.produced
        ));
    }
    if meta.acked > committed.len() as i64 {
        problems.push(format!(
            "journal acked {} rows but the server committed only {}",
            meta.acked,
            committed.len()
        ));
    }
    if committed.len() > rows.len() {
        problems.push(format!(
            "server committed {} rows but the journal holds only {on_disk}: rows lost",
            committed.len()
        ));
    }
    if let Some(index) = committed
        .iter()
        .zip(&rows)
        .position(|(server_row, disk_row)| {
            server_row.content != disk_row.content || server_row.time != disk_row.time
        })
    {
        problems.push(format!(
            "server row {index} differs from the journal row at the same index"
        ));
    }
    if let Ok(snapshot) = std::fs::read_to_string(dir.join("final.json")) {
        match server.finals.get(&id) {
            Some(first) if *first != snapshot => {
                problems.push("final.json was rewritten".to_string());
            }
            Some(_) => {}
            None => {
                server.finals.insert(id, snapshot);
            }
        }
    }
    for problem in problems {
        server.violation(format!("task {id}: {problem}"));
    }
}

#[async_trait]
impl GiteaRunnerClient for SemanticTwin {
    async fn register(&self, _req: RegisterRequest) -> Result<RunnerInfo> {
        Err(RunnerError::Protocol(
            "Register is not part of the seeded run".into(),
        ))
    }

    async fn declare(&self, _state: &RunnerState, req: DeclareRequest) -> Result<DeclareResponse> {
        Ok(DeclareResponse {
            version: req.version,
            labels: req.labels,
        })
    }

    async fn fetch_task(
        &self,
        _state: &RunnerState,
        _tasks_version: i64,
    ) -> Result<FetchTaskResponse> {
        self.check_journal_image();
        let (fault, roll) = self.decide(Call::Fetch, 0);
        self.before("FetchTask", (fault, roll)).await?;
        let task = self.claim();
        self.after("FetchTask", fault).await?;
        Ok(FetchTaskResponse {
            task,
            tasks_version: 2,
        })
    }

    async fn update_task(
        &self,
        _state: &RunnerState,
        req: UpdateTaskRequest,
    ) -> Result<UpdateTaskResponse> {
        let id = req.state.id;
        let call = if req.state.result != result::UNSPECIFIED {
            Call::Terminal
        } else if req.state.started_at.is_some() {
            Call::Started
        } else {
            Call::Heartbeat
        };
        if call != Call::Heartbeat {
            self.check_journal_image();
        }
        let (fault, roll) = self.decide(call, id);
        self.before("UpdateTask", (fault, roll)).await?;
        if fault.commits() {
            if call == Call::Terminal {
                self.apply_terminal(id, req.state.result, fault);
            } else {
                self.apply_nonterminal(id, call);
            }
        }
        self.after("UpdateTask", fault).await?;
        Ok(UpdateTaskResponse {
            tasks_version: 2,
            sent_outputs: BTreeMap::new(),
        })
    }

    async fn update_log(
        &self,
        _state: &RunnerState,
        req: UpdateLogRequest,
    ) -> Result<UpdateLogResponse> {
        self.check_journal_image();
        let call = if req.no_more { Call::Seal } else { Call::Log };
        let (fault, roll) = self.decide(call, req.task_id);
        self.before("UpdateLog", (fault, roll)).await?;
        let ack = self.apply_log(&req, fault)?;
        self.after("UpdateLog", fault).await?;
        Ok(UpdateLogResponse { ack_index: ack })
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn runner_state() -> RunnerState {
    RunnerState {
        uuid: "uuid-seeded".into(),
        token: "tok-seeded".into(),
        name: "seeded".into(),
        version: "0.1.0".into(),
        labels: vec!["terraphim-native".into()],
        ephemeral: false,
    }
}

/// A fresh runner process: new poller, planner and worker state over the same
/// checkout (and therefore journal) directory.
fn start_runner(
    twin: &Arc<SemanticTwin>,
    scratch: &Path,
    checkout: &Path,
) -> Poller<SemanticTwin, TaxonomyPlanner> {
    let config = RunnerConfig {
        instance_url: "http://127.0.0.1:9".into(),
        active_repos: vec![ACTIVE_REPO.into()],
        poll_interval: Duration::from_millis(10),
        poll_timeout: POLL_TIMEOUT,
        http_request_timeout: REQUEST_TIMEOUT,
        heartbeat_interval: HEARTBEAT_INTERVAL,
        tool_cache_dir: scratch.join("tool-cache"),
        action_cache_dir: scratch.join("action-cache"),
        ..RunnerConfig::default()
    };
    Poller::new(
        twin.clone(),
        Arc::new(TaxonomyPlanner::default_policy(true)),
        config,
        checkout,
    )
}

/// Violations and coverage for one seed.
struct SeedOutcome {
    seed: u64,
    violations: Vec<String>,
    stats: Stats,
}

async fn drive_seed(seed: u64) -> SeedOutcome {
    let scratch = tempfile::tempdir().expect("scratch dir");
    let checkout = scratch.path().join("checkout");
    std::fs::create_dir_all(&checkout).expect("checkout dir");
    let twin = Arc::new(SemanticTwin::new(seed, checkout.clone(), &workload(seed)));
    let state = runner_state();
    let mut poller = start_runner(&twin, scratch.path(), &checkout);
    let mut converged = false;
    for _ in 0..MAX_POLLS {
        if twin.queue_is_empty() {
            converged = true;
            break;
        }
        let crashed = tokio::select! {
            biased;
            _ = twin.crashed.notified() => true,
            _ = poller.poll_once(&state, 0) => false,
        };
        if crashed {
            drop(poller);
            twin.on_restart();
            poller = start_runner(&twin, scratch.path(), &checkout);
        }
    }
    converged |= twin.queue_is_empty();
    drop(poller);
    let (violations, stats) = twin.finish(converged);
    SeedOutcome {
        seed,
        violations,
        stats,
    }
}

fn run_seed(seed: u64) -> SeedOutcome {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("paused runtime");
    runtime.block_on(drive_seed(seed))
}

/// Run `seeds` across a few OS threads; each seed owns its runtime, clock,
/// server and temporary directory, so results do not depend on the split.
fn run_seeds(seeds: Vec<u64>) -> Vec<SeedOutcome> {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 4);
    let seeds = Arc::new(Mutex::new(seeds.into_iter()));
    let handles: Vec<_> = (0..workers)
        .map(|_| {
            let seeds = seeds.clone();
            std::thread::spawn(move || {
                let mut outcomes = Vec::new();
                loop {
                    let next = seeds.lock().map(|mut it| it.next()).unwrap_or(None);
                    let Some(seed) = next else { break };
                    // A panic inside the runner is a failure of this seed,
                    // reported with its number so it replays.
                    let outcome =
                        std::panic::catch_unwind(|| run_seed(seed)).unwrap_or_else(|panic| {
                            SeedOutcome {
                                seed,
                                violations: vec![format!(
                                    "seed panicked: {}",
                                    panic
                                        .downcast_ref::<String>()
                                        .map(String::as_str)
                                        .or_else(|| panic.downcast_ref::<&str>().copied())
                                        .unwrap_or("non-string panic payload")
                                )],
                                stats: Stats::default(),
                            }
                        });
                    outcomes.push(outcome);
                }
                outcomes
            })
        })
        .collect();
    let mut outcomes: Vec<SeedOutcome> = handles
        .into_iter()
        .flat_map(|handle| handle.join().expect("seed worker panicked"))
        .collect();
    outcomes.sort_by_key(|outcome| outcome.seed);
    outcomes
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
}

#[test]
fn seeded_fault_runs_preserve_task_and_journal_invariants() {
    let replay = env_u64("RUNNER_FAULT_SEED");
    let seeds: Vec<u64> = match replay {
        Some(seed) => vec![seed],
        None => (0..env_u64("RUNNER_FAULT_SEEDS").unwrap_or(DEFAULT_SEEDS)).collect(),
    };
    let started = std::time::Instant::now();
    let outcomes = run_seeds(seeds);

    let mut totals = Stats::default();
    for outcome in &outcomes {
        totals.merge(&outcome.stats);
    }
    eprintln!(
        "seeded faults: {} seed(s) in {:?}; main-path faults {:?}; heartbeats {}; results {:?}; \
         restarts {}; redeliveries {}",
        outcomes.len(),
        started.elapsed(),
        totals.faults,
        totals.heartbeats,
        totals.results,
        totals.restarts,
        totals.redeliveries
    );

    let failing: Vec<&SeedOutcome> = outcomes
        .iter()
        .filter(|outcome| !outcome.violations.is_empty())
        .collect();
    if !failing.is_empty() {
        let mut report = format!(
            "{} of {} seed(s) violated an invariant; failing seeds: {:?}\n",
            failing.len(),
            outcomes.len(),
            failing.iter().map(|o| o.seed).collect::<Vec<_>>()
        );
        for outcome in failing.iter().take(8) {
            report.push_str(&format!(
                "\nseed {} (replay: RUNNER_FAULT_SEED={} cargo test -p terraphim_gitea_runner \
                 --test seeded_faults -- --nocapture)\n",
                outcome.seed, outcome.seed
            ));
            for violation in &outcome.violations {
                report.push_str(&format!("  - {violation}\n"));
            }
        }
        panic!("{report}");
    }

    if replay.is_none() && outcomes.len() as u64 >= DEFAULT_SEEDS {
        // A green run must have exercised what it claims to explore.
        for fault in [
            "delay",
            "5xx",
            "lost-response",
            "no-progress",
            "timeout",
            "restart",
        ] {
            assert!(
                totals.faults.get(fault).copied().unwrap_or(0) > 0,
                "fault `{fault}` never fired: {:?}",
                totals.faults
            );
        }
        for code in [result::SUCCESS, result::FAILURE, result::SKIPPED] {
            assert!(
                totals.results.get(&code).copied().unwrap_or(0) > 0,
                "no task ended with result {code}: {:?}",
                totals.results
            );
        }
        assert!(
            totals.redeliveries > 0,
            "no task was resumed after a restart"
        );
    }
}
