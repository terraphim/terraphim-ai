//! Runner configuration.

use std::path::PathBuf;
use std::time::Duration;

/// VM execution mode for build steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VmMode {
    /// Run commands directly on the host (today's behaviour; fail-open default).
    #[default]
    Host,
    /// Run commands inside ephemeral Firecracker microVMs via fcctl-web.
    Firecracker,
}

impl VmMode {
    /// Parse from an environment variable string (case-insensitive).
    pub fn from_env_str(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "firecracker" | "fc" | "vm" => VmMode::Firecracker,
            _ => VmMode::Host,
        }
    }
}

/// Configuration for the native Gitea runner daemon.
#[derive(Debug, Clone)]
pub struct RunnerConfig {
    /// Gitea instance base URL, e.g. `https://git.terraphim.cloud`.
    pub instance_url: String,
    /// Org the runner is registered against (org-scoped registration).
    pub org: String,
    /// Registration token (from `op`); only needed on first registration.
    pub registration_token: Option<String>,
    /// Path to the persisted `.runner` state file.
    pub state_file: PathBuf,
    /// Labels advertised to Gitea (dedicated, e.g. `["terraphim-native"]`).
    pub labels: Vec<String>,
    /// Poll interval for `FetchTask`.
    pub poll_interval: Duration,
    /// Coexistence allowlist: only these repo names are executed during
    /// migration (empty = accept all the runner is offered). Guards against
    /// double-execution with the interim ADF lane.
    pub active_repos: Vec<String>,
    /// Optional legacy commit-status mirror (e.g. `adf/build`) posted alongside
    /// the native result during migration. `None` disables the mirror.
    pub legacy_status_mirror: Option<LegacyStatusMirrorConfig>,
    /// API token for native commit-status posts when the per-job `github.token`
    /// lacks `statuses` scope (common on private repos). Set via
    /// `RUNNER_STATUS_TOKEN` or `GITEA_TOKEN`. `None` falls back to job token only.
    pub status_token: Option<String>,
    /// Timeout applied to each HTTP request to the Gitea RunnerService.
    /// A hung `FetchTask` call is aborted after this duration rather than
    /// blocking the poll loop indefinitely.
    pub http_request_timeout: Duration,
    /// Belt-and-suspenders timeout wrapping only the pre-claim `FetchTask`
    /// request. It must never cancel an already-claimed task's worker lifecycle.
    /// Should exceed `http_request_timeout` so reqwest's own timeout fires first;
    /// defaults to `2 x http_request_timeout`.
    pub poll_timeout: Duration,
    /// Directory containing `command_policy.md` for the taxonomy-driven
    /// command allowlist. If `None`, the embedded default policy is used.
    pub taxonomy_dir: Option<PathBuf>,
    /// VM execution mode: `Host` (default, fail-open) or `Firecracker`.
    pub vm_mode: VmMode,
    /// Isolated KG checkpoint fixture; never enabled by workflow input.
    pub kg_checkpoints: bool,
    /// fcctl-web base URL when `vm_mode == Firecracker`.
    pub fcctl_url: String,
    /// VM type to allocate from fcctl-web (must exist in images.yaml).
    pub fcctl_vm_type: String,
}

/// Configuration for the optional legacy commit-status mirror.
#[derive(Debug, Clone)]
pub struct LegacyStatusMirrorConfig {
    /// Gitea API token used to POST commit statuses.
    pub token: String,
    /// Status context to write (e.g. `adf/build`).
    pub context: String,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            instance_url: "https://git.terraphim.cloud".to_string(),
            org: "terraphim".to_string(),
            registration_token: None,
            state_file: PathBuf::from(".runner"),
            labels: vec!["terraphim-native".to_string()],
            poll_interval: Duration::from_secs(3),
            active_repos: Vec::new(),
            legacy_status_mirror: None,
            status_token: None,
            http_request_timeout: Duration::from_secs(30),
            poll_timeout: Duration::from_secs(60),
            taxonomy_dir: None,
            vm_mode: VmMode::Host,
            kg_checkpoints: false,
            fcctl_url: "http://127.0.0.1:8080".to_string(),
            fcctl_vm_type: "rust-ci".to_string(),
        }
    }
}

impl RunnerConfig {
    /// Whether this runner should execute work for `repo` (coexistence guard).
    pub fn accepts_repo(&self, repo: &str) -> bool {
        self.active_repos.is_empty() || self.active_repos.iter().any(|r| r == repo)
    }
}

/// Gitea requires a literal loopback HTTP endpoint with a private URL prefix.
/// Reject DNS names, credentials, queries and non-canonical paths rather than resolving them.
pub fn kg_loopback_endpoint(url: &str) -> bool {
    let Some((authority, prefix)) = url.strip_prefix("http://").and_then(|s| s.split_once('/'))
    else {
        return false;
    };
    authority
        .parse::<std::net::SocketAddr>()
        .is_ok_and(|a| a.ip().is_loopback() && a.port() != 0)
        && !prefix.is_empty()
        && prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// fcctl may instead use a dedicated loopback port without a path prefix.
pub fn kg_fcctl_endpoint(url: &str) -> bool {
    kg_loopback_endpoint(url)
        || url
            .strip_prefix("http://")
            .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
            .is_some_and(|a| a.ip().is_loopback() && a.port() != 0)
}

/// Both registration and persisted identity must describe the dedicated canary alone.
pub fn kg_labels(labels: &[String]) -> bool {
    matches!(labels, [label] if label == "terraphim-fc-canary")
}

#[cfg(test)]
mod kg_gate_tests {
    use super::*;
    #[test]
    fn only_literal_loopback_fixture_endpoints() {
        for good in [
            "http://127.0.0.1:1234/fixture_x",
            "http://[::1]:1234/fixture-x",
        ] {
            assert!(kg_loopback_endpoint(good));
        }
        for bad in [
            "http://127.0.0.1:42",
            "http://localhost:42/key",
            "http://127.0.0.1:42@elsewhere/key",
            "http://192.0.2.1:42/key",
            "http://127.0.0.1:42/../x",
            "http://127.0.0.1:42/key?token=x",
        ] {
            assert!(!kg_loopback_endpoint(bad));
        }
    }
    #[test]
    fn bare_loopback_is_fcctl_only() {
        let bare = "http://127.0.0.1:41001";
        assert!(kg_fcctl_endpoint(bare));
        assert!(!kg_loopback_endpoint(bare));
        assert!(!kg_fcctl_endpoint("http://192.0.2.1:41001"));
        assert!(!kg_fcctl_endpoint("http://localhost:41001"));
    }
    #[test]
    fn only_solo_canary_label() {
        let label = "terraphim-fc-canary".to_owned();
        assert!(kg_labels(std::slice::from_ref(&label)));
        assert!(!kg_labels(&[]));
        assert!(!kg_labels(&[label, "terraphim-native".into()]));
        assert!(!RunnerConfig::default().kg_checkpoints);
    }
}
