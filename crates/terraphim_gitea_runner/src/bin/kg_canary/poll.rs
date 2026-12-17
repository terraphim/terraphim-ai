//! Retry only the two pre-dispatch RPCs. Never wrap a task handler or an update.
use std::{future::Future, time::Duration};

use anyhow::Result;
use terraphim_gitea_runner::{
    RunnerState,
    client::{PollError, ReqwestRunnerClient},
    types::{DeclareRequest, DeclareResponse, FetchTaskResponse, Task},
};
use tokio::time::sleep;

pub(super) async fn declare(
    client: &ReqwestRunnerClient,
    state: &RunnerState,
    request: DeclareRequest,
) -> Result<DeclareResponse> {
    retry(Rpc::Declare, || client.declare_once(state, &request)).await
}

#[derive(Default)]
pub(super) struct Cursor {
    version: i64,
    dispatched: std::collections::HashSet<i64>,
}

impl Cursor {
    pub(super) async fn fetch(
        &mut self,
        client: &ReqwestRunnerClient,
        state: &RunnerState,
    ) -> Result<Option<Task>> {
        let version = self.version;
        let response = retry(Rpc::FetchTask, || client.fetch_task_once(state, version)).await?;
        Ok(self.accept(response))
    }

    // Advance only on success. Task IDs need not arrive in order; suppress
    // redeliveries for the lifetime of this runner, even across empty polls.
    fn accept(&mut self, response: FetchTaskResponse) -> Option<Task> {
        self.version = response.tasks_version;
        let task = response.task?;
        if !self.dispatched.insert(task.id) {
            eprintln!("FetchTask: duplicate assignment ignored");
            return None;
        }
        Some(task)
    }
}

#[derive(Clone, Copy)]
enum Rpc {
    Declare,
    FetchTask,
}

async fn retry<T, F>(rpc: Rpc, mut call: impl FnMut() -> F) -> Result<T>
where
    F: Future<Output = Result<T, PollError>>,
{
    let name = match rpc {
        Rpc::Declare => "Declare",
        Rpc::FetchTask => "FetchTask",
    };
    let mut delays = [1, 2, 4].into_iter();
    loop {
        match call().await {
            Ok(value) => return Ok(value),
            Err(PollError::Transport | PollError::Status(408 | 429 | 500 | 502 | 503 | 504)) => {
                let Some(seconds) = delays.next() else {
                    eprintln!("{name}: retry budget exhausted");
                    anyhow::bail!("poll retry budget exhausted");
                };
                eprintln!("{name}: transient failure; retrying after backoff");
                sleep(Duration::from_secs(seconds)).await;
            }
            Err(_) => {
                eprintln!("{name}: non-retryable RPC failure");
                anyhow::bail!("non-retryable poll failure");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::ready;
    use tokio::time::Instant;

    #[test]
    fn redelivery_advances_version_without_replaying_a_task() {
        let mut cursor = Cursor::default();
        let assignment = |id, tasks_version| FetchTaskResponse {
            task: Some(Task {
                id,
                ..Task::default()
            }),
            tasks_version,
        };
        assert!(cursor.accept(assignment(9, 1)).is_some());
        assert!(
            cursor
                .accept(FetchTaskResponse {
                    task: None,
                    tasks_version: 2
                })
                .is_none()
        );
        assert!(cursor.accept(assignment(7, 3)).is_some());
        assert!(cursor.accept(assignment(9, 4)).is_none());
        assert_eq!(cursor.version, 4);
    }

    #[tokio::test(start_paused = true)]
    async fn retries_transient_errors_then_returns_one_assignment() {
        let started = Instant::now();
        let mut calls = 0;
        let task_id = retry(Rpc::FetchTask, || {
            calls += 1;
            ready(match calls {
                1 => Err(PollError::Transport),
                2 => Err(PollError::Status(503)),
                _ => Ok(42),
            })
        })
        .await
        .unwrap();
        assert_eq!(task_id, 42);
        assert_eq!(calls, 3);
        assert_eq!(started.elapsed(), Duration::from_secs(3));
    }

    #[tokio::test(start_paused = true)]
    async fn bounded_and_no_sleep_after_exhaustion() {
        for rpc in [Rpc::Declare, Rpc::FetchTask] {
            let started = Instant::now();
            let mut calls = 0;
            let result = retry(rpc, || {
                calls += 1;
                ready(Err::<(), _>(PollError::Status(429)))
            })
            .await;
            assert!(result.is_err());
            assert_eq!(calls, 4);
            assert_eq!(started.elapsed(), Duration::from_secs(7));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn never_retries_auth_redirect_or_protocol_failures() {
        for error in [
            PollError::InvalidRequest,
            PollError::Decode,
            PollError::Status(302),
            PollError::Status(400),
            PollError::Status(401),
            PollError::Status(403),
            PollError::Status(501),
        ] {
            let mut calls = 0;
            let result = retry(Rpc::Declare, || {
                calls += 1;
                ready(Err::<(), _>(error))
            })
            .await;
            assert!(result.is_err());
            assert_eq!(calls, 1);
        }
    }
}
