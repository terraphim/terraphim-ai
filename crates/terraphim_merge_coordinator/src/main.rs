//! merge-coordinator binary entry (#1805).
//!
//! Cron-invoked. Reads env GITEA_URL + GITEA_TOKEN, evaluates open
//! PRs in OWNER/REPO (default terraphim/terraphim-ai), merges
//! mergeable ones, auto-closes Fixes #N. Exit codes: 0 success,
//! 1 evaluation failures, 2 critical.
//!
//! Single-writer (#3295 §D5): a project-scoped kernel lease
//! (`terraphim_lockfile`, key `merge-coordinator-{owner}--{repo}`)
//! is taken for the whole run. Same-project overlap is a benign
//! successful no-op (`lock.held`); lock/config failures exit Critical.

use std::process;

use serde_json::json;

use terraphim_merge_coordinator::{
    evaluator::{evaluate_all, merge_and_close},
    gitea::GiteaClient,
    jsonlog::emit,
    lock_path::{RunOutcome, acquire_run_lock, resolve_lock_dir},
    types::{ExitCode, MergeOutcome},
};

const DEFAULT_OWNER: &str = "terraphim";
const DEFAULT_REPO: &str = "terraphim-ai";

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let exit = run().await;
    emit("run.complete", &[("exit_code", json!(exit as i32))]);
    process::exit(exit as i32);
}

async fn run() -> ExitCode {
    let owner = std::env::var("MERGE_COORDINATOR_OWNER").unwrap_or_else(|_| DEFAULT_OWNER.into());
    let repo = std::env::var("MERGE_COORDINATOR_REPO").unwrap_or_else(|_| DEFAULT_REPO.into());
    let base_url = match std::env::var("GITEA_URL") {
        Ok(v) => v,
        Err(_) => {
            emit("config.error", &[("missing", json!("GITEA_URL"))]);
            return ExitCode::Critical;
        }
    };
    let token = match std::env::var("GITEA_TOKEN") {
        Ok(v) => v,
        Err(_) => {
            emit("config.error", &[("missing", json!("GITEA_TOKEN"))]);
            return ExitCode::Critical;
        }
    };

    // Project-scoped kernel lease (#3295 §D5): exact (owner,repo) identity,
    // no timestamp stealing, no unlink. The RAII guard is held for the
    // whole coordinator run and released (fd close) when `run` returns.
    let _guard = match acquire_run_lock(&resolve_lock_dir(), &owner, &repo) {
        Ok(guard) => guard,
        Err(RunOutcome::LockHeld { holder_pid }) => {
            // Single-flight overlap with a live holder: benign no-op.
            emit(
                "lock.held",
                &[
                    ("owner", json!(owner)),
                    ("repo", json!(repo)),
                    ("holder_pid", json!(holder_pid)),
                ],
            );
            return ExitCode::Success;
        }
        Err(RunOutcome::Io(msg)) => {
            // Lock directory/open/write/config errors fail closed.
            emit("lock.error", &[("error", json!(msg))]);
            return ExitCode::Critical;
        }
    };
    emit(
        "run.start",
        &[("owner", json!(owner)), ("repo", json!(repo))],
    );

    let gitea = GiteaClient::new(base_url, token);

    let evaluations = match evaluate_all(&gitea, &owner, &repo).await {
        Ok(v) => v,
        Err(e) => {
            emit("evaluation.error", &[("error", json!(e.to_string()))]);
            return ExitCode::Critical;
        }
    };

    let mut had_eval_failures = false;
    let mut had_critical = false;

    for eval in &evaluations {
        emit(
            "pr.evaluated",
            &[
                ("pr_index", json!(eval.pr_index)),
                ("mergeable", json!(eval.mergeable)),
                ("fixes", json!(eval.fixes_issues)),
                ("verdict", json!(eval.verdict.to_string())),
            ],
        );
        match merge_and_close(&gitea, &owner, &repo, eval).await {
            Ok(MergeOutcome::Merged { closed_issues }) => emit(
                "pr.merged",
                &[
                    ("pr_index", json!(eval.pr_index)),
                    ("closed_issues", json!(closed_issues)),
                ],
            ),
            Ok(MergeOutcome::PartialFailure {
                merged,
                close_errors,
            }) => {
                emit(
                    "pr.partial_failure",
                    &[
                        ("pr_index", json!(eval.pr_index)),
                        ("merged", json!(merged)),
                        ("close_errors", json!(close_errors)),
                    ],
                );
                // Per Failure-1: partial failure -> CRITICAL.
                had_critical = true;
                // Stop further evaluation per spec.
                break;
            }
            Ok(MergeOutcome::Skipped(reason)) => emit(
                "pr.skipped",
                &[
                    ("pr_index", json!(eval.pr_index)),
                    ("reason", json!(reason)),
                ],
            ),
            Err(e) => {
                emit(
                    "pr.evaluation_error",
                    &[
                        ("pr_index", json!(eval.pr_index)),
                        ("error", json!(e.to_string())),
                    ],
                );
                had_eval_failures = true;
            }
        }
    }

    if had_critical {
        ExitCode::Critical
    } else if had_eval_failures {
        ExitCode::EvaluationFailures
    } else {
        ExitCode::Success
    }
}
