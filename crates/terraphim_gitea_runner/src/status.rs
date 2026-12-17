//! Single-writer commit-status helper (Gitea REST `statuses` API).
//!
//! Deduplicates acknowledged transitions per repository, SHA and context. The native lane
//! (`terraphim-native/<job>`) and the interim ADF lane (`adf/build`) never write
//! the same context. Used for both the native status and the optional legacy
//! `adf/build` mirror during migration.

use crate::{Result, RunnerError};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;

type Destination = (String, String, String, String);
type Delivery = Arc<AsyncMutex<Option<StatusState>>>;

/// Commit-status state strings accepted by Gitea.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusState {
    Pending,
    Success,
    Failure,
    Error,
}

impl StatusState {
    fn as_str(self) -> &'static str {
        match self {
            StatusState::Pending => "pending",
            StatusState::Success => "success",
            StatusState::Failure => "failure",
            StatusState::Error => "error",
        }
    }
}

/// Posts commit statuses, deduplicating identical `(sha, context, state)` posts.
pub struct SingleStatusWriter {
    base_url: String,
    token: String,
    http: reqwest::Client,
    seen: Mutex<HashMap<Destination, Delivery>>,
}

impl SingleStatusWriter {
    /// Create a writer for the given Gitea instance + API token.
    pub fn new(instance_url: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            base_url: instance_url.into().trim_end_matches('/').to_string(),
            token: token.into(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .build()
                .expect("failed to build status client"),
            seen: Mutex::new(HashMap::new()),
        }
    }

    /// Reuse transport, but never a prior assignment's view of remote state.
    pub(crate) fn for_assignment(&self) -> Self {
        Self {
            base_url: self.base_url.clone(),
            token: self.token.clone(),
            http: self.http.clone(),
            seen: Mutex::default(),
        }
    }

    /// Post a commit status. No-ops if the same `(sha, context)` was already set
    /// to the same `state`.
    pub async fn post(
        &self,
        owner: &str,
        repo: &str,
        sha: &str,
        state: StatusState,
        context: &str,
        description: &str,
    ) -> Result<()> {
        // Never hold the map lock over I/O. Serialize only competing transitions
        // for this destination; each writer already has its own token scope.
        let destination = (owner.into(), repo.into(), sha.into(), context.into());
        let delivery = {
            let mut seen = self.seen.lock().unwrap();
            seen.entry(destination).or_default().clone()
        };
        let mut confirmed = delivery.lock().await;
        if *confirmed == Some(state) {
            return Ok(());
        }
        // A timeout, cancellation or fallback writer can leave the remote in a
        // different state. Do not infer success from the previous transition.
        *confirmed = None;
        let url = format!(
            "{}/api/v1/repos/{}/{}/statuses/{}",
            self.base_url, owner, repo, sha
        );
        let body = serde_json::json!({
            "state": state.as_str(),
            "context": context,
            "description": description.chars().take(140).collect::<String>(),
        });
        let resp = self
            .http
            .post(&url)
            .header("authorization", format!("token {}", self.token))
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| RunnerError::Protocol(format!("set status: {e}")))?;
        if !resp.status().is_success() {
            return Err(RunnerError::Protocol(format!(
                "set status: HTTP {}",
                resp.status()
            )));
        }
        *confirmed = Some(state);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::StatusCode, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn only_acknowledged_transitions_are_suppressed() {
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let observed = Arc::new(Mutex::new(Vec::new()));
        let records = observed.clone();
        let app = Router::new().route(
            "/api/v1/repos/{owner}/{repo}/statuses/{sha}",
            post(
                move |uri: axum::http::Uri,
                      headers: axum::http::HeaderMap,
                      axum::Json(body): axum::Json<serde_json::Value>| {
                    assert_eq!(headers["authorization"], "token local");
                    records.lock().unwrap().push((
                        uri.path().to_owned(),
                        body["state"].as_str().unwrap().to_owned(),
                        body["context"].as_str().unwrap().to_owned(),
                    ));
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    async move {
                        match n {
                            0 | 2 => StatusCode::FORBIDDEN,
                            _ => StatusCode::CREATED,
                        }
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let writer = SingleStatusWriter::new(
            format!("http://{}", listener.local_addr().unwrap()),
            "local",
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let pending = || writer.post("org", "repo", "sha", StatusState::Pending, "build", "");
        let success = || writer.post("org", "repo", "sha", StatusState::Success, "build", "");
        assert!(pending().await.is_err());
        let (a, b) = tokio::join!(pending(), pending());
        a.unwrap();
        b.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2);
        assert!(success().await.is_err());
        pending().await.unwrap();
        success().await.unwrap();
        success().await.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 5);
        for (owner, repo, sha, context) in [
            ("org", "other", "sha", "build"),
            ("fork", "repo", "sha", "build"),
            ("org", "repo", "new", "build"),
            ("org", "repo", "sha", "adf/build"),
        ] {
            writer
                .post(owner, repo, sha, StatusState::Success, context, "")
                .await
                .unwrap();
        }
        assert_eq!(count.load(Ordering::SeqCst), 9);
        for state in [StatusState::Failure, StatusState::Success] {
            writer
                .for_assignment()
                .post("org", "repo", "sha", state, "build", "")
                .await
                .unwrap();
        }
        let log = observed.lock().unwrap();
        assert_eq!(log.len(), 11);
        assert_eq!(log[5].0, "/api/v1/repos/org/other/statuses/sha");
        assert_eq!(log[6].0, "/api/v1/repos/fork/repo/statuses/sha");
        assert_eq!(log[7].0, "/api/v1/repos/org/repo/statuses/new");
        assert_eq!(log[8].2, "adf/build");
        assert_eq!(log[9].1, "failure");
        assert_eq!(log[10].1, "success");
        server.abort();
    }
}
