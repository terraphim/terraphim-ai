//! Gitea REST issue tracker client.
//!
//! Fetches issues from a Gitea instance using the REST API, normalising
//! them to the common [`Issue`](super::Issue) model.

use super::{BlockerRef, Issue, IssueTracker};
use crate::config::ServiceConfig;
use crate::error::{Result, SymphonyError};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

/// First backoff applied after a `/robot/ready` 503, in milliseconds.
///
/// Gitea's `READY_FAIL_CLOSED` setting makes `/robot/ready` answer 503 while a
/// lookup fails (terraphim/gitea#128). That is a transient condition on the
/// server side, so the tracker keeps the previous PageRank view and retries
/// after a delay rather than treating the response as "no work".
const ROBOT_READY_BACKOFF_INITIAL_MS: u64 = 5_000;

/// Upper bound for the `/robot/ready` 503 backoff, in milliseconds.
const ROBOT_READY_BACKOFF_MAX_MS: u64 = 300_000;

/// A ready issue as retained from the last successful `/robot/ready` response.
///
/// Keeping the full item (rather than only the PageRank score) lets the tracker
/// rebuild the candidate set the Robot API last reported as ready. `index` is
/// the repository issue number, which is what the human identifier is built
/// from; `id` is Gitea's internal issue ID and is the key the ready response
/// and the issue list share, so it is also what
/// [`GiteaTracker::apply_ready_allow_list`] matches on.
#[derive(Debug, Clone, PartialEq)]
struct CachedReadyIssue {
    /// Gitea internal issue ID.
    id: i64,
    /// Repository issue number (`owner/repo#index`).
    index: i64,
    /// Issue title.
    title: String,
    /// Priority (lower is higher priority).
    priority: i32,
    /// PageRank score.
    page_rank: f64,
}

/// The last successful `/robot/ready` view, retained across poll ticks.
///
/// Retaining the ready set keeps dispatch stable and, more importantly, lets a
/// fail-closed 503 serve the previously ready candidates rather than the
/// unfiltered open issue list.
#[derive(Debug, Clone, Default)]
struct RobotReadyCache {
    /// Ready issues from the most recent successful response.
    issues: Vec<CachedReadyIssue>,
    /// Whether a successful response has been seen.
    populated: bool,
}

/// Gitea REST API client.
pub struct GiteaTracker {
    client: Client,
    base_url: String,
    token: String,
    owner: String,
    repo: String,
    active_states: Vec<String>,
    terminal_states: Vec<String>,
    use_robot_api: bool,
    /// Consecutive `/robot/ready` 503 count and the earliest time to retry.
    robot_ready_backoff: Mutex<RobotReadyBackoff>,
    /// Last successful PageRank view, kept while the Robot API fails closed.
    robot_ready_cache: Mutex<RobotReadyCache>,
}

/// Backoff bookkeeping for the Robot `/ready` endpoint.
#[derive(Debug, Clone, Copy, Default)]
struct RobotReadyBackoff {
    /// Consecutive 503 responses.
    consecutive_failures: u32,
    /// When the next request may be attempted (`None` means now).
    retry_after: Option<Instant>,
}

// --- Gitea Robot API response types ---

/// Error `kind` used when `/robot/ready` is failing closed (503) and the
/// tracker has no previous ready candidate set to serve.
///
/// Callers must treat this as "retry later": the underlying tracker condition
/// is transient and dispatch must be skipped for the tick. Falling back to the
/// unfiltered open issue list would violate the fail-closed contract of
/// `ready`, which excludes claimed, decision, blocked and deferred work.
pub(crate) const GITEA_ROBOT_READY_RETRY_LATER_KIND: &str = "gitea-robot-ready-retry-later";

/// A single issue from the Robot `/ready` endpoint.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct RobotReadyIssue {
    id: i64,
    index: i64,
    title: String,
    page_rank: f64,
    priority: i32,
    is_blocked: bool,
    blocker_count: i32,
}

/// Response from `GET /api/v1/robot/ready`.
#[derive(Debug, Deserialize)]
struct RobotReadyResponse {
    #[allow(dead_code)]
    repo_id: i64,
    #[allow(dead_code)]
    repo_name: String,
    #[allow(dead_code)]
    total_count: i32,
    ready_issues: Vec<RobotReadyIssue>,
}

/// Gitea API issue response.
#[derive(Debug, Deserialize)]
struct GiteaIssue {
    id: u64,
    number: u64,
    title: String,
    body: Option<String>,
    state: String,
    html_url: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
    labels: Option<Vec<GiteaLabel>>,
    #[serde(default)]
    ref_field: Option<String>,
}

/// Gitea label.
#[derive(Debug, Deserialize)]
struct GiteaLabel {
    name: String,
}

impl GiteaTracker {
    /// Create a new Gitea tracker from the service configuration.
    pub fn from_config(config: &ServiceConfig) -> Result<Self> {
        let token = config
            .tracker_api_key()
            .or_else(|| std::env::var("GITEA_TOKEN").ok().filter(|v| !v.is_empty()))
            .ok_or_else(|| SymphonyError::AuthenticationMissing {
                service: "gitea".into(),
            })?;

        let owner =
            config
                .tracker_gitea_owner()
                .ok_or_else(|| SymphonyError::ValidationFailed {
                    checks: vec!["tracker.owner is required for gitea".into()],
                })?;

        let repo = config
            .tracker_gitea_repo()
            .ok_or_else(|| SymphonyError::ValidationFailed {
                checks: vec!["tracker.repo is required for gitea".into()],
            })?;

        let base_url = config.tracker_endpoint();

        Ok(Self {
            client: Client::new(),
            base_url,
            token,
            owner,
            repo,
            active_states: config.active_states(),
            terminal_states: config.terminal_states(),
            use_robot_api: config.tracker_use_robot_api(),
            robot_ready_backoff: Mutex::new(RobotReadyBackoff::default()),
            robot_ready_cache: Mutex::new(RobotReadyCache::default()),
        })
    }

    /// Build the full API URL for an issues endpoint.
    fn issues_url(&self) -> String {
        format!(
            "{}/api/v1/repos/{}/{}/issues",
            self.base_url.trim_end_matches('/'),
            self.owner,
            self.repo
        )
    }

    /// Convert a Gitea API issue to the common Issue model.
    fn normalise_issue(&self, gitea: &GiteaIssue) -> Issue {
        let identifier = format!("{}/{}#{}", self.owner, self.repo, gitea.number);

        let labels: Vec<String> = gitea
            .labels
            .as_ref()
            .map(|ls| ls.iter().map(|l| l.name.to_lowercase()).collect())
            .unwrap_or_default();

        // Derive state from labels if present, otherwise use Gitea's open/closed
        let state = self.derive_state(&labels, &gitea.state);

        // Extract priority from labels (e.g. "priority/P1-high" -> 1)
        let priority = self.extract_priority(&labels);

        let created_at = gitea
            .created_at
            .as_deref()
            .and_then(|s| s.parse::<DateTime<Utc>>().ok());
        let updated_at = gitea
            .updated_at
            .as_deref()
            .and_then(|s| s.parse::<DateTime<Utc>>().ok());

        Issue {
            id: gitea.id.to_string(),
            identifier,
            title: gitea.title.clone(),
            description: gitea.body.clone(),
            priority,
            state,
            branch_name: gitea.ref_field.clone(),
            url: gitea.html_url.clone(),
            labels,
            blocked_by: vec![], // Gitea dependencies fetched separately if needed
            pagerank_score: None, // Populated from Robot API if available
            created_at,
            updated_at,
        }
    }

    /// Derive the issue state from labels or Gitea status.
    ///
    /// Looks for labels matching configured active/terminal states (case-insensitive).
    /// Falls back to mapping Gitea's "open"/"closed" to the first active/terminal state.
    fn derive_state(&self, labels: &[String], gitea_state: &str) -> String {
        // Check labels for known state names
        for label in labels {
            // Strip prefix patterns like "status/" or "state/"
            let cleaned = label
                .strip_prefix("status/")
                .or_else(|| label.strip_prefix("state/"))
                .unwrap_or(label);

            for active in &self.active_states {
                if active.eq_ignore_ascii_case(cleaned) {
                    return active.clone();
                }
            }
            for terminal in &self.terminal_states {
                if terminal.eq_ignore_ascii_case(cleaned) {
                    return terminal.clone();
                }
            }
        }

        // Fall back to Gitea's open/closed mapping
        match gitea_state {
            "open" => self
                .active_states
                .first()
                .cloned()
                .unwrap_or_else(|| "Todo".into()),
            "closed" => self
                .terminal_states
                .first()
                .cloned()
                .unwrap_or_else(|| "Done".into()),
            other => other.to_string(),
        }
    }

    /// Extract priority from labels (e.g. "priority/p1-high" -> 1).
    fn extract_priority(&self, labels: &[String]) -> Option<i32> {
        for label in labels {
            let cleaned = label.strip_prefix("priority/").unwrap_or(label);

            // Match patterns like "p1", "p2", "p1-high"
            if let Some(rest) = cleaned.strip_prefix("p") {
                if let Some(digit) = rest.chars().next() {
                    if let Some(n) = digit.to_digit(10) {
                        return Some(n as i32);
                    }
                }
            }
        }
        None
    }

    /// Fetch dependencies (blockers) for a specific issue from the Gitea API.
    ///
    /// Calls `GET /api/v1/repos/{owner}/{repo}/issues/{number}/dependencies`
    /// and returns a list of `BlockerRef` entries representing issues that
    /// block the given issue.
    async fn fetch_dependencies(&self, issue_number: u64) -> Result<Vec<BlockerRef>> {
        let url = format!(
            "{}/api/v1/repos/{}/{}/issues/{}/dependencies",
            self.base_url.trim_end_matches('/'),
            self.owner,
            self.repo,
            issue_number
        );

        let resp = self
            .client
            .get(&url)
            .header("Authorization", format!("token {}", self.token))
            .send()
            .await
            .map_err(|e| SymphonyError::Tracker {
                kind: "gitea".into(),
                message: format!("dependency fetch failed for issue #{issue_number}: {e}"),
            })?;

        let status = resp.status();
        if !status.is_success() {
            // Non-fatal: log warning and return empty deps rather than failing
            // the entire poll tick. The issue will be dispatched without
            // dependency enforcement, which is the previous behaviour.
            let text = resp.text().await.unwrap_or_default();
            warn!(
                issue_number,
                status = %status,
                "failed to fetch dependencies, proceeding without: {text}"
            );
            return Ok(vec![]);
        }

        let deps: Vec<GiteaIssue> = resp.json().await.map_err(|e| SymphonyError::Tracker {
            kind: "gitea".into(),
            message: format!("dependency parse error for issue #{issue_number}: {e}"),
        })?;

        let blockers: Vec<BlockerRef> = deps
            .iter()
            .map(|dep| {
                let dep_identifier = format!("{}/{}#{}", self.owner, self.repo, dep.number);
                let dep_labels: Vec<String> = dep
                    .labels
                    .as_ref()
                    .map(|ls| ls.iter().map(|l| l.name.to_lowercase()).collect())
                    .unwrap_or_default();
                let dep_state = self.derive_state(&dep_labels, &dep.state);

                BlockerRef {
                    id: Some(dep.id.to_string()),
                    identifier: Some(dep_identifier),
                    state: Some(dep_state),
                }
            })
            .collect();

        debug!(
            issue_number,
            blocker_count = blockers.len(),
            "fetched dependencies from Gitea"
        );
        Ok(blockers)
    }

    /// Fetch the fail-closed ready set from the Gitea Robot `/ready` endpoint.
    ///
    /// Gitea answers 503 while `READY_FAIL_CLOSED` is on and a lookup fails
    /// (terraphim/gitea#128). That is treated as a transient server condition:
    /// the typed "retry later" error is returned and the request is retried
    /// after a backoff, so the caller never reads a 503 as "no work". A success
    /// refreshes the retained ready set, which both scores the candidates and
    /// decides which of them may be dispatched. Errors that mean the endpoint
    /// itself is unusable (4xx, unparseable body, transport failure) are
    /// reported to the caller so it can degrade with a log.
    async fn fetch_ready_issues(&self) -> Result<RobotReadyResponse> {
        let url = format!(
            "{}/api/v1/robot/ready?owner={}&repo={}",
            self.base_url.trim_end_matches('/'),
            self.owner,
            self.repo
        );

        // Decide whether this call may go out. The lock is released before the
        // request so no `MutexGuard` is held across an await point.
        let (consecutive_failures, wait_ms) = {
            let backoff = self
                .robot_ready_backoff
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match backoff.retry_after {
                Some(retry_after) if Instant::now() < retry_after => {
                    let wait_ms = retry_after.duration_since(Instant::now()).as_millis() as u64;
                    (backoff.consecutive_failures, Some(wait_ms))
                }
                _ => (backoff.consecutive_failures, None),
            }
        };

        if let Some(wait_ms) = wait_ms {
            debug!(
                consecutive_failures,
                wait_ms, "Robot API /ready in backoff after 503, keeping previous state"
            );
            return Err(robot_ready_fail_closed_error(wait_ms));
        }

        let resp = self
            .client
            .get(&url)
            .header("Authorization", format!("token {}", self.token))
            .send()
            .await
            .map_err(|e| SymphonyError::Tracker {
                kind: "gitea-robot".into(),
                message: format!("Robot API /ready request failed: {e}"),
            })?;

        let status = resp.status();

        if status == StatusCode::SERVICE_UNAVAILABLE {
            let retry_after_header = retry_after_secs(&resp);
            let text = resp.text().await.unwrap_or_default();

            // The classification is pure: the delay comes from the Retry-After
            // header when Gitea sends one and from the exponential backoff
            // otherwise, and no body can turn a fail-closed answer into a
            // usable one.
            let RobotReadyOutcome::FailClosed { retry_after_ms } = classify_robot_ready_response(
                status.as_u16(),
                retry_after_header,
                consecutive_failures,
                &text,
            ) else {
                unreachable!("a 503 is always classified as fail closed");
            };
            let failures = consecutive_failures.saturating_add(1);

            {
                let mut backoff = self
                    .robot_ready_backoff
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                backoff.consecutive_failures = failures;
                backoff.retry_after = Some(Instant::now() + Duration::from_millis(retry_after_ms));
            }

            warn!(
                status = %status,
                consecutive_failures = failures,
                retry_in_ms = retry_after_ms,
                body = %text.trim(),
                "Robot API /ready answered 503 (fail closed); treating as retry later and keeping previous state"
            );

            // Always report "retry later": the caller decides whether to serve
            // the retained ready view or skip the tick. Masking the condition
            // as `Ok` here would let a caller merge it into the unfiltered
            // issue list, which is exactly what fail-closed must prevent.
            return Err(robot_ready_fail_closed_error(retry_after_ms));
        }

        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let RobotReadyOutcome::Unusable { status: code } =
                classify_robot_ready_response(status.as_u16(), None, consecutive_failures, &text)
            else {
                unreachable!("a non-2xx, non-503 status is always unusable");
            };
            return Err(SymphonyError::Tracker {
                kind: "gitea-robot".into(),
                message: format!("Robot API /ready HTTP {code}: {text}"),
            });
        }

        let ready: RobotReadyResponse = resp.json().await.map_err(|e| SymphonyError::Tracker {
            kind: "gitea-robot".into(),
            message: format!("Robot API /ready parse error: {e}"),
        })?;

        // A usable response clears the backoff and refreshes the cache.
        if consecutive_failures > 0 {
            debug!(consecutive_failures, "Robot API /ready recovered after 503");
        }
        {
            let mut backoff = self
                .robot_ready_backoff
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            backoff.consecutive_failures = 0;
            backoff.retry_after = None;
        }
        {
            let mut cache = self
                .robot_ready_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cache.issues = cached_ready_issues(&ready);
            cache.populated = true;
        }

        Ok(ready)
    }

    /// Whether a previous `/robot/ready` response has been retained.
    ///
    /// A populated cache with an empty issue list is still usable: it means the
    /// Robot API last reported "nothing ready", which is a valid answer to
    /// serve while the endpoint fails closed.
    fn has_cached_ready_view(&self) -> bool {
        self.robot_ready_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .populated
    }

    /// Render the cached ready view as candidate issues.
    ///
    /// Used when `/robot/ready` is failing closed and the ordinary issue list
    /// cannot be read. Every cached item corresponds to an issue that the Robot
    /// API reported as ready, so the result is the last known work set rather
    /// than an empty one. The identifier is built from the cached repository
    /// issue number (`index`); Gitea's internal `id` is used only for the
    /// internal `Issue::id`. Returned issues carry no dependencies and are
    /// refreshed by full pagination once Gitea recovers.
    fn ready_issues_from_cache(&self) -> Vec<Issue> {
        let cache = self
            .robot_ready_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if !cache.populated {
            return Vec::new();
        }

        let mut cached_issues = cache.issues.clone();
        cached_issues.sort_by_key(|cached| cached.id);

        let state = self
            .active_states
            .first()
            .cloned()
            .unwrap_or_else(|| "Todo".into());

        let issues: Vec<Issue> = cached_issues
            .into_iter()
            .map(|cached| Issue {
                id: cached.id.to_string(),
                identifier: format!("{}/{}#{}", self.owner, self.repo, cached.index),
                title: cached.title,
                description: None,
                priority: Some(cached.priority),
                state: state.clone(),
                branch_name: None,
                url: None,
                labels: vec![],
                blocked_by: vec![],
                pagerank_score: Some(cached.page_rank),
                created_at: None,
                updated_at: None,
            })
            .collect();

        debug!(
            count = issues.len(),
            "Robot API /ready in backoff; serving candidate issues from cached ready view"
        );
        issues
    }

    /// Keep only issues the Robot API reported as ready, and carry its scores.
    ///
    /// A successful `/robot/ready` response is the fail-closed readiness
    /// authority, not just PageRank metadata (terraphim/gitea#128). It excludes
    /// claimed work, decision and gate threads, blocked work and deferred work,
    /// so an active issue absent from `ready.ready_issues` must not be
    /// dispatched: the server deliberately withheld it. Matching is by Gitea
    /// internal issue ID, which the ready response and the issue list share.
    /// Issues without a matching score keep `pagerank_score = None`.
    fn apply_ready_allow_list(
        issues: &mut Vec<Issue>,
        ready: &RobotReadyResponse,
    ) -> ReadyAllowList {
        let scores: HashMap<String, f64> = ready
            .ready_issues
            .iter()
            .map(|ri| (ri.id.to_string(), ri.page_rank))
            .collect();

        let listed = issues.len();
        issues.retain(|issue| scores.contains_key(issue.id.as_str()));
        let withheld = listed - issues.len();
        for issue in issues.iter_mut() {
            if let Some(&score) = scores.get(issue.id.as_str()) {
                issue.pagerank_score = Some(score);
            }
        }

        let outcome = ReadyAllowList {
            listed,
            listed_ready: issues.len(),
            withheld,
            ready_count: ready.ready_issues.len(),
        };
        debug!(
            listed = outcome.listed,
            listed_ready = outcome.listed_ready,
            withheld = outcome.withheld,
            robot_count = outcome.ready_count,
            "applied the Robot API ready set as the dispatch allow-list"
        );
        outcome
    }

    /// Fetch open issues from the Gitea REST issue list, with dependencies.
    ///
    /// Returns `Err` when the issue list itself cannot be read, including a
    /// fail-closed 503. The caller decides whether a cached ready set may stand
    /// in for the list.
    async fn fetch_open_issues_from_api(&self) -> Result<Vec<Issue>> {
        let url = self.issues_url();

        let mut all_issues = Vec::new();
        let mut page = 1u32;

        loop {
            let resp = self
                .client
                .get(&url)
                .header("Authorization", format!("token {}", self.token))
                .query(&[
                    ("state", "open"),
                    ("type", "issues"),
                    ("limit", "50"),
                    ("page", &page.to_string()),
                ])
                .send()
                .await
                .map_err(|e| SymphonyError::Tracker {
                    kind: "gitea".into(),
                    message: format!("request failed: {e}"),
                })?;

            let status = resp.status();
            if !status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                return Err(SymphonyError::Tracker {
                    kind: "gitea".into(),
                    message: format!("HTTP {status}: {text}"),
                });
            }

            let issues: Vec<GiteaIssue> =
                resp.json().await.map_err(|e| SymphonyError::Tracker {
                    kind: "gitea".into(),
                    message: format!("response parse error: {e}"),
                })?;

            if issues.is_empty() {
                break;
            }

            for gi in &issues {
                let issue = self.normalise_issue(gi);
                // Only include issues in active states
                let is_active = self
                    .active_states
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(&issue.state));
                if is_active {
                    all_issues.push((gi.number, issue));
                }
            }

            // Gitea returns fewer than limit when at the last page
            if issues.len() < 50 {
                break;
            }
            page += 1;
        }

        // Fetch dependencies for each issue (one API call per issue).
        // This is acceptable for small-to-medium projects. For large
        // projects, consider batch dependency fetching.
        let mut issues = Vec::with_capacity(all_issues.len());
        for (number, mut issue) in all_issues {
            match self.fetch_dependencies(number).await {
                Ok(deps) => issue.blocked_by = deps,
                Err(e) => {
                    warn!(
                        issue_number = number,
                        "dependency fetch failed, proceeding without: {e}"
                    );
                    // Leave blocked_by as empty vec (previous behaviour)
                }
            }
            issues.push(issue);
        }

        Ok(issues)
    }
}

/// True when the error marks a fail-closed `/robot/ready` condition.
fn is_robot_ready_fail_closed(error: &SymphonyError) -> bool {
    matches!(
        error,
        SymphonyError::Tracker { kind, .. } if kind == GITEA_ROBOT_READY_RETRY_LATER_KIND
    )
}

/// How a `/robot/ready` response should be handled.
///
/// Classified from the already-decoded status, `Retry-After` header and body so
/// the decision itself is a pure function; [`GiteaTracker::fetch_ready_issues`]
/// only performs the I/O around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RobotReadyOutcome {
    /// A usable answer: the caller may read the ready set. A `Retry-After`
    /// header on a success is ignored.
    Use,
    /// Gitea is failing closed. The previous ready view stays authoritative and
    /// the endpoint is retried after `retry_after_ms`.
    FailClosed { retry_after_ms: u64 },
    /// The endpoint itself is unusable (a non-503 error status). The caller may
    /// degrade to the ordinary issue list with a log.
    Unusable { status: u16 },
}

/// The `Retry-After` delay a 503 asks for, in milliseconds.
///
/// Gitea sends whole seconds; a missing or non-numeric value falls back to the
/// computed exponential backoff for the failure count.
fn robot_ready_retry_after_ms(retry_after_secs: Option<u64>, consecutive_failures: u32) -> u64 {
    match retry_after_secs {
        Some(secs) => secs.saturating_mul(1_000),
        None => robot_ready_backoff_ms(consecutive_failures),
    }
}

/// Read `Retry-After` from a response as whole seconds.
///
/// Returns `None` when the header is absent, not UTF-8 or not an integer, which
/// makes the caller fall back to the exponential backoff.
fn retry_after_secs(resp: &reqwest::Response) -> Option<u64> {
    resp.headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
}

/// Classify a decoded `/robot/ready` response.
///
/// `Retry-After` takes precedence over the computed backoff. The body is
/// accepted so a caller can classify before it has spent the body on logging;
/// the verdict depends only on the status, so a fail-closed response is never
/// treated as usable whatever it carries.
fn classify_robot_ready_response(
    status: u16,
    retry_after_secs: Option<u64>,
    consecutive_failures: u32,
    _body: &str,
) -> RobotReadyOutcome {
    if status == StatusCode::SERVICE_UNAVAILABLE.as_u16() {
        let failures = consecutive_failures.saturating_add(1);
        return RobotReadyOutcome::FailClosed {
            retry_after_ms: robot_ready_retry_after_ms(retry_after_secs, failures),
        };
    }
    if (200..300).contains(&status) {
        RobotReadyOutcome::Use
    } else {
        RobotReadyOutcome::Unusable { status }
    }
}

/// Outcome of applying the ready set as the dispatch allow-list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReadyAllowList {
    /// Issues the ordinary list offered before filtering.
    listed: usize,
    /// Issues retained because the Robot API reported them ready.
    listed_ready: usize,
    /// Issues withheld by the Robot API and therefore dropped.
    withheld: usize,
    /// Entries the ready response carried (some may not appear in the list).
    ready_count: usize,
}

/// Project a ready response into the retained cache entries.
///
/// Pure: the caller owns the lock and the assignment, so the mapping can be
/// tested against constructed inputs.
fn cached_ready_issues(ready: &RobotReadyResponse) -> Vec<CachedReadyIssue> {
    ready
        .ready_issues
        .iter()
        .map(|ri| CachedReadyIssue {
            id: ri.id,
            index: ri.index,
            title: ri.title.clone(),
            priority: ri.priority,
            page_rank: ri.page_rank,
        })
        .collect()
}

/// Build the "retry later" error for a fail-closed `/robot/ready` with no
/// cached ready view to serve.
fn robot_ready_fail_closed_error(retry_in_ms: u64) -> SymphonyError {
    SymphonyError::Tracker {
        kind: GITEA_ROBOT_READY_RETRY_LATER_KIND.into(),
        message: format!(
            "Robot API /ready is failing closed and no previous ready view is cached; retry in {retry_in_ms}ms"
        ),
    }
}

/// Exponential backoff for consecutive `/robot/ready` 503 responses.
///
/// Starts at [`ROBOT_READY_BACKOFF_INITIAL_MS`] and doubles per failure up to
/// [`ROBOT_READY_BACKOFF_MAX_MS`].
fn robot_ready_backoff_ms(consecutive_failures: u32) -> u64 {
    let exp = consecutive_failures.saturating_sub(1).min(20);
    ROBOT_READY_BACKOFF_INITIAL_MS
        .saturating_mul(1u64 << exp)
        .min(ROBOT_READY_BACKOFF_MAX_MS)
}

#[async_trait]
impl IssueTracker for GiteaTracker {
    async fn fetch_candidate_issues(&self) -> Result<Vec<Issue>> {
        if !self.use_robot_api {
            return self.fetch_open_issues_from_api().await;
        }

        // A 503 on `/robot/ready` means the server could not compute the
        // filtered ready set. Hold the last known ready candidates (or report
        // "retry later") rather than acting on the unfiltered issue list, which
        // includes claimed, decision, blocked and deferred work.
        match self.fetch_ready_issues().await {
            Ok(ready) => {
                let mut issues = self.fetch_open_issues_from_api().await?;
                // The ready set is the authority on what may be dispatched.
                let outcome = Self::apply_ready_allow_list(&mut issues, &ready);
                debug!(
                    count = issues.len(),
                    withheld = outcome.withheld,
                    "fetched issues from Gitea"
                );
                Ok(issues)
            }
            Err(e) if is_robot_ready_fail_closed(&e) => {
                let cached = self.ready_issues_from_cache();
                if !cached.is_empty() {
                    warn!(
                        cached_issues = cached.len(),
                        "Robot API /ready is failing closed; serving the last known ready set instead of the issue list"
                    );
                    return Ok(cached);
                }
                // The previous ready set was genuinely empty, so the live issue
                // list is a safe, more current view; only fetch it when the
                // cache itself has never been populated.
                if self.has_cached_ready_view() {
                    debug!("Robot API /ready is failing closed; the last ready set was empty");
                    return Ok(Vec::new());
                }
                warn!(
                    "Robot API /ready is failing closed with no previous ready set; skipping this tick"
                );
                Err(e)
            }
            Err(e) => {
                debug!("Robot API unavailable, continuing without PageRank: {e}");
                let issues = self.fetch_open_issues_from_api().await?;
                debug!(count = issues.len(), "fetched issues from Gitea");
                Ok(issues)
            }
        }
    }

    async fn fetch_issue_states_by_ids(&self, ids: &[String]) -> Result<Vec<Issue>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }

        // Gitea doesn't support bulk ID lookup easily, so we fetch individual issues.
        // For small numbers of running issues this is acceptable.
        let mut results = Vec::new();

        // Gitea doesn't support bulk ID lookup directly; fetch all open issues
        // and filter by ID. For small numbers of running issues this is acceptable.
        let all = self.fetch_candidate_issues().await?;
        for issue in all {
            if ids.contains(&issue.id) {
                results.push(issue);
            }
        }

        Ok(results)
    }

    async fn fetch_issues_by_states(&self, states: &[String]) -> Result<Vec<Issue>> {
        if states.is_empty() {
            return Ok(vec![]);
        }

        // Determine if we need open, closed, or both
        let need_open = states
            .iter()
            .any(|s| self.active_states.iter().any(|a| a.eq_ignore_ascii_case(s)));
        let need_closed = states.iter().any(|s| {
            self.terminal_states
                .iter()
                .any(|t| t.eq_ignore_ascii_case(s))
        });

        let mut all_issues = Vec::new();

        let gitea_states: Vec<&str> = match (need_open, need_closed) {
            (true, true) => vec!["open", "closed"],
            (true, false) => vec!["open"],
            (false, true) => vec!["closed"],
            (false, false) => return Ok(vec![]),
        };

        for gitea_state in gitea_states {
            let mut page = 1u32;
            loop {
                let resp = self
                    .client
                    .get(self.issues_url())
                    .header("Authorization", format!("token {}", self.token))
                    .query(&[
                        ("state", gitea_state),
                        ("type", "issues"),
                        ("limit", "50"),
                        ("page", &page.to_string()),
                    ])
                    .send()
                    .await
                    .map_err(|e| SymphonyError::Tracker {
                        kind: "gitea".into(),
                        message: format!("request failed: {e}"),
                    })?;

                let status = resp.status();
                if !status.is_success() {
                    let text = resp.text().await.unwrap_or_default();
                    return Err(SymphonyError::Tracker {
                        kind: "gitea".into(),
                        message: format!("HTTP {status}: {text}"),
                    });
                }

                let issues: Vec<GiteaIssue> =
                    resp.json().await.map_err(|e| SymphonyError::Tracker {
                        kind: "gitea".into(),
                        message: format!("response parse error: {e}"),
                    })?;

                if issues.is_empty() {
                    break;
                }

                for gi in &issues {
                    let issue = self.normalise_issue(gi);
                    let matches = states.iter().any(|s| s.eq_ignore_ascii_case(&issue.state));
                    if matches {
                        all_issues.push(issue);
                    }
                }

                if issues.len() < 50 {
                    break;
                }
                page += 1;
            }
        }

        debug!(
            count = all_issues.len(),
            "fetched issues by states from Gitea"
        );
        Ok(all_issues)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // All tests in this module are pure: they construct the inputs the client
    // would have decoded and assert on the returned values. Nothing imitates
    // Gitea, and no local listener stands in for the API. End-to-end coverage
    // of the HTTP boundary lives in `tests/gitea_integration_test.rs`, which
    // runs against a real Gitea when it is pointed at one.

    fn make_tracker() -> GiteaTracker {
        tracker_with(
            "https://git.example.com",
            vec!["Todo".into(), "In Progress".into()],
        )
    }

    fn tracker_with(base_url: &str, active_states: Vec<String>) -> GiteaTracker {
        GiteaTracker {
            client: Client::new(),
            base_url: base_url.into(),
            token: "test-token".into(),
            owner: "testowner".into(),
            repo: "testrepo".into(),
            active_states,
            terminal_states: vec!["Done".into(), "Closed".into()],
            use_robot_api: true,
            robot_ready_backoff: Mutex::new(RobotReadyBackoff::default()),
            robot_ready_cache: Mutex::new(RobotReadyCache::default()),
        }
    }

    fn gitea_issue(id: u64, number: u64, title: &str) -> GiteaIssue {
        GiteaIssue {
            id,
            number,
            title: title.into(),
            body: Some("desc".into()),
            state: "open".into(),
            html_url: Some(format!("http://example/{number}")),
            created_at: Some("2025-01-15T10:00:00Z".into()),
            updated_at: Some("2025-01-16T12:00:00Z".into()),
            labels: Some(vec![GiteaLabel {
                name: "priority/P2-medium".into(),
            }]),
            ref_field: None,
        }
    }

    fn robot_ready_issue(id: i64, index: i64, page_rank: f64) -> RobotReadyIssue {
        RobotReadyIssue {
            id,
            index,
            title: format!("Issue {index}"),
            page_rank,
            priority: 10,
            is_blocked: false,
            blocker_count: 0,
        }
    }

    fn ready_response(ready_issues: Vec<RobotReadyIssue>) -> RobotReadyResponse {
        RobotReadyResponse {
            repo_id: 1,
            repo_name: "testrepo".into(),
            total_count: ready_issues.len() as i32,
            ready_issues,
        }
    }

    // --- Normalisation ---

    #[test]
    fn normalise_open_issue() {
        let tracker = make_tracker();
        let issue = tracker.normalise_issue(&gitea_issue(42, 7, "Fix something"));

        assert_eq!(issue.id, "42");
        assert_eq!(issue.identifier, "testowner/testrepo#7");
        assert_eq!(issue.title, "Fix something");
        assert_eq!(issue.state, "Todo"); // open maps to the first active state
        assert_eq!(issue.priority, Some(2));
        assert!(issue.created_at.is_some());
    }

    #[test]
    fn normalise_closed_issue() {
        let tracker = make_tracker();
        let mut gi = gitea_issue(43, 8, "Done issue");
        gi.state = "closed".into();
        gi.labels = None;

        let issue = tracker.normalise_issue(&gi);
        assert_eq!(issue.state, "Done"); // closed maps to the first terminal state
    }

    #[test]
    fn normalise_issue_blocked_by_starts_empty() {
        let tracker = make_tracker();
        let issue = tracker.normalise_issue(&gitea_issue(1, 1, "Test"));
        // blocked_by is initially empty; fetch_dependencies() populates it
        assert!(issue.blocked_by.is_empty());
    }

    #[test]
    fn derive_state_from_label() {
        let tracker = make_tracker();
        let labels = vec!["status/in progress".into(), "bug".into()];
        assert_eq!(tracker.derive_state(&labels, "open"), "In Progress");
    }

    #[test]
    fn derive_state_fallback_to_gitea() {
        let tracker = make_tracker();
        let labels = vec!["bug".into()];
        assert_eq!(tracker.derive_state(&labels, "open"), "Todo");
        assert_eq!(tracker.derive_state(&labels, "closed"), "Done");
    }

    #[test]
    fn extract_priority_from_labels() {
        let tracker = make_tracker();
        assert_eq!(
            tracker.extract_priority(&["priority/p1-high".into()]),
            Some(1)
        );
        assert_eq!(
            tracker.extract_priority(&["priority/p3-low".into()]),
            Some(3)
        );
        assert_eq!(tracker.extract_priority(&["bug".into()]), None);
    }

    // --- URL shapes ---

    #[test]
    fn issues_url_format() {
        let tracker = make_tracker();
        assert_eq!(
            tracker.issues_url(),
            "https://git.example.com/api/v1/repos/testowner/testrepo/issues"
        );
    }

    #[test]
    fn dependency_url_format() {
        let tracker = make_tracker();
        let url = format!(
            "{}/api/v1/repos/{}/{}/issues/{}/dependencies",
            tracker.base_url.trim_end_matches('/'),
            tracker.owner,
            tracker.repo,
            42
        );
        assert_eq!(
            url,
            "https://git.example.com/api/v1/repos/testowner/testrepo/issues/42/dependencies"
        );
    }

    #[test]
    fn robot_ready_url_format() {
        let tracker = make_tracker();
        let url = format!(
            "{}/api/v1/robot/ready?owner={}&repo={}",
            tracker.base_url.trim_end_matches('/'),
            tracker.owner,
            tracker.repo
        );
        assert_eq!(
            url,
            "https://git.example.com/api/v1/robot/ready?owner=testowner&repo=testrepo"
        );
    }

    // --- Decoding the ready response ---

    #[test]
    fn robot_ready_response_deserialisation() {
        let json = r#"{
            "repo_id": 1,
            "repo_name": "testrepo",
            "total_count": 2,
            "ready_issues": [
                {
                    "id": 42,
                    "index": 7,
                    "title": "Fix something",
                    "page_rank": 2.847,
                    "priority": 10,
                    "is_blocked": false,
                    "blocker_count": 0
                },
                {
                    "id": 99,
                    "index": 3,
                    "title": "Blocked issue",
                    "page_rank": 0.15,
                    "priority": 5,
                    "is_blocked": true,
                    "blocker_count": 2
                }
            ]
        }"#;

        let resp: RobotReadyResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.total_count, 2);
        assert_eq!(resp.ready_issues.len(), 2);
        assert_eq!(resp.ready_issues[0].id, 42);
        assert_eq!(resp.ready_issues[0].index, 7);
        assert!((resp.ready_issues[0].page_rank - 2.847).abs() < 0.001);
        assert!(!resp.ready_issues[0].is_blocked);
        assert!(resp.ready_issues[1].is_blocked);
        assert_eq!(resp.ready_issues[1].blocker_count, 2);
    }

    // --- Response classification (status, Retry-After, body) ---

    #[test]
    fn classify_503_with_retry_after_prefers_the_header() {
        // Gitea's fail-closed answer: the Retry-After header wins over the
        // computed backoff, whatever the body says.
        let outcome = classify_robot_ready_response(503, Some(120), 0, "READY_FAIL_CLOSED");
        assert_eq!(
            outcome,
            RobotReadyOutcome::FailClosed {
                retry_after_ms: 120_000
            }
        );
    }

    #[test]
    fn classify_503_without_retry_after_uses_exponential_backoff() {
        assert_eq!(
            classify_robot_ready_response(503, None, 0, "READY_FAIL_CLOSED: claim query failed"),
            RobotReadyOutcome::FailClosed {
                retry_after_ms: 5_000
            },
            "the first failure must wait the initial backoff"
        );
        assert_eq!(
            classify_robot_ready_response(503, None, 1, ""),
            RobotReadyOutcome::FailClosed {
                retry_after_ms: 10_000
            },
            "the second consecutive failure must double the wait"
        );
    }

    #[test]
    fn classify_503_never_returns_a_usable_outcome() {
        // The security-relevant property: no body or header combination turns a
        // fail-closed answer into one the caller may act on.
        for body in ["", "READY_FAIL_CLOSED", "{\"ready_issues\":[]}", "200 OK"] {
            for retry_after in [None, Some(0), Some(86_400)] {
                let outcome = classify_robot_ready_response(503, retry_after, 3, body);
                assert!(
                    matches!(outcome, RobotReadyOutcome::FailClosed { .. }),
                    "503 with body {body:?} and Retry-After {retry_after:?} became {outcome:?}"
                );
            }
        }
    }

    #[test]
    fn classify_success_ignores_retry_after() {
        assert_eq!(
            classify_robot_ready_response(200, Some(120), 0, "{\"ready_issues\":[]}"),
            RobotReadyOutcome::Use,
            "a Retry-After on a success must not arm a backoff"
        );
    }

    #[test]
    fn classify_non_503_error_status_is_unusable() {
        assert_eq!(
            classify_robot_ready_response(500, None, 0, "boom"),
            RobotReadyOutcome::Unusable { status: 500 }
        );
        assert_eq!(
            classify_robot_ready_response(404, None, 0, "not found"),
            RobotReadyOutcome::Unusable { status: 404 }
        );
    }

    #[test]
    fn classify_retry_after_millis_from_header_values() {
        assert_eq!(robot_ready_retry_after_ms(Some(120), 1), 120_000);
        assert_eq!(robot_ready_retry_after_ms(Some(0), 1), 0);
        assert_eq!(
            robot_ready_retry_after_ms(None, 3),
            robot_ready_backoff_ms(3),
            "without the header the exponential backoff applies"
        );
    }

    #[test]
    fn robot_ready_backoff_is_exponential_and_capped() {
        assert_eq!(robot_ready_backoff_ms(1), 5_000);
        assert_eq!(robot_ready_backoff_ms(2), 10_000);
        assert_eq!(robot_ready_backoff_ms(3), 20_000);
        assert_eq!(robot_ready_backoff_ms(20), ROBOT_READY_BACKOFF_MAX_MS);
        assert_eq!(robot_ready_backoff_ms(u32::MAX), ROBOT_READY_BACKOFF_MAX_MS);
    }

    #[test]
    fn robot_ready_fail_closed_error_carries_the_retry_kind() {
        let error = robot_ready_fail_closed_error(5_000);
        assert!(is_robot_ready_fail_closed(&error));
        match error {
            SymphonyError::Tracker { kind, message } => {
                assert_eq!(kind, GITEA_ROBOT_READY_RETRY_LATER_KIND);
                assert!(message.contains("5000ms"), "message was: {message}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    // --- Cache reconstruction ---

    #[test]
    fn cached_ready_issues_keep_the_repository_issue_number() {
        let ready = ready_response(vec![
            robot_ready_issue(42, 7, 2.847),
            robot_ready_issue(99, 3, 0.15),
        ]);

        let cached = cached_ready_issues(&ready);

        assert_eq!(cached.len(), 2);
        assert_eq!(cached[0].id, 42);
        assert_eq!(cached[0].index, 7);
        assert_eq!(cached[0].title, "Issue 7");
        assert_eq!(cached[1].id, 99);
        assert_eq!(cached[1].index, 3);
    }

    #[test]
    fn cached_ready_issues_of_an_empty_response_is_empty() {
        assert!(cached_ready_issues(&ready_response(vec![])).is_empty());
    }

    #[test]
    fn cached_ready_view_builds_identifiers_from_the_issue_number() {
        let tracker = make_tracker();
        {
            let mut cache = tracker.robot_ready_cache.lock().unwrap();
            cache.issues = cached_ready_issues(&ready_response(vec![
                robot_ready_issue(42, 7, 2.847),
                robot_ready_issue(99, 3, 0.15),
            ]));
            cache.populated = true;
        }

        assert!(tracker.has_cached_ready_view());
        let issues = tracker.ready_issues_from_cache();
        let identifiers: Vec<String> = issues.iter().map(|i| i.identifier.clone()).collect();
        assert_eq!(
            identifiers,
            vec![
                "testowner/testrepo#7".to_string(),
                "testowner/testrepo#3".to_string()
            ],
            "the human identifier must use the repository issue number, not the internal id"
        );
        let ids: Vec<String> = issues.iter().map(|i| i.id.clone()).collect();
        assert_eq!(ids, vec!["42".to_string(), "99".to_string()]);
        assert!(issues.iter().all(|i| i.pagerank_score.is_some()));
    }

    #[test]
    fn cached_ready_view_of_a_genuine_empty_answer_is_empty_but_populated() {
        let tracker = make_tracker();
        {
            let mut cache = tracker.robot_ready_cache.lock().unwrap();
            cache.issues = cached_ready_issues(&ready_response(vec![]));
            cache.populated = true;
        }

        assert!(
            tracker.has_cached_ready_view(),
            "a fetched empty ready set counts as a populated view"
        );
        assert!(tracker.ready_issues_from_cache().is_empty());
    }

    #[test]
    fn unpopulated_cache_has_no_ready_view() {
        let tracker = make_tracker();
        assert!(!tracker.has_cached_ready_view());
        assert!(tracker.ready_issues_from_cache().is_empty());
    }

    #[test]
    fn cached_ready_view_takes_the_first_active_state() {
        let tracker = tracker_with(
            "https://git.example.com",
            vec!["In Progress".into(), "Todo".into()],
        );
        {
            let mut cache = tracker.robot_ready_cache.lock().unwrap();
            cache.issues =
                cached_ready_issues(&ready_response(vec![robot_ready_issue(42, 7, 1.0)]));
            cache.populated = true;
        }

        let issues = tracker.ready_issues_from_cache();
        assert_eq!(issues[0].state, "In Progress");
    }

    // --- Candidate filtering against the ready set ---

    fn normalised_issue(tracker: &GiteaTracker, id: u64, number: u64) -> Issue {
        tracker.normalise_issue(&gitea_issue(id, number, &format!("Issue {number}")))
    }

    // Regression for terraphim/terraphim-ai#3477 finding P1.1 (round 2): a
    // healthy /robot/ready response is the readiness authority, so issues it
    // withheld must not remain dispatchable just because they are open.
    #[test]
    fn ready_allow_list_drops_issues_the_robot_api_withheld() {
        let tracker = make_tracker();
        let mut issues = vec![
            normalised_issue(&tracker, 42, 7),
            normalised_issue(&tracker, 99, 8),
        ];
        // /robot/ready reported #7 ready and deliberately withheld #8 because it
        // is claimed, awaiting a decision, blocked or deferred.
        let ready = ready_response(vec![robot_ready_issue(42, 7, 2.847)]);

        let outcome = GiteaTracker::apply_ready_allow_list(&mut issues, &ready);

        assert_eq!(outcome.listed, 2);
        assert_eq!(outcome.listed_ready, 1);
        assert_eq!(outcome.withheld, 1);
        assert_eq!(outcome.ready_count, 1);
        let ids: Vec<String> = issues.iter().map(|i| i.id.clone()).collect();
        assert_eq!(ids, vec!["42".to_string()], "issue 99 must be withheld");
        assert!((issues[0].pagerank_score.unwrap() - 2.847).abs() < 0.001);
    }

    #[test]
    fn ready_allow_list_of_an_empty_ready_set_withholds_everything() {
        let tracker = make_tracker();
        let mut issues = vec![normalised_issue(&tracker, 42, 7)];

        let outcome = GiteaTracker::apply_ready_allow_list(&mut issues, &ready_response(vec![]));

        assert!(issues.is_empty(), "nothing was reported ready");
        assert_eq!(outcome.withheld, 1);
    }

    #[test]
    fn ready_allow_list_keeps_every_listed_issue_and_scores_it() {
        let tracker = make_tracker();
        let mut issues = vec![
            normalised_issue(&tracker, 42, 7),
            normalised_issue(&tracker, 99, 3),
        ];
        let ready = ready_response(vec![
            robot_ready_issue(42, 7, 2.847),
            robot_ready_issue(99, 3, 0.15),
        ]);

        let outcome = GiteaTracker::apply_ready_allow_list(&mut issues, &ready);

        assert_eq!(outcome.withheld, 0);
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].identifier, "testowner/testrepo#7");
        assert!((issues[0].pagerank_score.unwrap() - 2.847).abs() < 0.001);
        assert!((issues[1].pagerank_score.unwrap() - 0.15).abs() < 0.001);
    }

    #[test]
    fn ready_allow_list_matches_by_internal_id_not_issue_number() {
        let tracker = make_tracker();
        // The internal id and the repository number deliberately differ.
        let mut issues = vec![normalised_issue(&tracker, 42, 9)];
        let ready = ready_response(vec![robot_ready_issue(42, 7, 1.0)]);

        let outcome = GiteaTracker::apply_ready_allow_list(&mut issues, &ready);

        assert_eq!(outcome.withheld, 0, "matching must use the internal id");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].identifier, "testowner/testrepo#9");
    }

    #[test]
    fn ready_allow_list_does_not_invent_issues_absent_from_the_list() {
        let tracker = make_tracker();
        let mut issues = vec![normalised_issue(&tracker, 42, 7)];
        // #8 is ready but not in the ordinary list (for example it is not in an
        // active state); the ready set must not add it back.
        let ready = ready_response(vec![
            robot_ready_issue(42, 7, 2.847),
            robot_ready_issue(99, 8, 0.5),
        ]);

        let outcome = GiteaTracker::apply_ready_allow_list(&mut issues, &ready);

        assert_eq!(issues.len(), 1);
        assert_eq!(outcome.withheld, 0);
        assert_eq!(outcome.ready_count, 2);
    }
}
