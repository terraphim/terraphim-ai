//! `VmMode::LocalFirecracker` through the production composition: poller, task
//! worker, host checkout and a real `fcctl` child process.
#![cfg(unix)]

mod local_fc_support;

use local_fc_support::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use terraphim_gitea_runner::{LocalFcConfig, VmMode};

/// Exactly one terminal result, and it is FAILURE.
fn assert_failed(h: &Harness, case: &str) {
    let events = h.events();
    let terminal: Vec<_> = events
        .iter()
        .filter(|e| e.starts_with("task:") && *e != "task:0")
        .collect();
    assert_eq!(terminal, ["task:2"], "{case}");
    assert!(
        !events.contains(&"status:success".to_string()),
        "{case}: a failed run must never post a green status"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passing_run_streams_live_logs_and_terminalizes_success() {
    // The double reports only after the server has received its stderr line, so
    // this passes only if logs are delivered while the child is still running.
    let h = Harness::new(Options::default(), |gate| {
        format!(
            "echo '{LIVE_LINE}' >&2\nwhile [ ! -e '{}' ]; do sleep 0.05; done\necho 'guest: last line' >&2\n{}",
            gate.display(),
            answer(&passing_report().to_string(), 0)
        )
    })
    .await;
    h.run().await;

    assert_eq!(
        h.events(),
        ["task:0", "status:pending", "status:success", "task:1"],
        "logs: {}",
        h.logs()
    );
    let logs = h.logs();
    assert!(logs.contains("guest: last line"), "{logs}");
    assert!(logs.contains("[Check] exit 0 in 420 ms"), "{logs}");
    assert!(h.shared.lock().unwrap().sealed);

    assert_eq!(h.fcctl.recorded("args").trim(), "ci run --json");
    let request: Value = serde_json::from_str(&h.fcctl.recorded("stdin")).unwrap();
    let workspace = h.root.path().join("work/terraphim/proof");
    assert_eq!(
        request,
        json!({
            "schema": "fcctl-ci-v1",
            "workspace_dir": workspace,
            "repo_slug": "terraphim/proof",
            "revision": h.sha,
            "tool_profile": "base",
            "steps": [
                // As authored: no host-only `rch exec --` prefix.
                { "name": "Check", "command": "cargo build --workspace", "phase": "build" },
                { "name": "Test", "command": "CARGO_HTTP_TIMEOUT=600 cargo test --workspace", "phase": "test" }
            ],
            "checkpoint_before_test": true,
            "allow_provision": true,
            "timeout_secs": 30,
            "env": {}
        })
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("marker.txt")).unwrap(),
        "commit under test\n",
        "the host must check out the revision before fcctl runs"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_unsuccessful_child_outcome_terminalizes_failure() {
    let report = |key: &str, value: Value| {
        let mut report = passing_report();
        report[key] = value;
        report.to_string()
    };
    let passed = passing_report().to_string();
    let cases = [
        ("failed", answer(&report("status", json!("failed")), 0)),
        ("refused", answer(&report("status", json!("refused")), 0)),
        (
            "dirty",
            answer(&report("cleanup_verified", json!(false)), 0),
        ),
        ("schema", answer(&report("schema", json!("fcctl-ci-v2")), 0)),
        ("malformed", answer("{\"schema\": ", 0)),
        ("no output", "exit 0".to_string()),
        ("trailing junk", answer(&format!("{passed}\njunk"), 0)),
        ("two reports", answer(&format!("{passed}\n{passed}"), 0)),
        ("non-zero exit", answer(&passed, 3)),
        ("killed", format!("cat <<'R'\n{passed}\nR\nkill -9 $$")),
        (
            "oversized",
            "exec dd if=/dev/zero bs=1048576 count=4".to_string(),
        ),
    ];
    let runs = cases.map(|(case, body)| async move {
        let h = Harness::new(Options::default(), |_| body).await;
        h.run().await;
        assert!(h.fcctl.was_spawned(), "{case}");
        assert_failed(&h, case);
        let logs = h.logs();
        assert!(logs.contains("fcctl"), "{case} must be explained: {logs}");
    });
    let mut set = tokio::task::JoinSet::new();
    for run in runs {
        set.spawn(run);
    }
    while let Some(result) = set.join_next().await {
        result.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn child_that_exits_without_reading_stdin_fails_on_its_exit_status() {
    // The request exceeds the pipe buffer, so the write meets a closed pipe.
    let h = Harness::new(
        Options {
            command: format!("echo {}", "x".repeat(512 * 1024)),
            read_stdin: false,
            ..Options::default()
        },
        |_| "exit 9".to_string(),
    )
    .await;
    h.run().await;
    assert_failed(&h, "early exit");
    assert!(h.logs().contains("non-zero exit"), "{}", h.logs());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hung_child_is_killed_at_the_timeout() {
    let h = Harness::new(
        Options {
            local_fc: LocalFcConfig {
                timeout: Duration::from_secs(1),
                ..LocalFcConfig::default()
            },
            ..Options::default()
        },
        |_| "exec sleep 60".to_string(),
    )
    .await;
    let started = Instant::now();
    h.run().await;
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_failed(&h, "timeout");
    assert!(h.logs().contains("timed out"), "{}", h.logs());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lease_loss_kills_the_child_and_fails() {
    let h = Harness::new(
        Options {
            reject_heartbeats: true,
            ..Options::default()
        },
        |gate| {
            let pid = gate.with_file_name("pid");
            format!(
                "echo $$ > '{}'\necho '{LIVE_LINE}' >&2\nexec sleep 60",
                pid.display()
            )
        },
    )
    .await;
    let started = Instant::now();
    h.run().await;
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_failed(&h, "lease loss");

    let pid = std::fs::read_to_string(h.root.path().join("pid")).unwrap();
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .output()
            .unwrap()
            .status
            .success()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!alive(), "fcctl must not outlive a lost lease");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_requests_fail_before_fcctl_is_spawned() {
    let cases = [
        (
            "tool_profile",
            "tool_profile",
            Options {
                local_fc: LocalFcConfig {
                    tool_profile: "gpu".into(),
                    ..LocalFcConfig::default()
                },
                ..Options::default()
            },
        ),
        (
            "repository/sha",
            "repository/sha",
            Options {
                sha_len: 0,
                ..Options::default()
            },
        ),
        (
            "revision",
            "full 40-character hexadecimal",
            Options {
                // Git resolves an abbreviated commit, the contract does not.
                sha_len: 12,
                ..Options::default()
            },
        ),
        (
            "credential value",
            "credential value",
            Options {
                command: format!("echo {TASK_SECRET}"),
                ..Options::default()
            },
        ),
        (
            "policy rejected",
            "policy rejected",
            Options {
                command: "docker run alpine".into(),
                ..Options::default()
            },
        ),
    ];
    for (reason, expected, options) in cases {
        let h = Harness::new(options, |_| answer(&passing_report().to_string(), 0)).await;
        h.run().await;
        assert!(!h.fcctl.was_spawned(), "{reason}");
        assert_failed(&h, reason);
        let logs = h.logs();
        assert!(logs.contains(expected), "{reason}: {logs}");
        assert!(!logs.contains(TASK_SECRET), "{logs}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_mode_never_invokes_fcctl() {
    let root = tempfile::tempdir().unwrap();
    let out = root.path().join("host-ran");
    let h = Harness::new(
        Options {
            vm_mode: VmMode::Host,
            // Fails the job after the first step, so `cargo test` never starts.
            command: format!("sh -c 'cat marker.txt > {}; exit 1'", out.display()),
            ..Options::default()
        },
        |_| answer(&passing_report().to_string(), 0),
    )
    .await;
    h.run().await;
    assert!(!h.fcctl.was_spawned());
    assert_eq!(
        std::fs::read_to_string(out).unwrap(),
        "commit under test\n",
        "host mode must still execute in the checkout"
    );
    assert_failed(&h, "host command exit status still decides the result");
}
