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

/// PageRank view from `/robot/ready`, retained across poll ticks.
///
/// Retaining the previous scores keeps the dispatch order stable while the
/// Robot API is failing closed.
#[derive(Debug, Clone, Default)]
struct RobotReadyCache {
    /// Issue ID to PageRank score, from the most recent successful response.
    scores: std::collections::HashMap<String, f64>,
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

    /// Fetch PageRank scores from the Gitea Robot `/ready` endpoint.
    ///
    /// Gitea answers 503 while `READY_FAIL_CLOSED` is on and a lookup fails
    /// (terraphim/gitea#128). That is treated as a transient server condition:
    /// the request is retried after a backoff and the previous PageRank view is
    /// returned, so the caller never sees a 503 as "no work". Errors that mean
    /// the endpoint itself is unusable (4xx, unparseable body, transport
    /// failure) are reported to the caller so it can degrade with a log.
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
            return Ok(self.ready_view_from_cache());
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
            let retry_after_header = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok());
            let text = resp.text().await.unwrap_or_default();

            let failures = consecutive_failures.saturating_add(1);
            let delay_ms = retry_after_header
                .map(|secs| secs.saturating_mul(1_000))
                .unwrap_or_else(|| robot_ready_backoff_ms(failures));

            {
                let mut backoff = self
                    .robot_ready_backoff
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                backoff.consecutive_failures = failures;
                backoff.retry_after = Some(Instant::now() + Duration::from_millis(delay_ms));
            }

            warn!(
                status = %status,
                consecutive_failures = failures,
                retry_in_ms = delay_ms,
                body = %text.trim(),
                "Robot API /ready answered 503 (fail closed); treating as retry later and keeping previous state"
            );

            return Ok(self.ready_view_from_cache());
        }

        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(SymphonyError::Tracker {
                kind: "gitea-robot".into(),
                message: format!("Robot API /ready HTTP {status}: {text}"),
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
            cache.scores = ready
                .ready_issues
                .iter()
                .map(|ri| (ri.id.to_string(), ri.page_rank))
                .collect();
            cache.populated = true;
        }

        Ok(ready)
    }

    /// Build a [`RobotReadyResponse`] from the cached PageRank view.
    ///
    /// Used whenever `/robot/ready` is failing closed: the caller sees the last
    /// known scores (possibly an empty set on a cold start) instead of "no
    /// work".
    fn ready_view_from_cache(&self) -> RobotReadyResponse {
        let cache = self
            .robot_ready_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if !cache.populated {
            debug!("Robot API /ready unavailable and no previous state cached");
        }

        let mut ready_issues: Vec<RobotReadyIssue> = cache
            .scores
            .iter()
            .map(|(id, score)| RobotReadyIssue {
                id: id.parse::<i64>().unwrap_or_default(),
                index: 0,
                title: String::new(),
                page_rank: *score,
                priority: 0,
                is_blocked: false,
                blocker_count: 0,
            })
            .collect();
        // HashMap iteration order is not stable; sort for deterministic output.
        ready_issues.sort_by_key(|ri| ri.id);

        RobotReadyResponse {
            repo_id: 0,
            repo_name: self.repo.clone(),
            total_count: ready_issues.len() as i32,
            ready_issues,
        }
    }

    /// Render the cached PageRank view as candidate issues.
    ///
    /// Used when `/robot/ready` is failing closed and the ordinary issue list
    /// cannot be read. Every cached PageRank score corresponds to an issue that
    /// the Robot API reported as ready, so the result is the last known work
    /// set rather than an empty one. Returned issues carry no dependencies and
    /// are refreshed by full pagination once Gitea recovers.
    fn ready_issues_from_cache(&self) -> Vec<Issue> {
        let cache = self
            .robot_ready_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if !cache.populated {
            return Vec::new();
        }

        let mut ids: Vec<i64> = cache
            .scores
            .keys()
            .filter_map(|id| id.parse::<i64>().ok())
            .collect();
        ids.sort_unstable();

        let state = self
            .active_states
            .first()
            .cloned()
            .unwrap_or_else(|| "Todo".into());

        let issues: Vec<Issue> = ids
            .into_iter()
            .map(|id| {
                let score = cache.scores.get(&id.to_string()).copied().unwrap_or(0.0);
                Issue {
                    id: id.to_string(),
                    identifier: format!("{}/{}#{}", self.owner, self.repo, id),
                    title: String::new(),
                    description: None,
                    priority: None,
                    state: state.clone(),
                    branch_name: None,
                    url: None,
                    labels: vec![],
                    blocked_by: vec![],
                    pagerank_score: Some(score),
                    created_at: None,
                    updated_at: None,
                }
            })
            .collect();

        debug!(
            count = issues.len(),
            "Robot API /ready in backoff; serving candidate issues from cached PageRank view"
        );
        issues
    }

    /// Merge PageRank scores from the Robot API into already-fetched issues.
    ///
    /// Matches by Gitea internal ID. Issues not found in the Robot response
    /// keep `pagerank_score = None`.
    fn merge_pagerank_scores(issues: &mut [Issue], ready: &RobotReadyResponse) {
        use std::collections::HashMap;
        let scores: HashMap<String, f64> = ready
            .ready_issues
            .iter()
            .map(|ri| (ri.id.to_string(), ri.page_rank))
            .collect();

        let mut merged = 0usize;
        for issue in issues.iter_mut() {
            if let Some(&score) = scores.get(&issue.id) {
                issue.pagerank_score = Some(score);
                merged += 1;
            }
        }
        debug!(
            total = issues.len(),
            merged,
            robot_count = ready.ready_issues.len(),
            "merged PageRank scores from Robot API"
        );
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
                // A fail-closed Gitea answers the issue list with 503 too
                // (terraphim/gitea#128). Fall back to the cached PageRank view
                // so the orchestrator retries later instead of seeing no work.
                if status == StatusCode::SERVICE_UNAVAILABLE {
                    let cached = self.ready_issues_from_cache();
                    if !cached.is_empty() {
                        warn!(
                            status = %status,
                            cached_issues = cached.len(),
                            body = %text.trim(),
                            "Gitea issue fetch answered 503; serving cached candidate issues"
                        );
                        return Ok(cached);
                    }
                }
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
        let mut result = Vec::with_capacity(all_issues.len());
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
            result.push(issue);
        }

        // Merge PageRank scores from Robot API (single call, graceful fallback)
        if self.use_robot_api {
            match self.fetch_ready_issues().await {
                Ok(ready) => {
                    Self::merge_pagerank_scores(&mut result, &ready);
                }
                Err(e) => {
                    debug!("Robot API unavailable, continuing without PageRank: {e}");
                }
            }
        }

        debug!(count = result.len(), "fetched issues from Gitea");
        Ok(result)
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A scripted response for the local test listener.
    #[derive(Debug, Clone)]
    struct ScriptedResponse {
        status_code: u16,
        body: String,
        /// Optional `Retry-After` header value in seconds.
        retry_after_secs: Option<u64>,
    }

    impl ScriptedResponse {
        fn json(status_code: u16, body: &str) -> Self {
            Self {
                status_code,
                body: body.to_string(),
                retry_after_secs: None,
            }
        }

        fn service_unavailable(body: &str) -> Self {
            Self::json(503, body)
        }

        fn with_retry_after(mut self, secs: u64) -> Self {
            self.retry_after_secs = Some(secs);
            self
        }
    }

    /// A real local HTTP listener that answers each request in turn.
    ///
    /// The final script entry is repeated for any further requests. Requests
    /// are recorded so tests can assert how many times the client called out
    /// (backoff behaviour) and which paths it used.
    struct TestHttpServer {
        base_url: String,
        requests: Arc<Mutex<Vec<String>>>,
        hits: Arc<AtomicUsize>,
    }

    impl TestHttpServer {
        /// Start a listener that serves `script` in order on 127.0.0.1.
        async fn start(script: Vec<ScriptedResponse>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("local addr");
            let requests = Arc::new(Mutex::new(Vec::new()));
            let hits = Arc::new(AtomicUsize::new(0));

            let requests_task = Arc::clone(&requests);
            let hits_task = Arc::clone(&hits);
            tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let requests = Arc::clone(&requests_task);
                    let hits = Arc::clone(&hits_task);
                    let script = script.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 8192];
                        let read = stream.read(&mut buf).await.unwrap_or(0);
                        if read == 0 {
                            return;
                        }
                        let request_line = String::from_utf8_lossy(&buf[..read])
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .to_string();
                        let index = hits.fetch_add(1, Ordering::SeqCst);
                        requests.lock().unwrap().push(request_line);

                        let response = script
                            .get(index)
                            .or_else(|| script.last())
                            .expect("script must not be empty");

                        let mut head = format!(
                            "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                            response.status_code,
                            reason_phrase(response.status_code),
                            response.body.len()
                        );
                        if let Some(secs) = response.retry_after_secs {
                            head.push_str(&format!("Retry-After: {secs}\r\n"));
                        }
                        head.push_str("\r\n");

                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(response.body.as_bytes()).await;
                        let _ = stream.flush().await;
                        let _ = stream.shutdown().await;
                    });
                }
            });

            Self {
                base_url: format!("http://{addr}"),
                requests,
                hits,
            }
        }

        fn base_url(&self) -> &str {
            &self.base_url
        }

        /// Number of HTTP requests the server has accepted.
        fn request_count(&self) -> usize {
            self.hits.load(Ordering::SeqCst)
        }

        /// Recorded request lines, oldest first.
        fn request_lines(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    fn reason_phrase(code: u16) -> &'static str {
        match code {
            200 => "OK",
            404 => "Not Found",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            _ => "Unknown",
        }
    }

    /// Build a tracker pointed at a local listener.
    fn tracker_for(server: &TestHttpServer) -> GiteaTracker {
        GiteaTracker {
            client: Client::new(),
            base_url: server.base_url().to_string(),
            token: "test-token".into(),
            owner: "testowner".into(),
            repo: "testrepo".into(),
            active_states: vec!["Todo".into(), "In Progress".into()],
            terminal_states: vec!["Done".into(), "Closed".into()],
            use_robot_api: true,
            robot_ready_backoff: Mutex::new(RobotReadyBackoff::default()),
            robot_ready_cache: Mutex::new(RobotReadyCache::default()),
        }
    }

    /// A `/robot/ready` body with two ready issues.
    fn ready_body() -> String {
        r#"{
            "repo_id": 1,
            "repo_name": "testrepo",
            "total_count": 2,
            "ready_issues": [
                {"id": 42, "index": 7, "title": "Fix something", "page_rank": 2.847,
                 "priority": 10, "is_blocked": false, "blocker_count": 0},
                {"id": 99, "index": 3, "title": "Blocked issue", "page_rank": 0.15,
                 "priority": 5, "is_blocked": true, "blocker_count": 2}
            ]
        }"#
        .to_string()
    }

    /// An empty `/robot/ready` body: a genuine "no ready work" answer.
    fn empty_ready_body() -> String {
        r#"{"repo_id":1,"repo_name":"testrepo","total_count":0,"ready_issues":[]}"#.to_string()
    }

    /// An open-issue list page with a single issue.
    fn issues_body() -> String {
        r#"[{"id":42,"number":7,"title":"Fix something","body":"desc","state":"open",
             "html_url":"http://example/7","created_at":"2025-01-15T10:00:00Z",
             "updated_at":"2025-01-16T12:00:00Z","labels":[{"name":"priority/P2-medium"}]}]"#
            .to_string()
    }

    // --- Existing pure-unit tests ---

    fn make_tracker() -> GiteaTracker {
        GiteaTracker {
            client: Client::new(),
            base_url: "https://git.example.com".into(),
            token: "test-token".into(),
            owner: "testowner".into(),
            repo: "testrepo".into(),
            active_states: vec!["Todo".into(), "In Progress".into()],
            terminal_states: vec!["Done".into(), "Closed".into()],
            use_robot_api: true,
            robot_ready_backoff: Mutex::new(RobotReadyBackoff::default()),
            robot_ready_cache: Mutex::new(RobotReadyCache::default()),
        }
    }

    #[test]
    fn normalise_open_issue() {
        let tracker = make_tracker();
        let gi = GiteaIssue {
            id: 42,
            number: 7,
            title: "Fix something".into(),
            body: Some("Detailed description".into()),
            state: "open".into(),
            html_url: Some("https://git.example.com/testowner/testrepo/issues/7".into()),
            created_at: Some("2025-01-15T10:00:00Z".into()),
            updated_at: Some("2025-01-16T12:00:00Z".into()),
            labels: Some(vec![GiteaLabel {
                name: "priority/P2-medium".into(),
            }]),
            ref_field: None,
        };

        let issue = tracker.normalise_issue(&gi);
        assert_eq!(issue.id, "42");
        assert_eq!(issue.identifier, "testowner/testrepo#7");
        assert_eq!(issue.title, "Fix something");
        assert_eq!(issue.state, "Todo"); // open maps to first active state
        assert_eq!(issue.priority, Some(2));
        assert!(issue.created_at.is_some());
    }

    #[test]
    fn normalise_closed_issue() {
        let tracker = make_tracker();
        let gi = GiteaIssue {
            id: 43,
            number: 8,
            title: "Done issue".into(),
            body: None,
            state: "closed".into(),
            html_url: None,
            created_at: None,
            updated_at: None,
            labels: None,
            ref_field: None,
        };

        let issue = tracker.normalise_issue(&gi);
        assert_eq!(issue.state, "Done"); // closed maps to first terminal state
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

    #[test]
    fn issues_url_format() {
        let tracker = make_tracker();
        assert_eq!(
            tracker.issues_url(),
            "https://git.example.com/api/v1/repos/testowner/testrepo/issues"
        );
    }

    #[test]
    fn normalise_issue_blocked_by_starts_empty() {
        let tracker = make_tracker();
        let gi = GiteaIssue {
            id: 1,
            number: 1,
            title: "Test".into(),
            body: None,
            state: "open".into(),
            html_url: None,
            created_at: None,
            updated_at: None,
            labels: None,
            ref_field: None,
        };
        let issue = tracker.normalise_issue(&gi);
        // blocked_by is initially empty; fetch_dependencies() populates it
        assert!(issue.blocked_by.is_empty());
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
        assert!((resp.ready_issues[0].page_rank - 2.847).abs() < 0.001);
        assert!(!resp.ready_issues[0].is_blocked);
        assert!(resp.ready_issues[1].is_blocked);
        assert_eq!(resp.ready_issues[1].blocker_count, 2);
    }

    #[test]
    fn merge_pagerank_scores_into_issues() {
        let mut issues = vec![
            Issue {
                id: "42".into(),
                identifier: "testowner/testrepo#7".into(),
                title: "Issue 7".into(),
                description: None,
                priority: Some(2),
                state: "Todo".into(),
                branch_name: None,
                url: None,
                labels: vec![],
                blocked_by: vec![],
                pagerank_score: None,
                created_at: None,
                updated_at: None,
            },
            Issue {
                id: "99".into(),
                identifier: "testowner/testrepo#3".into(),
                title: "Issue 3".into(),
                description: None,
                priority: Some(1),
                state: "Todo".into(),
                branch_name: None,
                url: None,
                labels: vec![],
                blocked_by: vec![],
                pagerank_score: None,
                created_at: None,
                updated_at: None,
            },
            Issue {
                id: "200".into(),
                identifier: "testowner/testrepo#10".into(),
                title: "Issue 10".into(),
                description: None,
                priority: None,
                state: "In Progress".into(),
                branch_name: None,
                url: None,
                labels: vec![],
                blocked_by: vec![],
                pagerank_score: None,
                created_at: None,
                updated_at: None,
            },
        ];

        let ready = RobotReadyResponse {
            repo_id: 1,
            repo_name: "testrepo".into(),
            total_count: 2,
            ready_issues: vec![
                RobotReadyIssue {
                    id: 42,
                    index: 7,
                    title: "Issue 7".into(),
                    page_rank: 2.847,
                    priority: 10,
                    is_blocked: false,
                    blocker_count: 0,
                },
                RobotReadyIssue {
                    id: 99,
                    index: 3,
                    title: "Issue 3".into(),
                    page_rank: 0.15,
                    priority: 5,
                    is_blocked: false,
                    blocker_count: 0,
                },
            ],
        };

        GiteaTracker::merge_pagerank_scores(&mut issues, &ready);

        // Issue 42 should get PageRank 2.847
        assert!((issues[0].pagerank_score.unwrap() - 2.847).abs() < 0.001);
        // Issue 99 should get PageRank 0.15
        assert!((issues[1].pagerank_score.unwrap() - 0.15).abs() < 0.001);
        // Issue 200 not in Robot response, stays None
        assert!(issues[2].pagerank_score.is_none());
    }

    // --- 503 from /robot/ready (fail-closed Gitea, terraphim/gitea#128) ---

    #[test]
    fn robot_ready_backoff_is_exponential_and_capped() {
        assert_eq!(robot_ready_backoff_ms(1), 5_000);
        assert_eq!(robot_ready_backoff_ms(2), 10_000);
        assert_eq!(robot_ready_backoff_ms(3), 20_000);
        assert_eq!(robot_ready_backoff_ms(20), ROBOT_READY_BACKOFF_MAX_MS);
        assert_eq!(robot_ready_backoff_ms(u32::MAX), ROBOT_READY_BACKOFF_MAX_MS);
    }

    // Regression for #3477: a 503 from /robot/ready means "retry later", so the
    // tracker returns the last known PageRank view rather than an error or an
    // empty result.
    #[tokio::test]
    async fn robot_ready_503_keeps_previous_state_and_backs_off() {
        let server = TestHttpServer::start(vec![
            ScriptedResponse::json(200, &ready_body()),
            ScriptedResponse::service_unavailable("READY_FAIL_CLOSED: blocker lookup failed"),
            ScriptedResponse::json(200, &ready_body()),
        ])
        .await;
        let tracker = tracker_for(&server);

        // First call succeeds and seeds the cache.
        let ready = tracker.fetch_ready_issues().await.unwrap();
        assert_eq!(ready.ready_issues.len(), 2);
        assert_eq!(server.request_count(), 1);

        // Second call gets 503: it must succeed with the previous state.
        let during_outage = tracker.fetch_ready_issues().await.unwrap();
        assert_eq!(
            during_outage.ready_issues.len(),
            2,
            "503 must keep the previous ready set"
        );
        let scores: Vec<f64> = during_outage
            .ready_issues
            .iter()
            .map(|ri| ri.page_rank)
            .collect();
        assert!(
            scores.iter().any(|s| (*s - 2.847).abs() < 0.001),
            "cached PageRank scores must survive a 503, got {scores:?}"
        );
        assert_eq!(server.request_count(), 2);

        // The failure starts a backoff: further calls are served from cache
        // without touching the network.
        let still_backing_off = tracker.fetch_ready_issues().await.unwrap();
        assert_eq!(still_backing_off.ready_issues.len(), 2);
        assert_eq!(
            server.request_count(),
            2,
            "within the backoff window the tracker must not call out again"
        );

        // Clear the backoff to prove the endpoint is retried, not abandoned.
        {
            let mut backoff = tracker.robot_ready_backoff.lock().unwrap();
            backoff.retry_after = None;
        }
        let recovered = tracker.fetch_ready_issues().await.unwrap();
        assert_eq!(recovered.ready_issues.len(), 2);
        assert_eq!(server.request_count(), 3, "the endpoint must be retried");
        assert!(
            server
                .request_lines()
                .iter()
                .all(|line| line.contains("/api/v1/robot/ready")),
            "all requests must target /robot/ready, got {:?}",
            server.request_lines()
        );
    }

    // A cold start behind a fail-closed Gitea yields no cached state; the call
    // must still succeed rather than reporting a tracker error.
    #[tokio::test]
    async fn robot_ready_503_on_cold_start_yields_empty_not_error() {
        let server = TestHttpServer::start(vec![ScriptedResponse::service_unavailable(
            "READY_FAIL_CLOSED: claim query failed",
        )])
        .await;
        let tracker = tracker_for(&server);

        let ready = tracker.fetch_ready_issues().await.unwrap();
        assert!(ready.ready_issues.is_empty());
        assert_eq!(server.request_count(), 1);
    }

    // `Retry-After` from Gitea takes precedence over the computed backoff.
    #[tokio::test]
    async fn robot_ready_503_honours_retry_after_header() {
        let server = TestHttpServer::start(vec![
            ScriptedResponse::service_unavailable("fail closed").with_retry_after(120),
        ])
        .await;
        let tracker = tracker_for(&server);

        tracker.fetch_ready_issues().await.unwrap();

        let backoff = tracker.robot_ready_backoff.lock().unwrap();
        let retry_after = backoff.retry_after.expect("backoff must be armed");
        let remaining = retry_after.saturating_duration_since(Instant::now());
        assert!(
            remaining >= Duration::from_secs(100),
            "Retry-After: 120 must drive the backoff, remaining was {remaining:?}"
        );
        assert_eq!(backoff.consecutive_failures, 1);
    }

    // A non-503 failure is not a "retry later" signal: the caller must still
    // see the error so it can degrade with a log.
    #[tokio::test]
    async fn robot_ready_500_still_reports_error() {
        let server = TestHttpServer::start(vec![ScriptedResponse::json(500, "boom")]).await;
        let tracker = tracker_for(&server);

        let err = tracker
            .fetch_ready_issues()
            .await
            .expect_err("500 must remain an error");
        match err {
            SymphonyError::Tracker { kind, message } => {
                assert_eq!(kind, "gitea-robot");
                assert!(message.contains("500"), "message was: {message}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    // A genuine empty ready list is "no work" and must not be confused with an
    // outage.
    #[tokio::test]
    async fn robot_ready_empty_list_is_a_valid_answer() {
        let server =
            TestHttpServer::start(vec![ScriptedResponse::json(200, &empty_ready_body())]).await;
        let tracker = tracker_for(&server);

        let ready = tracker.fetch_ready_issues().await.unwrap();
        assert!(ready.ready_issues.is_empty());
        assert_eq!(server.request_count(), 1);
    }

    // Regression for #3477 at the tracker level: when Gitea is failing closed
    // the orchestrator must not be told there is no work. The previously seen
    // ready set is served instead of an empty candidate list.
    #[tokio::test]
    async fn candidate_fetch_survives_503_by_serving_cached_work() {
        let server = TestHttpServer::start(vec![
            // Tick 1: issue list, dependency lookup, then /robot/ready.
            ScriptedResponse::json(200, &issues_body()),
            ScriptedResponse::json(200, "[]"),
            ScriptedResponse::json(200, &ready_body()),
            // Tick 2: Gitea is failing closed on every lookup.
            ScriptedResponse::service_unavailable("READY_FAIL_CLOSED: blocker lookup failed"),
        ])
        .await;
        let tracker = tracker_for(&server);

        let first: Vec<Issue> = tracker.fetch_candidate_issues().await.unwrap();
        assert_eq!(first.len(), 1, "tick 1 must see the real issue list");
        // The listener repeats its final script entry, so the dependency call
        // also gets 503; that is non-fatal and leaves blocked_by empty.
        assert!(
            first
                .iter()
                .any(|i| i.pagerank_score.is_some_and(|s| (s - 2.847).abs() < 0.001)),
            "tick 1 must merge PageRank, got {:?}",
            first.iter().map(|i| i.pagerank_score).collect::<Vec<_>>()
        );
        assert!(
            server
                .request_lines()
                .iter()
                .any(|line| line.contains("/api/v1/robot/ready")),
            "the healthy tick must call /robot/ready, got {:?}",
            server.request_lines()
        );

        // Second tick: Gitea is now failing closed and answers the issue list
        // with 503 as well. The tracker must serve the cached ready set instead
        // of reporting no work.
        {
            let mut backoff = tracker.robot_ready_backoff.lock().unwrap();
            backoff.retry_after = Some(Instant::now() + Duration::from_secs(30));
        }

        let cached = tracker.fetch_candidate_issues().await.unwrap();
        assert!(
            !cached.is_empty(),
            "a fail-closed Gitea must not be reported as no work"
        );
        let ids: Vec<String> = cached.iter().map(|i| i.id.clone()).collect();
        assert!(ids.contains(&"42".to_string()), "cached ids were {ids:?}");
        assert!(ids.contains(&"99".to_string()), "cached ids were {ids:?}");
        assert!(cached.iter().all(|i| i.pagerank_score.is_some()));
    }

    // A 503 issue list with cached work must not be reported as no work, even
    // when the orchestrator is not inside a backoff window yet.
    #[tokio::test]
    async fn candidate_fetch_serves_cache_when_issue_list_fails_closed() {
        let server = TestHttpServer::start(vec![ScriptedResponse::service_unavailable(
            "READY_FAIL_CLOSED: blocker lookup failed",
        )])
        .await;
        let tracker = tracker_for(&server);
        {
            let mut cache = tracker.robot_ready_cache.lock().unwrap();
            cache.scores.insert("42".to_string(), 2.847);
            cache.scores.insert("99".to_string(), 0.15);
            cache.populated = true;
        }

        let cached = tracker.fetch_candidate_issues().await.unwrap();
        assert_eq!(cached.len(), 2, "the cached ready set must be served");
        assert!(cached.iter().all(|i| i.pagerank_score.is_some()));
        assert_eq!(
            server.request_count(),
            1,
            "the failing issue list must short-circuit after one request"
        );
    }

    // With no cached state, a 503 issue list remains an error so the
    // orchestrator retries rather than silently skipping dispatch forever.
    #[tokio::test]
    async fn candidate_fetch_without_cache_reports_503_as_error() {
        let server = TestHttpServer::start(vec![ScriptedResponse::service_unavailable(
            "READY_FAIL_CLOSED: blocker lookup failed",
        )])
        .await;
        let tracker = tracker_for(&server);

        let err = tracker
            .fetch_candidate_issues()
            .await
            .expect_err("no cache means the caller must see the failure");
        match err {
            SymphonyError::Tracker { message, .. } => {
                assert!(message.contains("503"), "message was: {message}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    // Existing behaviour kept: a 503 from /robot/ready alone (issue list fine)
    // leaves the issue list intact and dispatchable.
    #[tokio::test]
    async fn candidate_fetch_with_ready_503_keeps_issue_list() {
        let server = TestHttpServer::start(vec![
            ScriptedResponse::json(200, &issues_body()),
            ScriptedResponse::json(200, "[]"),
            ScriptedResponse::service_unavailable("READY_FAIL_CLOSED: claim query failed"),
        ])
        .await;
        let tracker = tracker_for(&server);

        let issues = tracker.fetch_candidate_issues().await.unwrap();
        assert_eq!(
            issues.len(),
            1,
            "the issue list must survive a /robot/ready 503"
        );
        assert_eq!(issues[0].identifier, "testowner/testrepo#7");
        assert!(issues[0].pagerank_score.is_none());
    }
}
