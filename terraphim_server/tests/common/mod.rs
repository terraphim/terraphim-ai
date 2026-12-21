//! Shared integration-test helpers for `terraphim_server`.
//!
//! Every integration test that boots the live Axum server via
//! [`terraphim_server::axum_server`] must wait for readiness through
//! [`wait_for_server_ready`] **before** issuing any other request. This
//! replaces the previous mix of blind `sleep(3s)` startup waits (which raced
//! the router and caused flaky failures such as the port-8085
//! `test_default_role_ripgrep_integration`) and the four divergent private
//! poll loops that had silently drifted apart in budget and interval.
//!
//! Replaces the readiness logic requested by issue #2998.

use std::net::SocketAddr;
use std::time::Duration;

/// Interval between readiness probes.
///
/// 250ms gives sub-second happy-path startup detection while keeping the
/// request rate trivial on the router.
pub const READY_PROBE_INTERVAL: Duration = Duration::from_millis(250);

/// Maximum number of readiness probes before giving up.
///
/// 120 attempts at 250ms = a ≈30s wall-clock worst case. This is strictly
/// more generous than every prior private copy (5s / 5s / 5s / 30s) so it
/// cannot regress any test while tolerating contended CI runners.
#[allow(dead_code)]
pub const READY_PROBE_MAX_ATTEMPTS: u32 = 120;

/// Poll `GET /health` on `address` until it responds HTTP 200.
///
/// Panics with a descriptive message once the readiness budget
/// ([`READY_PROBE_MAX_ATTEMPTS`] × [`READY_PROBE_INTERVAL`]) is exhausted,
/// so a server that fails to boot surfaces as an immediate, attributed test
/// failure rather than a cascade of mysterious request errors.
///
/// Use this at the top of every integration test that starts the server,
/// instead of a fixed `sleep`, so startup timing can never race the
/// assertions. This is the contract requested by issue #2998.
#[allow(dead_code)]
pub async fn wait_for_server_ready(address: SocketAddr) {
    wait_for_server_ready_with_budget(address, READY_PROBE_MAX_ATTEMPTS, READY_PROBE_INTERVAL).await
}

/// Configurable variant for callers that need to bound the probe budget
/// (e.g. a fast-failing self-test of this helper).
pub async fn wait_for_server_ready_with_budget(
    address: SocketAddr,
    max_attempts: u32,
    interval: Duration,
) {
    let client = terraphim_service::http_client::create_default_client()
        .expect("Failed to create HTTP client");
    let health_url = format!("http://{address}/health");

    for attempt in 0..max_attempts {
        match client.get(&health_url).send().await {
            Ok(response) if response.status() == 200 => return,
            _ => {
                if attempt + 1 < max_attempts {
                    tokio::time::sleep(interval).await;
                }
            }
        }
    }

    let budget_secs = max_attempts as f64 * interval.as_secs_f64();
    panic!(
        "Server at {address} did not report ready via GET /health \
         after {max_attempts} attempts (≈{budget_secs:.1}s budget). \
         Ensure `axum_server` is spawned before waiting for readiness."
    );
}

/// The temporary host an in-process test server runs on: its own settings
/// file, plain-file store and shared role selection, so a test never reads the
/// settings of the person running it (a 1.x `sqlite` or `dashmap` profile is a
/// start-up error in 3.0) and never writes their `~/.terraphim` (ADR-3756
/// revision 2: the server writes the role selection to its data directory).
#[allow(dead_code)]
pub struct HermeticHost {
    /// The settings directory (`TERRAPHIM_SETTINGS_PATH`).
    pub settings_dir: std::path::PathBuf,
    /// `default_data_path`: the store is `<data>/store`, the selection
    /// `<data>/selection`.
    pub data_dir: std::path::PathBuf,
    /// The real HOME, and its Terraphim directories as they were before the
    /// first server of this test binary started.
    real_home: std::path::PathBuf,
    real_home_before: HomeManifest,
}

/// Path (relative to HOME) to file content digest, for every entry under
/// `~/.terraphim` and `~/.config/terraphim`. Directories map to `None`.
type HomeManifest = std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>>;

/// Points every storage and selection lookup in this process at a temporary
/// host, once, and returns it. Call it first in every test that starts the
/// server in-process or builds a `ConfigState` (both open storage), before
/// anything reads `TERRAPHIM_SETTINGS_PATH`.
#[allow(dead_code)]
pub fn use_hermetic_settings() -> &'static HermeticHost {
    static HOST: std::sync::OnceLock<HermeticHost> = std::sync::OnceLock::new();
    HOST.get_or_init(|| {
        let real_home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let real_home_before = home_manifest(&real_home);
        let root = tempfile::Builder::new()
            .prefix("terraphim_server_test_host")
            .tempdir()
            .expect("test host tempdir")
            .keep();
        let settings_dir = root.join("settings");
        let data_dir = root.join("data");
        std::fs::create_dir_all(&settings_dir).expect("settings dir");
        std::fs::write(
            settings_dir.join("settings.toml"),
            format!(
                "server_hostname = \"127.0.0.1:8000\"\n\
                 api_endpoint = \"http://127.0.0.1:8000/api\"\n\
                 initialized = true\n\
                 default_data_path = \"{data}\"\n\n\
                 [profiles.file]\ntype = \"file\"\nroot = \"{data}/store\"\n",
                data = data_dir.display()
            ),
        )
        .expect("write settings");
        // SAFETY: runs once, before this binary's first server or storage
        // use, and every caller goes through this OnceLock; the variable is
        // only read when storage or the selection is first opened.
        unsafe { std::env::set_var("TERRAPHIM_SETTINGS_PATH", &settings_dir) };
        HermeticHost {
            settings_dir,
            data_dir,
            real_home,
            real_home_before,
        }
    })
}

#[allow(dead_code)]
impl HermeticHost {
    /// Panics unless the real HOME's `~/.terraphim` and `~/.config/terraphim`
    /// are byte for byte as they were before this binary's first server
    /// started. Another process on the host that writes those directories
    /// at the same time would also trip it.
    pub fn assert_real_home_untouched(&self) {
        let now = home_manifest(&self.real_home);
        if now != self.real_home_before {
            let changed: Vec<_> = now
                .keys()
                .chain(self.real_home_before.keys())
                .filter(|k| now.get(*k) != self.real_home_before.get(*k))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            panic!(
                "the test wrote the real HOME ({}): changed entries {changed:?}",
                self.real_home.display()
            );
        }
    }
}

fn home_manifest(home: &std::path::Path) -> HomeManifest {
    use sha2::{Digest, Sha256};
    fn walk(home: &std::path::Path, dir: &std::path::Path, out: &mut HomeManifest) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = path.strip_prefix(home).unwrap_or(&path).to_path_buf();
            match entry.file_type() {
                Ok(t) if t.is_dir() => {
                    out.insert(rel, None);
                    walk(home, &path, out);
                }
                Ok(_) => {
                    let digest = std::fs::read(&path)
                        .map(|bytes| Sha256::digest(&bytes).to_vec())
                        .unwrap_or_else(|e| format!("unreadable: {e}").into_bytes());
                    out.insert(rel, Some(digest));
                }
                Err(_) => {}
            }
        }
    }
    let mut out = HomeManifest::new();
    for sub in [".terraphim", ".config/terraphim"] {
        walk(home, &home.join(sub), &mut out);
    }
    out
}
