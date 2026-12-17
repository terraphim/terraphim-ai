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
    dispatched: std::collections::HashSet<i64>,
}

impl Cursor {
    pub(super) async fn fetch(
        &mut self,
        client: &ReqwestRunnerClient,
        state: &RunnerState,
    ) -> Result<Option<Task>> {
        // #2185: the server bumps tasks_version before a job becomes Waiting.
        // Force PickTask even when the last empty poll saw that same version.
        let response = retry(Rpc::FetchTask, || client.fetch_task_once(state, 0)).await?;
        Ok(self.accept(response))
    }

    // Task IDs need not arrive in order; suppress
    // redeliveries for the lifetime of this runner, even across empty polls.
    fn accept(&mut self, response: FetchTaskResponse) -> Option<Task> {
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
    fn redelivery_after_empty_polls_does_not_replay_a_task() {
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
        assert_eq!(cursor.dispatched.len(), 2);
    }

    #[tokio::test]
    async fn waiting_job_is_picked_without_another_version_bump() {
        use axum::{Json, Router, routing::post};
        use serde_json::{Value, json};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let polls = Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/api/actions/runner.v1.RunnerService/FetchTask",
            post(
                move |headers: axum::http::HeaderMap, Json(request): Json<Value>| {
                    assert_eq!(headers["x-runner-uuid"], "local");
                    assert_eq!(headers["x-runner-token"], "local");
                    assert_eq!(request["tasksVersion"], 0);
                    let ready = polls.fetch_add(1, Ordering::SeqCst) > 0;
                    async move {
                        let mut response = json!({"tasksVersion": 42});
                        if ready && request["tasksVersion"] != 42 {
                            response["task"] = json!({"id": 73});
                        }
                        Json(response)
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = ReqwestRunnerClient::new(format!("http://{}", listener.local_addr().unwrap()));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let state = RunnerState {
            uuid: "local".into(),
            token: "local".into(),
            name: String::new(),
            version: String::new(),
            labels: vec![],
            ephemeral: false,
        };
        let mut cursor = Cursor::default();
        assert!(cursor.fetch(&client, &state).await.unwrap().is_none());
        assert_eq!(cursor.fetch(&client, &state).await.unwrap().unwrap().id, 73);
        assert!(cursor.fetch(&client, &state).await.unwrap().is_none());
        server.abort();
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
