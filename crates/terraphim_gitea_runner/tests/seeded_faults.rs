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
//!   row that is not durable, and every row the server committed is the
//!   journal's durable row at that index, so a restart cannot lose a row;
//!   `final.json`, if present, is never rewritten;
//! * every task that runs steps (`Pass`, `Fail`) has a journal: a missing
//!   journal directory or `meta.json` is a violation, not a skipped check;
//! * a task that did not execute (no marker directory) never reports
//!   `SUCCESS`, and a workflow whose step failed never reports `SUCCESS`.
//!
//! # Crash images
//!
//! `TaskJournal` reports each fsync barrier through its `fault_injection` seam
//! (the crate's `fault-injection` feature, selected only by its own
//! dev-dependency; the seam compiles only with debug assertions, and the
//! feature without them is a compile error, so this harness runs in test
//! builds with debug assertions, such as the dev profile, and the default
//! release profile refuses it). The harness keeps the durable
//! image a power loss would leave: rows as of the last `RowsDurable` barrier,
//! `meta.json` as of the last `MetaDurable`. That image is checked at every
//! barrier, which covers the order of a row write, its `sync_all` and the
//! metadata update *inside* one synchronous append, and at every server call,
//! heartbeats included, since each is an await point at which the process
//! could die. On an injected restart the journal files are cut back to that
//! image before the new process opens them.
//!
//! Limit: restarts are injected only at await points, where no journal write
//! is in flight, so recovery is exercised from await-point images only. A
//! mid-append image (rows durable, `meta.json` not yet advanced) is checked
//! for the invariants above but no process is restarted from it.
//!
//! # UpdateLog model
//!
//! [`SemanticTwin::apply_log`] follows the terraphim/gitea fork's handler
//! (`routers/api/actions/runner/runner.go`, `UpdateLog`) step for step: trim
//! already-committed rows, refuse new rows after the archive with 409, bail
//! on an empty batch unless it is a `no_more` with `index <= ack`, and archive
//! on `no_more`.
//!
//! # Coverage
//!
//! Every variant of every call's fault table, and each [`Scenario`], must be
//! carried out at least once over the default seeds. A fault is counted where
//! its behaviour happens (an error returned, a reply lost, a crash), never
//! where it is drawn; a hung `FetchTask` counts when the poller's own timeout
//! abandons it.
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
use std::sync::atomic::{AtomicBool, Ordering};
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
use terraphim_gitea_runner::task_journal::fault_injection::{SyncBarrier, set_sync_barrier_hook};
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Call {
    Fetch,
    Started,
    Heartbeat,
    Terminal,
    Log,
    Seal,
}

impl Call {
    const ALL: [Call; 6] = [
        Call::Fetch,
        Call::Started,
        Call::Heartbeat,
        Call::Terminal,
        Call::Log,
        Call::Seal,
    ];

    fn code(self) -> u64 {
        self as u64 + 1
    }

    fn method(self) -> &'static str {
        match self {
            Call::Fetch => "FetchTask",
            Call::Started | Call::Heartbeat | Call::Terminal => "UpdateTask",
            Call::Log | Call::Seal => "UpdateLog",
        }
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
                (3, LostResponse),
                (3, Timeout { committed: false }),
                (2, Timeout { committed: true }),
                (3, Restart { committed: false }),
                (2, Restart { committed: true }),
            ],
        }
    }
}

/// One injected behaviour for one server call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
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
    /// A terminal `UpdateTask` failed transiently and has not been retried yet.
    terminal_retry_pending: bool,
    /// Rows committed (`task.LogLength` is `log.len()`).
    log: Vec<LogRow>,
    log_sealed: bool,
}

/// A combination of faults whose recovery path the run must exercise.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Scenario {
    /// A terminal `UpdateTask` failed transiently, then a retry committed it.
    TerminalRetryAfterTransient,
    /// `UpdateLog` committed new rows and the runner lost the reply.
    LogCommittedThenReplyLost,
    /// A re-sent batch overlapped rows the server held and was trimmed.
    LogResendTrimmed,
    /// The runner restarted while a redelivered task had durable journal rows.
    RestartWithDurableRows,
    /// New rows reached an already archived log and were refused with 409
    /// (runner.go:321-334). The runner never re-sends a bare finalise: after
    /// a failed seal its repair path appends an error row and seals again, so
    /// this is how the post-archive branch is reached.
    AppendRefusedAfterArchive,
}

impl Scenario {
    const ALL: [Scenario; 5] = [
        Scenario::TerminalRetryAfterTransient,
        Scenario::LogCommittedThenReplyLost,
        Scenario::LogResendTrimmed,
        Scenario::RestartWithDurableRows,
        Scenario::AppendRefusedAfterArchive,
    ];
}

/// Aggregate coverage, so a green run proves the faults actually fired.
#[derive(Debug, Default, Clone)]
struct Stats {
    /// Faults whose behaviour was actually carried out, per call and variant.
    /// Counted where the behaviour happens, never where it is drawn.
    reached: BTreeMap<(Call, Fault), u64>,
    scenarios: BTreeMap<Scenario, u64>,
    results: BTreeMap<i32, u64>,
    heartbeats: u64,
    /// Journal sync barriers observed through the `fault-injection` seam.
    barriers: u64,
    restarts: u64,
    redeliveries: u64,
}

impl Stats {
    fn reached(&mut self, call: Call, fault: Fault) {
        *self.reached.entry((call, fault)).or_default() += 1;
    }

    fn scenario(&mut self, scenario: Scenario) {
        *self.scenarios.entry(scenario).or_default() += 1;
    }

    fn merge(&mut self, other: &Stats) {
        for (key, count) in &other.reached {
            *self.reached.entry(*key).or_default() += count;
        }
        for (key, count) in &other.scenarios {
            *self.scenarios.entry(*key).or_default() += count;
        }
        for (code, count) in &other.results {
            *self.results.entry(*code).or_default() += count;
        }
        self.heartbeats += other.heartbeats;
        self.barriers += other.barriers;
        self.restarts += other.restarts;
        self.redeliveries += other.redeliveries;
    }
}

/// What a power loss would leave of one task's journal: the rows as of the
/// last `RowsDurable` barrier and `meta.json` as of the last `MetaDurable`.
#[derive(Debug, Default, Clone)]
struct DurableImage {
    rows: String,
    meta: Option<String>,
}

impl DurableImage {
    fn rows(&self) -> Vec<LogRow> {
        self.rows
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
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
    /// Durable journal image per task, maintained from sync barriers.
    durable: BTreeMap<i64, DurableImage>,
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
    /// Set from an injected crash until the harness restarts the runner, so
    /// futures dropped by the crash are not mistaken for client timeouts.
    crashing: AtomicBool,
}

/// Records a timeout as reached when the runner itself abandons the request
/// first. The poller bounds `FetchTask` by `poll_timeout`, which is shorter
/// than the modelled request timeout, so a hung fetch ends by cancellation:
/// that cancellation is the timeout behaviour, and it happens only when the
/// future is dropped mid-sleep for a reason other than a runner crash.
struct CancelledTimeout<'a> {
    twin: &'a SemanticTwin,
    call: Call,
    task_id: i64,
    fault: Fault,
    pending: bool,
}

impl Drop for CancelledTimeout<'_> {
    fn drop(&mut self) {
        if self.pending && !self.twin.crashing.load(Ordering::SeqCst) {
            self.twin.reached(self.call, self.task_id, self.fault);
        }
    }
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
                    terminal_retry_pending: false,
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
            crashing: AtomicBool::new(false),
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
        }
        (fault, roll)
    }

    /// Kill the runner process at this await point. The harness drops the
    /// in-flight poll, so this future is never polled again.
    async fn crash<T>(&self) -> T {
        self.crashing.store(true, Ordering::SeqCst);
        self.crashed.notify_one();
        std::future::pending().await
    }

    /// Record that `fault` was carried out on `call` (for `task_id`).
    fn reached(&self, call: Call, task_id: i64, fault: Fault) {
        let mut server = self.lock();
        server.stats.reached(call, fault);
        if call == Call::Terminal
            && matches!(
                fault,
                Fault::ServerError | Fault::Timeout { committed: false }
            )
            && let Some(record) = server.tasks.get_mut(&task_id)
        {
            record.terminal_retry_pending = true;
        }
    }

    /// Fault behaviour before the server applies the request.
    async fn before(&self, call: Call, task_id: i64, (fault, roll): (Fault, u64)) -> Result<()> {
        let method = call.method();
        match fault {
            Fault::Delay => {
                let millis = 1 + (roll >> 32) % 50;
                tokio::time::sleep(Duration::from_millis(millis)).await;
                self.reached(call, task_id, fault);
            }
            Fault::ServerError => {
                self.reached(call, task_id, fault);
                return Err(server_error(method));
            }
            Fault::Timeout { committed } => {
                let mut cancelled = CancelledTimeout {
                    twin: self,
                    call,
                    task_id,
                    fault,
                    pending: true,
                };
                tokio::time::sleep(REQUEST_TIMEOUT).await;
                cancelled.pending = false;
                if !committed {
                    self.reached(call, task_id, fault);
                    return Err(timeout_error(method));
                }
            }
            Fault::Restart { committed: false } => {
                self.reached(call, task_id, fault);
                return self.crash().await;
            }
            _ => {}
        }
        Ok(())
    }

    /// Fault behaviour after the server applied the request.
    async fn after(&self, call: Call, task_id: i64, fault: Fault) -> Result<()> {
        let method = call.method();
        match fault {
            Fault::LostResponse => {
                self.reached(call, task_id, fault);
                Err(server_error(method))
            }
            Fault::Timeout { committed: true } => {
                self.reached(call, task_id, fault);
                Err(timeout_error(method))
            }
            Fault::Restart { committed: true } => {
                self.reached(call, task_id, fault);
                self.crash().await
            }
            _ => Ok(()),
        }
    }

    /// The harness restarted the runner. The journal is first cut back to its
    /// durable image, as a power loss would leave it, so the new process
    /// recovers from what was fsynced rather than from the page cache. Every
    /// claimed task that never reached a terminal state is then offered again,
    /// so the new process resumes it from the journal under the same id.
    fn on_restart(&self) {
        self.crashing.store(false, Ordering::SeqCst);
        let mut server = self.lock();
        server.stats.restarts += 1;
        let root = self.journal_root();
        for (id, image) in &server.durable {
            let dir = root.join(id.to_string());
            // The journal files are private (0600) but owned by this process.
            std::fs::write(dir.join("rows.ndjson"), &image.rows).expect("restore durable rows");
            if let Some(meta) = &image.meta {
                std::fs::write(dir.join("meta.json"), meta).expect("restore durable meta");
            }
            let _ = std::fs::remove_file(dir.join("meta.json.tmp"));
        }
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
            if server
                .durable
                .get(&id)
                .is_some_and(|image| !image.rows().is_empty())
            {
                server.stats.scenario(Scenario::RestartWithDurableRows);
            }
        }
    }

    /// A journal sync barrier completed: fold it into the durable image and
    /// check that image, since the process could lose power right here.
    fn on_barrier(&self, barrier: SyncBarrier, dir: &Path) {
        let Some(id) = dir
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.parse::<i64>().ok())
        else {
            return;
        };
        let mut server = self.lock();
        server.stats.barriers += 1;
        let image = server.durable.entry(id).or_default();
        match barrier {
            SyncBarrier::RowsDurable => {
                image.rows = std::fs::read_to_string(dir.join("rows.ndjson")).unwrap_or_default();
            }
            SyncBarrier::MetaDurable => {
                image.meta = std::fs::read_to_string(dir.join("meta.json")).ok();
            }
        }
        let image = image.clone();
        check_task_image(&mut server, id, &image, false);
    }

    fn queue_is_empty(&self) -> bool {
        self.lock().queue.is_empty()
    }

    // -- journal image ------------------------------------------------------

    /// Check every task's durable journal image as a restart would find it
    /// right now. Server calls are the runner's await points, so this runs at
    /// each of them, heartbeats included, as well as at every sync barrier.
    fn check_journal_image(&self) {
        let mut server = self.lock();
        let images: Vec<(i64, DurableImage)> = server
            .durable
            .iter()
            .map(|(id, image)| (*id, image.clone()))
            .collect();
        for (id, image) in images {
            check_task_image(&mut server, id, &image, true);
        }
    }

    /// A task that runs steps journals them: its journal directory, a live
    /// `meta.json` and a durable `meta.json` image must all exist, and the
    /// live metadata must be the last durable write. A missing journal is a
    /// violation, never a skipped check.
    fn require_journal(&self, server: &mut Server, id: i64, when: &str) {
        let live =
            std::fs::read_to_string(self.journal_root().join(id.to_string()).join("meta.json"));
        let durable = server.durable.get(&id).and_then(|image| image.meta.clone());
        let problem = match (live, durable) {
            (Err(error), _) => Some(format!("no journal meta.json {when}: {error}")),
            (Ok(_), None) => Some(format!(
                "journal meta.json exists {when} but no MetaDurable barrier was observed"
            )),
            (Ok(live), Some(durable)) if live != durable => Some(format!(
                "journal meta.json {when} differs from the last durable write"
            )),
            _ => None,
        };
        if let Some(problem) = problem {
            server.violation(format!("task {id}: {problem}"));
        }
        if let Ok(snapshot) =
            std::fs::read_to_string(self.journal_root().join(id.to_string()).join("final.json"))
        {
            match server.finals.get(&id) {
                Some(first) if *first != snapshot => {
                    server.violation(format!("task {id}: final.json was rewritten"));
                }
                Some(_) => {}
                None => {
                    server.finals.insert(id, snapshot);
                }
            }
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
        let retried = std::mem::take(&mut record.terminal_retry_pending);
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
        if retried {
            server.stats.scenario(Scenario::TerminalRetryAfterTransient);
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

    /// The fork's `UpdateLog` handler, step for step: terraphim/gitea
    /// `routers/api/actions/runner/runner.go` lines 299-379 at a81656e32.
    ///
    /// Returns the ack and the number of rows this request newly committed.
    fn apply_log(&self, call: Call, req: &UpdateLogRequest, fault: Fault) -> Result<(i64, usize)> {
        let mut server = self.lock();
        let Some(record) = server.tasks.get_mut(&req.task_id) else {
            return Err(RunnerError::Protocol(format!(
                "UpdateLog: unknown task {}",
                req.task_id
            )));
        };
        // runner.go:313 `ack := task.LogLength`.
        let ack = record.log.len() as i64;
        // runner.go:315-319: trim the rows the server already holds.
        let offered = req.rows.len() as i64;
        let rows: &[LogRow] = if req.index <= ack && req.index + offered > ack {
            &req.rows[(ack - req.index) as usize..]
        } else {
            &[]
        };
        // runner.go:321-337: after the archive, new rows are refused with
        // AlreadyExists and anything else (a re-sent finalise, a duplicate
        // batch) is acknowledged idempotently.
        if record.log_sealed {
            if !rows.is_empty() {
                server.stats.scenario(Scenario::AppendRefusedAfterArchive);
                return Err(RunnerError::Protocol(
                    "UpdateLog: HTTP 409 Conflict: log file has been archived".to_string(),
                ));
            }
            return Ok((ack, 0));
        }
        // runner.go:339-345: bail unless there are new rows, or a `no_more`
        // that does not outrun the server.
        if rows.is_empty() && (!req.no_more || req.index > ack) {
            return Ok((ack, 0));
        }
        // Injected dedup bail: answer "no progress" without committing.
        if fault == Fault::NoProgress {
            server.stats.reached(call, fault);
            return Ok((req.index, 0));
        }
        // runner.go:347-360: commit the new rows; runner.go:362-369: archive
        // on `no_more`, with or without rows.
        let appended = rows.len();
        record.log.extend_from_slice(rows);
        if req.no_more {
            record.log_sealed = true;
        }
        let committed = record.log.len() as i64;
        if call == Call::Log && req.index < ack {
            server.stats.scenario(Scenario::LogResendTrimmed);
        }
        Ok((committed, appended))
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
        let mut journalled = Vec::new();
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
            if record.kind.may_execute() {
                journalled.push(*id);
            }
        }
        for id in journalled {
            self.require_journal(&mut server, id, "at the end of the run");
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

/// Crash-image checks for one task's durable journal against the server's
/// committed log.
///
/// Between a `RowsDurable` and the `MetaDurable` that follows it the durable
/// rows may run ahead of `produced`, so sync barriers only require
/// `produced <= rows`. At an await point no journal write is in flight and
/// the two must be equal.
fn check_task_image(server: &mut Server, id: i64, image: &DurableImage, at_await: bool) {
    let Some(text) = &image.meta else {
        // Rows durable before any metadata: `TaskJournal::open` writes
        // `meta.json` first, so this cannot happen in a correct journal.
        if !image.rows.is_empty() {
            server.violation(format!(
                "task {id}: durable rows exist without a durable meta.json"
            ));
        }
        return;
    };
    let meta: JournalMeta = match serde_json::from_str(text) {
        Ok(meta) => meta,
        Err(error) => return server.violation(format!("task {id}: corrupt meta.json: {error}")),
    };
    let rows = image.rows();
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
    if on_disk < meta.produced || (at_await && on_disk != meta.produced) {
        problems.push(format!(
            "durable meta.json claims {} rows produced but {on_disk} rows are durable",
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
            "server committed {} rows but only {on_disk} are durable in the journal: rows lost",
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
            "server row {index} differs from the durable journal row at the same index"
        ));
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
        self.before(Call::Fetch, 0, (fault, roll)).await?;
        let task = self.claim();
        self.after(Call::Fetch, 0, fault).await?;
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
        // Heartbeats are await points too: the image is checked at every call.
        self.check_journal_image();
        if call == Call::Terminal {
            let mut server = self.lock();
            if server
                .tasks
                .get(&id)
                .is_some_and(|record| record.kind.may_execute())
            {
                self.require_journal(&mut server, id, "at its terminal UpdateTask");
            }
        }
        let (fault, roll) = self.decide(call, id);
        self.before(call, id, (fault, roll)).await?;
        if fault.commits() {
            if call == Call::Terminal {
                self.apply_terminal(id, req.state.result, fault);
            } else {
                self.apply_nonterminal(id, call);
            }
        }
        self.after(call, id, fault).await?;
        Ok(UpdateTaskResponse {
            tasks_version: 2,
            sent_outputs: BTreeMap::new(),
            state: None,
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
        self.before(call, req.task_id, (fault, roll)).await?;
        let (ack, appended) = self.apply_log(call, &req, fault)?;
        if call == Call::Log && appended > 0 && fault == Fault::LostResponse {
            self.lock()
                .stats
                .scenario(Scenario::LogCommittedThenReplyLost);
        }
        self.after(call, req.task_id, fault).await?;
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
    // The journal runs on this thread (a current-thread runtime), so the
    // per-thread barrier hook sees every write of this seed and no other.
    let observer = twin.clone();
    set_sync_barrier_hook(Some(Box::new(move |barrier, dir| {
        observer.on_barrier(barrier, dir);
    })));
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
    set_sync_barrier_hook(None);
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
                    let outcome = std::panic::catch_unwind(|| run_seed(seed));
                    // A panicking seed must not leave its hook on this thread.
                    set_sync_barrier_hook(None);
                    let outcome = outcome.unwrap_or_else(|panic| SeedOutcome {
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
        "seeded faults: {} seed(s) in {:?}; heartbeats {}; journal barriers {}; results {:?}; \
         restarts {}; redeliveries {}\nscenarios {:?}\nfaults reached {:?}",
        outcomes.len(),
        started.elapsed(),
        totals.heartbeats,
        totals.barriers,
        totals.results,
        totals.restarts,
        totals.redeliveries,
        totals.scenarios,
        totals.reached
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
        // A green run must have exercised what it claims to explore: every
        // fault variant of every call's table was carried out at least once,
        // counted where it happened rather than where it was drawn.
        let missing: Vec<(Call, Fault)> = Call::ALL
            .iter()
            .flat_map(|call| call.table().iter().map(move |(_, fault)| (*call, *fault)))
            .filter(|key| totals.reached.get(key).copied().unwrap_or(0) == 0)
            .collect();
        assert!(
            missing.is_empty(),
            "fault variants never reached: {missing:?}; reached {:?}",
            totals.reached
        );
        for scenario in Scenario::ALL {
            assert!(
                totals.scenarios.get(&scenario).copied().unwrap_or(0) > 0,
                "scenario {scenario:?} never occurred: {:?}",
                totals.scenarios
            );
        }
        assert!(
            totals.barriers > 0,
            "no journal sync barrier was observed; the fault-injection seam is not wired"
        );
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
