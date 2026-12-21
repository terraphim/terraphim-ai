//! # Terraphim Native Gitea Runner (#1910 Milestone 1)
//!
//! A native Gitea Actions runner that speaks Gitea's `RunnerService` Connect-RPC
//! protocol directly (JSON wire) and executes jobs under a Terraphim
//! [`PolicyPlanner`](policy::PolicyPlanner) which routes each step to the host or
//! through `rch` (sccache-backed). Execution reuses the
//! [`terraphim_github_runner`] session/executor stack (host-only in M1).
//!
//! ## Lanes
//! This runner is the *native* CI lane. During migration the *interim* ADF
//! `build-runner-llm` lane writes `adf/build`; this runner writes
//! `terraphim-native/<job>`. A coexistence guard ([`config::RunnerConfig::active_repos`])
//! ensures exactly one lane runs per repo.
//!
//! ## Modules
//! - [`types`] -- Connect-JSON wire structs for the RunnerService surface.
//! - [`client`] -- [`client::GiteaRunnerClient`] over reqwest.
//! - [`state`] -- persisted runner identity (`.runner`).
//! - [`config`] -- [`config::RunnerConfig`].
//! - [`policy`] -- command allowlist + host/rch routing.
//! - [`build_md`] -- compile a repo `BUILD.md` into a `ParsedWorkflow`.
//! - [`checkout`] -- check out the target repo at the task's sha before build.
//! - [`workflow_payload`] -- decode a Gitea `WorkflowPayload` into a `ParsedWorkflow`.
//! - [`local_fc`] -- run a job in a local microVM through `fcctl ci run --json`.
//! - [`logs`] -- `UpdateLog` batching with monotonic ack.
//! - [`status`] -- single-writer commit-status helper.
//! - [`task_worker`] -- end-to-end task execution.
//! - [`poller`] -- the fetch/dispatch loop.

// The `fault-injection` feature compiles a public, synchronous callback into
// the journal's durability path (`task_journal::fault_injection`). The seam
// compiles only with `debug_assertions` and (`test` or this feature). Only this
// crate's own dev-dependency enables the feature, and resolver 2 keeps it out
// of normal builds. Cargo cannot restrict a feature to test builds, so the
// feature without debug assertions is a compile error here: the default
// release profile refuses it. A profile that deliberately turns debug
// assertions on and selects the feature would carry the seam; that is a
// deliberate opt-in, not a supported configuration.
#[cfg(all(feature = "fault-injection", not(debug_assertions)))]
compile_error!("fault-injection is for tests only; it must not be enabled in a release build");

pub mod actions;
pub mod build_md;
pub mod checkout;
pub mod client;
pub mod config;
pub mod local_fc;
pub mod logs;
pub mod policy;
pub mod poller;
pub mod state;
pub mod status;
pub mod task_journal;
pub mod task_worker;
pub mod taxonomy_policy;
pub mod types;
pub mod workflow_payload;

pub use config::{LocalFcConfig, RunnerConfig, VmMode};
pub use policy::{CommandRoute, ExecutionPlan, PolicyPlanner, TrustLevel};
pub use state::RunnerState;
pub use taxonomy_policy::TaxonomyPlanner;

/// Errors surfaced by the native runner.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    /// A Gitea RunnerService RPC failed.
    #[error("gitea protocol error: {0}")]
    Protocol(String),
    /// Local runner state could not be read/written.
    #[error("runner state error: {0}")]
    State(String),
    /// A workflow payload could not be compiled into an execution plan.
    #[error("workflow compile error: {0}")]
    Compile(String),
    /// Terraphim policy rejected a command before execution.
    #[error("policy rejected command: {0}")]
    PolicyRejected(String),
    /// Execution via the reused github_runner stack failed.
    #[error("execution error: {0}")]
    Execution(String),
    /// The target repository could not be materialised at the task's commit.
    ///
    /// This is fail-closed: a build must never run against a working tree that
    /// is not the commit under test, so a checkout failure terminalizes the task
    /// rather than degrading to the bare checkout root (Refs #3222).
    #[error("checkout failed: {0}")]
    Checkout(String),
    /// Gitea cancelled the claimed task while the runner held it.
    ///
    /// The server reports this in the `UpdateTask` response. The worker stops
    /// the workflow, so its process group is killed, and concludes the task as
    /// `RESULT_CANCELLED` instead of running it to completion (Refs #3724).
    #[error("task {0} was cancelled by the server")]
    Cancelled(i64),
}

/// Convenience result alias.
pub type Result<T> = std::result::Result<T, RunnerError>;

#[cfg(test)]
#[test]
fn native_ci_workflow_declares_targeted_package_default_policy_tests() {
    let workflow_yaml = include_str!("../../../.gitea/workflows/native-ci.yml");
    let wf = terraphim_github_runner::parse_single_workflow_yaml(workflow_yaml)
        .expect("native-ci.yml must parse");
    let commands: Vec<&str> = wf.steps.iter().map(|s| s.command.as_str()).collect();

    let count = |needle: &str| commands.iter().copied().filter(|c| *c == needle).count();

    assert_eq!(
        count(
            "CARGO_PROFILE_TEST_DEBUG=0 CARGO_HTTP_TIMEOUT=600 cargo test --workspace --offline --lib --no-fail-fast"
        ),
        1
    );
    assert_eq!(
        count(
            "CARGO_PROFILE_TEST_DEBUG=0 CARGO_HTTP_TIMEOUT=600 cargo test -p terraphim_gitea_runner --offline --test live_tls --test local_fc_credentials --test local_firecracker --test native_ci_workflow_contract --test poller_reliability --test protocol_smoke --test seeded_faults --test step_timeout_cgroup_cleanup --test task_context_environment --test task_heartbeat --test task_terminalization --test watchdog --no-fail-fast -- --test-threads=1"
        ),
        1
    );
    assert_eq!(
        count(
            "CARGO_PROFILE_TEST_DEBUG=0 CARGO_HTTP_TIMEOUT=600 CARGO_REGISTRIES_TERRAPHIM_INDEX=sparse+https://git.terraphim.cloud/api/packages/terraphim/cargo/ cargo test -p terraphim_llm_runner --offline --no-fail-fast"
        ),
        1
    );

    let mut direct_cargo_test_lines = Vec::new();
    for step in &wf.steps {
        for command_line in step.command.lines() {
            let line = crate::policy::strip_env_assignments(command_line);
            let mut tokens = line.split_whitespace();
            if tokens.next() == Some("cargo") && tokens.next() == Some("test") {
                direct_cargo_test_lines.push(line);
                assert!(
                    command_line
                        .split_whitespace()
                        .take_while(|token| !token.starts_with("cargo"))
                        .any(|token| token == "CARGO_PROFILE_TEST_DEBUG=0"),
                    "native CI cargo-test step must disable test-profile debug symbols: {command_line}"
                );
                assert!(
                    !step.continue_on_error,
                    "native CI cargo-test failure must propagate: {command_line}"
                );
                let remaining: Vec<&str> = tokens.collect();
                for forbidden in ["--tests", "--all-targets", "--ignored", "--include-ignored"] {
                    assert!(
                        !remaining.contains(&forbidden),
                        "native CI cargo-test step must not include {forbidden}: {line}"
                    );
                }
            }
        }
    }

    assert_eq!(
        direct_cargo_test_lines,
        [
            "cargo test --workspace --offline --lib --no-fail-fast",
            "cargo test -p terraphim_gitea_runner --offline --test live_tls --test local_fc_credentials --test local_firecracker --test native_ci_workflow_contract --test poller_reliability --test protocol_smoke --test seeded_faults --test step_timeout_cgroup_cleanup --test task_context_environment --test task_heartbeat --test task_terminalization --test watchdog --no-fail-fast -- --test-threads=1",
            "cargo test -p terraphim_llm_runner --offline --no-fail-fast",
        ]
    );
}

#[cfg(test)]
#[test]
fn default_tls_provider_prefers_x25519mlkem768() {
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    assert_eq!(
        provider.kx_groups[0].name(),
        rustls::NamedGroup::X25519MLKEM768
    );
}
