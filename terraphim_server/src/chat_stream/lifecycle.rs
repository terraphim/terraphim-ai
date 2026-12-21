//! Live tests use the production Ollama client and a local model. Run with
//! `cargo test -p terraphim_server --lib --features ollama chat_stream::lifecycle -- --include-ignored --test-threads=1`.
//! Set TERRAPHIM_TEST_OLLAMA_ADDR (host:port) and TERRAPHIM_TEST_OLLAMA_MODEL to an installed model.
use super::*;
use axum::body::BodyDataStream;
use futures_util::StreamExt;
use std::future::Future;
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

async fn within<T>(duration: Duration, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(duration, future)
        .await
        .expect("chat lifecycle test timed out")
}

fn provider(addr: SocketAddr) -> Arc<dyn LlmClient> {
    let model =
        std::env::var("TERRAPHIM_TEST_OLLAMA_MODEL").unwrap_or_else(|_| "gemma3:270m".into());
    let mut role = terraphim_config::Role {
        llm_enabled: true,
        ..Default::default()
    };
    role.extra.insert("llm_provider".into(), json!("ollama"));
    role.extra.insert("llm_model".into(), json!(model));
    role.extra
        .insert("llm_base_url".into(), json!(format!("http://{addr}")));
    let client = terraphim_service::llm::build_llm_from_role(&role).expect("Ollama role");
    assert!(client.supports_chat_stream());
    client
}

fn prompt(tokens: u32) -> (Vec<Value>, ChatOptions) {
    (
        vec![
            json!({"role":"user", "content":"Write the numbers from one to one hundred in English, one per line."}),
        ],
        ChatOptions {
            max_tokens: Some(tokens),
            temperature: Some(0.0),
        },
    )
}

// Forward real HTTP bytes without generating or interpreting any Ollama records.
// Aborting the forwarding task cuts a live response; client EOF observes when
// dropping the server's reqwest stream actually closes that socket.
struct Relay {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl Relay {
    async fn start() -> Self {
        let backend = std::env::var("TERRAPHIM_TEST_OLLAMA_ADDR")
            .unwrap_or_else(|_| "127.0.0.1:11434".into());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut server = TcpStream::connect(backend)
                .await
                .expect("connect to the test Ollama instance");
            let (mut client_read, mut client_write) = client.split();
            let (mut server_read, mut server_write) = server.split();
            let observe_client_close = async {
                let mut bytes = [0; 8192];
                loop {
                    match client_read.read(&mut bytes).await {
                        Ok(0) => return Ok(()),
                        Ok(size) => server_write.write_all(&bytes[..size]).await?,
                        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {
                            return Ok(());
                        }
                        Err(error) => return Err(error),
                    }
                }
            };
            tokio::pin!(observe_client_close);
            tokio::select! {
                result = &mut observe_client_close => result.unwrap(),
                result = copy(&mut server_read, &mut client_write) => {
                    let error = result.expect_err("Ollama closed the connection first");
                    assert!(matches!(error.kind(), std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset));
                    observe_client_close.await.unwrap();
                }
            }
        });
        Self { addr, task }
    }

    async fn closed_by_client(&mut self) {
        within(Duration::from_secs(5), &mut self.task)
            .await
            .unwrap();
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn response(addr: SocketAddr, tokens: u32) -> BodyDataStream {
    let (messages, options) = prompt(tokens);
    let turn = ActiveChats::default().register(None).unwrap();
    let reply = respond(turn, provider(addr), messages, options, None, false);
    assert_eq!(reply.headers()[header::CONTENT_TYPE], "text/event-stream");
    reply.into_body().into_data_stream()
}

async fn event(body: &mut BodyDataStream) -> Option<Value> {
    let bytes = within(Duration::from_secs(120), body.next())
        .await?
        .unwrap();
    let frame = std::str::from_utf8(&bytes).unwrap();
    Some(
        serde_json::from_str(
            frame
                .strip_prefix("data: ")
                .unwrap()
                .strip_suffix("\n\n")
                .unwrap(),
        )
        .unwrap(),
    )
}

fn assert_delta(value: Value) {
    assert!(
        value["delta"].as_str().is_some_and(|text| !text.is_empty()),
        "{value}"
    );
    assert!(value.get("done").is_none(), "{value}");
}

#[tokio::test]
#[ignore = "requires a running Ollama server and an installed model"]
async fn negotiated_usage_is_measured_once_between_visible_text_and_completion() {
    let addr = std::env::var("TERRAPHIM_TEST_OLLAMA_ADDR")
        .expect("Ollama address")
        .parse()
        .unwrap();
    let (messages, options) = prompt(10);
    let turn = ActiveChats::default().register(None).unwrap();
    let mut events = stream_events(turn, provider(addr), messages, options, None, true);
    let mut frames = Vec::new();
    while let Some(frame) = within(Duration::from_secs(90), events.recv()).await {
        frames.push(frame);
    }
    let (last, body) = frames.split_last().unwrap();
    let (usage, conversation) = body.split_last().unwrap();
    let (first, deltas) = conversation.split_first().unwrap();
    let id = &first["event"]["id"];
    assert_eq!(first["event"]["type"], "message_start");
    assert!(id.is_string());
    assert!(!deltas.is_empty());
    for delta in deltas {
        assert_eq!(delta["event"]["type"], "message_delta");
        assert_eq!(&delta["event"]["id"], id);
        assert!(!delta["event"]["text"].as_str().unwrap().is_empty());
    }
    assert_eq!(usage["event"]["type"], "usage_update");
    assert!(usage["event"]["input_tokens"].as_u64().unwrap() > 0);
    assert!(usage["event"]["output_tokens"].as_u64().unwrap() > 0);
    assert_eq!(
        last,
        &json!({"status":"success","done":true,"event":{"type":"message_end","id":id}})
    );
}

#[tokio::test]
async fn failure_opening_real_transport_has_one_error_terminal() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut body = response(listener.local_addr().unwrap(), 8);
    let (socket, _) = within(Duration::from_secs(5), listener.accept())
        .await
        .unwrap();
    drop(socket);
    drop(listener);
    assert_eq!(
        event(&mut body).await.unwrap(),
        json!({"status":"error","done":true,"error":"The provider interrupted the reply"})
    );
    assert!(event(&mut body).await.is_none());
}

#[tokio::test]
#[ignore = "requires a running Ollama instance and an installed model"]
async fn real_generation_has_one_success_terminal() {
    let relay = Relay::start().await;
    let mut body = response(relay.addr, 12);
    assert_delta(event(&mut body).await.unwrap());
    loop {
        let next = event(&mut body).await.expect("premature SSE end");
        if next.get("done").is_some() {
            assert_eq!(next, json!({"done":true,"status":"success"}));
            break;
        }
        assert_delta(next);
    }
    assert!(event(&mut body).await.is_none());
}

#[tokio::test]
#[ignore = "requires a running Ollama instance and an installed model"]
async fn truncated_real_generation_has_one_error_terminal() {
    let relay = Relay::start().await;
    let mut body = response(relay.addr, 256);
    assert_delta(event(&mut body).await.unwrap());
    relay.task.abort();
    loop {
        let next = event(&mut body).await.expect("missing error terminal");
        if next.get("done").is_some() {
            assert_eq!(
                next,
                json!({"status":"error","done":true,"error":"The provider interrupted the reply"})
            );
            break;
        }
        assert_delta(next);
    }
    assert!(event(&mut body).await.is_none());
}

#[tokio::test]
#[ignore = "requires a running Ollama instance and an installed model"]
async fn dropping_the_response_disconnects_real_generation() {
    let mut relay = Relay::start().await;
    let mut body = response(relay.addr, 256);
    assert_delta(event(&mut body).await.unwrap());
    drop(body);
    relay.closed_by_client().await;
}

#[tokio::test]
#[ignore = "requires a running Ollama instance and an installed model"]
async fn stop_while_backpressured_disconnects_before_the_queue_drains() {
    let mut relay = Relay::start().await;
    let chats = ActiveChats::default();
    let id = Uuid::new_v4();
    let (messages, opts) = prompt(256);
    let mut events = stream_events(
        chats.register(Some(id)).unwrap(),
        provider(relay.addr),
        messages,
        opts,
        None,
        false,
    );
    let capacity = events.max_capacity();
    within(Duration::from_secs(120), async {
        while events.len() != capacity {
            assert!(
                !events.is_closed(),
                "upstream failed before filling the queue"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    chats.stop(id).unwrap();
    relay.closed_by_client().await;
    for _ in 0..capacity {
        assert_delta(events.try_recv().unwrap());
    }
    assert_eq!(
        within(Duration::from_secs(5), events.recv()).await.unwrap(),
        json!({"status":"error","done":true,"error":"Chat stopped"})
    );
    assert!(
        within(Duration::from_secs(5), events.recv())
            .await
            .is_none()
    );
}
