//! Credential isolation of `VmMode::LocalFirecracker`.
//!
//! This file holds a single test because it changes the process environment,
//! which is only sound while no other thread is running.
#![cfg(unix)]

mod local_fc_support;

use local_fc_support::*;

const PLANTED: [(&str, &str); 6] = [
    ("GITEA_TOKEN", "planted-gitea-token"),
    ("RUNNER_STATUS_TOKEN", "planted-status-token"),
    ("RUNNER_TOKEN", "planted-registration-token"),
    ("AWS_SECRET_ACCESS_KEY", "planted-aws-secret"),
    ("job_token", "planted-job-token"),
    // Not credential-like: proves the environment is cleared, not filtered.
    ("LOCAL_FC_SENTINEL", "planted-sentinel"),
];

#[test]
fn credentials_never_reach_the_child_environment_or_request() {
    for (key, value) in PLANTED {
        // SAFETY: the only test in this binary, and the runtime that starts the
        // other threads is built below.
        unsafe { std::env::set_var(key, value) };
    }
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let h = Harness::new(Options::default(), |_| {
                answer(&passing_report().to_string(), 0)
            })
            .await;
            h.run().await;
            assert!(h.fcctl.was_spawned());
            assert_eq!(h.events().last().unwrap(), "task:1");

            let env = h.fcctl.recorded("env");
            let request = h.fcctl.recorded("stdin");
            let args = h.fcctl.recorded("args");
            assert!(env.contains("PATH=") && env.contains("HOME="));
            assert!(request.contains("fcctl-ci-v1") && request.contains(&h.sha));
            assert!(request.contains(h.root.path().to_str().unwrap()));
            // Failures name the leak only: printing `env` could put the real
            // secrets of the host running the tests into a CI log.
            for (place, text) in [
                ("env", &env),
                ("request", &request),
                ("args", &args),
                ("job log", &h.logs()),
            ] {
                for (key, value) in PLANTED {
                    assert!(!text.contains(key), "{key} leaked by name into {place}");
                    assert!(!text.contains(value), "{key} leaked by value into {place}");
                }
                for secret in [JOB_TOKEN, RUNNER_STATE_TOKEN, TASK_SECRET] {
                    assert!(!text.contains(secret), "{secret} leaked into {place}");
                }
            }
        });
}
