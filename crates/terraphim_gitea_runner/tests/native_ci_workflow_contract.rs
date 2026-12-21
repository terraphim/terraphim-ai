//! Contract tests for the merge-authoritative `.gitea/workflows/native-ci.yml`
//! (Refs #3222 Tasks 1-3).
//!
//! Run 23137 failed because the workflow named a repository script directly and
//! the runner's policy rejected the literal first token before execution. These
//! tests pin the workflow file itself against the *same* planner the deployed
//! runner uses, so a step that the runner would reject can never be merged.
//!
//! No mocks: the real parser, the real embedded default policy, and -- for the
//! preflight -- a real `bash` process are used.

use std::path::PathBuf;
use std::process::Command;

use terraphim_gitea_runner::TaxonomyPlanner;
use terraphim_gitea_runner::policy::{CommandRoute, PolicyPlanner};
use terraphim_github_runner::parse_single_workflow_yaml;

/// Repository-root-relative path to the authoritative workflow.
fn workflow_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(".gitea/workflows/native-ci.yml")
}

fn workflow_yaml() -> String {
    let path = workflow_path();
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Every `run:` step in the authoritative workflow must compile under the same
/// embedded default policy the deployed runner loads. This is the regression
/// guard for run 23137.
#[tokio::test]
async fn native_ci_workflow_compiles_under_the_default_runner_policy() {
    let wf = parse_single_workflow_yaml(&workflow_yaml()).expect("native-ci.yml must parse");
    assert!(!wf.steps.is_empty(), "workflow must declare run: steps");

    // `rch_available = false` is the stricter of the two planner configurations
    // for acceptance purposes: it exercises the host route without rewriting.
    let plan = TaxonomyPlanner::default_policy(false)
        .compile(wf)
        .await
        .expect(
            "every native-ci step must be accepted by the embedded default policy; \
             invoke repository scripts as `bash ./scripts/<name>.sh`",
        );
    assert!(!plan.routes.is_empty());
}

/// Workspace Clippy must live only in the dedicated lint lane. native-ci
/// deliberately does not repeat it: the duplicate compile was measured as
/// redundant in #3730, while the independent branch-protection context remains
/// in native-clippy.
#[tokio::test]
async fn workspace_clippy_has_its_own_remote_compile_budget() {
    for lane in ["native-ci.yml", "native-clippy.yml"] {
        let yaml = std::fs::read_to_string(workflow_path().with_file_name(lane)).unwrap();
        // The deployed env-prefixed command uses the host's Cargo shim. Bare
        // Cargo exercises the explicit RCH rewrite with the same step environment.
        let bare_cargo = yaml.replace("CARGO_HTTP_TIMEOUT=600 cargo clippy", "cargo clippy");
        for (input, expected_route) in [
            (&yaml, CommandRoute::Host),
            (&bare_cargo, CommandRoute::Rch),
        ] {
            let plan = TaxonomyPlanner::default_policy(true)
                .compile(parse_single_workflow_yaml(input).unwrap())
                .await
                .unwrap();
            let mut lint_steps = 0;
            for (route, step) in plan.routes.iter().zip(&plan.workflow.steps) {
                let budget = step.environment.get("RCH_BUILD_TIMEOUT_SEC");
                if step.command.contains("cargo clippy --workspace") {
                    assert_eq!(*route, expected_route);
                    lint_steps += 1;
                    let seconds = budget
                        .expect("RCH needs a process-level compile budget")
                        .parse::<u32>()
                        .unwrap();
                    assert_eq!(seconds, 900, "{lane}");
                } else {
                    assert_eq!(budget, None, "unexpected compile budget on {}", step.name);
                }
            }
            let expected = if lane == "native-clippy.yml" { 1 } else { 0 };
            assert_eq!(lint_steps, expected, "{lane} workspace Clippy ownership");
        }
    }
}

/// The workflow must be dispatchable for exact-SHA verification and must cover
/// pull requests, so branch protection can require an observed PR-event context.
#[tokio::test]
async fn native_ci_workflow_declares_push_pull_request_and_dispatch_triggers() {
    let yaml = workflow_yaml();
    for trigger in ["push:", "pull_request:", "workflow_dispatch:"] {
        assert!(
            yaml.lines().any(|l| l.trim() == trigger),
            "native-ci.yml must declare the `{trigger}` trigger"
        );
    }
    assert!(
        !yaml.lines().any(|l| l.trim() == "tags-ignore:"),
        "native-ci.yml must not combine tags-ignore with a branch filter: Gitea's push \
         matcher only evaluates branch filters for branch refs, so `branches: [main]` \
         already excludes tag pushes, and adding a tag filter activates the paired \
         branch+tag matching path for no benefit (#3731)"
    );
}

/// A claimed job must be bounded at the Actions layer as well as by the runner,
/// so a hung step cannot sit until the server-side zombie timeout.
#[tokio::test]
async fn native_ci_workflow_declares_a_job_timeout() {
    let yaml = workflow_yaml();
    let declared = yaml
        .lines()
        .find_map(|l| l.trim().strip_prefix("timeout-minutes:"))
        .map(|v| {
            v.trim()
                .parse::<u64>()
                .expect("timeout-minutes must be an integer")
        })
        .expect("native-ci.yml must declare a job `timeout-minutes:` bound");
    assert!(
        declared > 0 && declared <= 180,
        "job timeout must be a bounded, non-zero number of minutes, got {declared}"
    );
}

/// `main` does not carry `scripts/check-tinyclaw-test-hermeticity.sh` -- it exists
/// only on the TinyClaw candidate refs. The preflight step must therefore succeed
/// on a ref where the script is absent instead of failing the merge gate.
///
/// This runs the step's *actual* command with a real `bash` in an empty
/// directory, so it proves behaviour rather than restating the YAML.
#[tokio::test]
async fn optional_preflight_step_succeeds_when_the_candidate_script_is_absent() {
    let wf = parse_single_workflow_yaml(&workflow_yaml()).expect("native-ci.yml must parse");
    let preflight = wf
        .steps
        .iter()
        .find(|s| s.command.contains("check-tinyclaw-test-hermeticity.sh"))
        .expect(
            "native-ci.yml must carry the optional hermeticity preflight step; \
             it is the candidate gate PR #3221 needs",
        );

    let empty = tempfile::tempdir().expect("temp dir");
    let out = Command::new("bash")
        .arg("-c")
        .arg(&preflight.command)
        .current_dir(empty.path())
        .output()
        .expect("spawn bash");
    assert!(
        out.status.success(),
        "preflight must be a no-op when the script is absent (exit {:?}); stderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The other half of the same contract: when the script *is* present (as on the
/// candidate SHA), the preflight must actually execute it and propagate failure.
/// A guard that silently swallows the real gate would be worse than no guard.
#[tokio::test]
async fn optional_preflight_step_runs_and_propagates_failure_when_the_script_is_present() {
    let wf = parse_single_workflow_yaml(&workflow_yaml()).expect("native-ci.yml must parse");
    let preflight = wf
        .steps
        .iter()
        .find(|s| s.command.contains("check-tinyclaw-test-hermeticity.sh"))
        .expect("preflight step");

    let dir = tempfile::tempdir().expect("temp dir");
    let scripts = dir.path().join("scripts");
    std::fs::create_dir_all(&scripts).expect("mkdir scripts");
    std::fs::write(
        scripts.join("check-tinyclaw-test-hermeticity.sh"),
        "#!/usr/bin/env bash\necho ran-hermeticity-check\nexit 3\n",
    )
    .expect("write stand-in script");

    let out = Command::new("bash")
        .arg("-c")
        .arg(&preflight.command)
        .current_dir(dir.path())
        .output()
        .expect("spawn bash");
    assert_eq!(
        out.status.code(),
        Some(3),
        "the preflight must run the script and propagate its exit code; stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("ran-hermeticity-check"),
        "the script must actually have been executed"
    );
}

/// The three native lanes must not run twice per PR commit, and a newer PR
/// commit must supersede the previous head's run (terraphim-ai#3711).
///
/// `push` is limited to `main`, because a PR branch is already covered by its
/// `pull_request` run. Pull request runs share one concurrency group per
/// workflow and PR and cancel in progress. Push and dispatch runs fall back to
/// their own `run_id`, so a later push to main never cancels an earlier one.
/// The group must name the workflow, because Gitea matches groups by
/// repository and group string only, and a shared group would let the lanes
/// cancel each other.
#[test]
fn native_lanes_run_push_on_main_only_and_supersede_pr_runs() {
    let workflows = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.gitea/workflows");
    for file in [
        "native-ci.yml",
        "native-clippy.yml",
        "native-firecracker.yml",
    ] {
        let path = workflows.join(file);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let doc: terraphim_yaml::Value =
            terraphim_yaml::from_str(&text).unwrap_or_else(|e| panic!("{file} must parse: {e}"));

        let on = doc
            .get("on")
            .unwrap_or_else(|| panic!("{file} has no `on`"));
        let branches: Vec<&str> = on
            .get("push")
            .and_then(|push| push.get("branches"))
            .and_then(terraphim_yaml::Value::as_sequence)
            .unwrap_or_else(|| panic!("{file}: `on.push.branches` must be declared"))
            .iter()
            .map(|b| b.as_str().expect("branch names are strings"))
            .collect();
        assert_eq!(branches, ["main"], "{file}: push must run on main only");
        assert!(
            on.get("push")
                .and_then(|push| push.get("tags-ignore"))
                .is_none(),
            "{file}: `branches: [main]` already excludes tag pushes in Gitea's \
             push matcher; tags-ignore must not be combined with a branch filter"
        );
        for trigger in ["pull_request", "workflow_dispatch"] {
            assert!(
                on.get(trigger).is_some(),
                "{file}: the `{trigger}` trigger must stay"
            );
        }

        let concurrency = doc
            .get("concurrency")
            .unwrap_or_else(|| panic!("{file}: workflow-level `concurrency` is required"));
        assert_eq!(
            concurrency
                .get("group")
                .and_then(terraphim_yaml::Value::as_str),
            Some(
                "${{ gitea.workflow }}-${{ gitea.event_name }}-${{ gitea.event.pull_request.number || gitea.run_id }}"
            ),
            "{file}: group must be per workflow, per event, per PR (or per run)"
        );
        assert_eq!(
            concurrency
                .get("cancel-in-progress")
                .and_then(terraphim_yaml::Value::as_str),
            Some("${{ gitea.event_name == 'pull_request' }}"),
            "{file}: only pull_request runs may cancel in progress"
        );
    }
}

/// The native-ci workflow names runner integration targets explicitly because
/// Cargo's `--tests` selector still includes the lib target (#3730). An
/// explicit list can silently rot when a test target is added or renamed, so
/// the workflow list must match the integration targets on disk exactly.
#[test]
fn native_ci_runner_integration_targets_match_disk() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workflow = std::fs::read_to_string(manifest.join("../../.gitea/workflows/native-ci.yml"))
        .expect("read native-ci.yml");

    let mut on_disk: Vec<String> = std::fs::read_dir(manifest.join("tests"))
        .expect("read tests dir")
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            name.strip_suffix(".rs").map(str::to_owned)
        })
        .collect();
    on_disk.sort();

    let mut in_workflow: Vec<String> = workflow
        .split_whitespace()
        .zip(workflow.split_whitespace().skip(1))
        .filter(|(flag, _)| *flag == "--test")
        .map(|(_, target)| target.to_owned())
        .collect();
    in_workflow.sort();
    in_workflow.dedup();

    assert_eq!(
        in_workflow, on_disk,
        "every integration target in crates/terraphim_gitea_runner/tests must be named \
         in native-ci.yml and vice versa; update both together"
    );
}
