//! Strict single-lease client for the isolated, networkless KG canary only.
use super::{CommandExecutor, CommandResult, ParsedWorkflow};
use crate::{GitHubRunnerError, Result, Session, SnapshotId, VmProvider};
use async_trait::async_trait;
use serde::Deserialize;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use uuid::Uuid;

pub(super) const FAILURE: &str = "test manifest::tests::load_fixture_toml ... FAILED (101)";
const BUILD: &str = "bash kg-step build";
const TEST: &str = "bash kg-step test";
fn invalid() -> GitHubRunnerError {
    GitHubRunnerError::Internal("invalid or uncertain KG checkpoint operation".into())
}

/// Only this exact workflow and lease can opt the test step into a single replay.
pub(super) fn retry_policy(
    workflow: &ParsedWorkflow,
    session: &Session,
) -> Result<super::checkpoint::SingleRetry<'static>> {
    if session.vm_type != "kg-canary"
        || session.vm_id.is_empty()
        || !session.snapshots.is_empty()
        || !workflow.setup_commands.is_empty()
        || !workflow.cleanup_commands.is_empty()
        || !workflow.environment.is_empty()
        || !workflow.cache_paths.is_empty()
        || workflow.steps.len() != 2
        || !workflow.steps.iter().zip([BUILD, TEST]).all(|(s, cmd)| {
            s.command == cmd
                && s.working_dir == "/workspace"
                && !s.continue_on_error
                && s.timeout_seconds == 1800
        })
    {
        return Err(invalid());
    }
    Ok(super::checkpoint::SingleRetry::new(
        (1, TEST),
        (101, FAILURE),
        format!("{}:build", session.vm_id),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    lease: String,
    seq: u8,
    action: String,
    exit_code: u8,
    checkpoint: Option<String>,
    diagnostic: String,
}
impl Reply {
    fn check(&self, lease: &str, seq: u8, action: &str) -> Result<()> {
        let expected = matches!(action, "capture" | "restore").then(|| format!("{lease}:build"));
        let verified = match (action, self.exit_code) {
            ("test", 101) => {
                self.diagnostic == "test manifest::tests::load_fixture_toml ... FAILED"
            }
            ("test", 0) => {
                self.diagnostic
                    .starts_with("test result: ok. 11 passed; 0 failed;")
                    && self.diagnostic.lines().count() == 1
            }
            _ => self.diagnostic.is_empty(),
        };
        if !verified
            || self.lease != lease
            || self.seq != seq
            || self.action != action
            || self.checkpoint != expected
            || !(self.exit_code == 0 || (seq == 3 && action == "test" && self.exit_code == 101))
        {
            return Err(invalid());
        }
        Ok(())
    }
}
/// Neither commands nor caller-specified disk paths cross this API.
pub struct KgClient {
    http: reqwest::Client,
    endpoint: String,
    token: String,
    lease: String,
    seq: Mutex<Option<u8>>,
}
impl KgClient {
    pub fn new(url: &str, token: String, lease: String) -> Result<Self> {
        let port = url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|p| *p != 0)
            .ok_or_else(invalid)?;
        if url != format!("http://127.0.0.1:{port}")
            || token.len() != 43
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || !Uuid::parse_str(&lease).is_ok_and(|id| !id.is_nil() && id.to_string() == lease)
        {
            return Err(invalid());
        }
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .http1_only()
            .pool_max_idle_per_host(0)
            .timeout(Duration::from_secs(200))
            .build()
            .map_err(|_| invalid())?;
        Ok(Self {
            http,
            endpoint: format!("{url}/internal/kg/v1/sessions/{lease}/step"),
            token,
            lease,
            seq: Mutex::new(Some(0)),
        })
    }
    async fn call(&self, id: &str, action: &str) -> Result<Reply> {
        if id != self.lease {
            return Err(invalid());
        }
        let mut guard = self.seq.lock().await;
        // A timeout, cancellation, or invalid response permanently consumes this client.
        let seq = guard.take().ok_or_else(invalid)?;
        let response = self
            .http
            .post(&self.endpoint)
            .bearer_auth(&self.token)
            .json(&serde_json::json!({"action":action,"seq":seq}))
            .send()
            .await
            .map_err(|_| invalid())?;
        if response.status() != reqwest::StatusCode::OK
            || !matches!(response.content_length(), Some(1..=1024))
        {
            return Err(invalid());
        }
        let reply = response.json::<Reply>().await.map_err(|_| invalid())?;
        reply.check(id, seq, action)?;
        if action != "release" {
            *guard = seq.checked_add(1);
        }
        Ok(reply)
    }
}
#[async_trait]
impl VmProvider for KgClient {
    async fn allocate(&self, vm_type: &str) -> Result<(String, Duration)> {
        if vm_type != "kg-canary" {
            return Err(invalid());
        }
        let start = Instant::now();
        self.call(&self.lease, "allocate").await?;
        Ok((self.lease.clone(), start.elapsed()))
    }
    async fn release(&self, id: &str) -> Result<()> {
        self.call(id, "release").await.map(|_| ())
    }
}
#[async_trait]
impl CommandExecutor for KgClient {
    async fn execute(
        &self,
        s: &Session,
        cmd: &str,
        _: Duration,
        dir: &str,
    ) -> Result<CommandResult> {
        if dir != "/workspace" {
            return Err(invalid());
        }
        let action = match cmd {
            BUILD => "build",
            TEST => "test",
            _ => return Err(invalid()),
        };
        let start = Instant::now();
        let result = self.call(&s.vm_id, action).await?;
        let (stdout, stderr) = match (action, result.exit_code) {
            ("build", 0) => ("warm build verified", ""),
            ("test", 0) => (result.diagnostic.as_str(), ""),
            ("test", 101) => ("", FAILURE),
            _ => return Err(invalid()),
        };
        Ok(CommandResult {
            exit_code: result.exit_code.into(),
            stdout: stdout.into(),
            stderr: stderr.into(),
            duration: start.elapsed(),
        })
    }
    async fn create_snapshot(&self, s: &Session, _: &str) -> Result<SnapshotId> {
        self.call(&s.vm_id, "capture")
            .await?
            .checkpoint
            .map(SnapshotId)
            .ok_or_else(invalid)
    }
    async fn rollback(&self, s: &Session, id: &SnapshotId) -> Result<()> {
        if id.0 != format!("{}:build", self.lease) {
            return Err(invalid());
        }
        self.call(&s.vm_id, "restore").await.map(|_| ())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_substitution_missing_status_and_second_failure() {
        let mut r = Reply {
            lease: "a".into(),
            seq: 3,
            action: "test".into(),
            exit_code: 101,
            checkpoint: None,
            diagnostic: "test manifest::tests::load_fixture_toml ... FAILED".into(),
        };
        assert!(r.check("a", 3, "test").is_ok());
        assert!(r.check("b", 3, "test").is_err());
        r.diagnostic.clear();
        assert!(r.check("a", 3, "test").is_err());
        r.diagnostic = "test manifest::tests::load_fixture_toml ... FAILED".into();
        r.seq = 5;
        assert!(r.check("a", 5, "test").is_err());
        r.exit_code = 0;
        r.diagnostic.clear();
        r.action = "restore".into();
        assert!(r.check("a", 5, "restore").is_err());
        assert!(serde_json::from_str::<Reply>(r#"{"seq":3,"action":"test","lease":"a"}"#).is_err());
    }
    #[test]
    fn rejects_nonlocal_or_redirectable_endpoints() {
        for url in [
            "https://example.org",
            "http://127.0.0.1:3000/path",
            "http://127.0.0.1:80@other",
        ] {
            assert!(KgClient::new(url, "a".repeat(43), Uuid::new_v4().to_string()).is_err());
        }
    }
}
