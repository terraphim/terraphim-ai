//! What a tool sees of its call's transport, and the streamable HTTP
//! client's response size limit, over real transports:
//!
//! - stdio: the `terraphim_tools_mcp_harness --request-echo` binary spawned
//!   as a child process and spoken to over its real stdin and stdout;
//! - streamable HTTP: `McpServer::serve_http` on a loopback TCP listener,
//!   called through `McpClient::connect_http_with`;
//! - the response limit: a real TCP peer that answers `initialize` with a
//!   JSON body that never ends.
//!
//! Nothing is mocked.
#![cfg(all(feature = "native", feature = "http-server", feature = "http-client"))]

#[path = "../src/bin/terraphim_tools_mcp_harness/request_echo.rs"]
#[allow(dead_code)]
mod request_echo;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use terraphim_mcp::client::{ClientError, HttpClientConfig, McpClient, external_capability};
use terraphim_mcp::server::{HttpConfig, McpServer};
use terraphim_tools::{ToolContext, ToolRegistry};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

/// Import the echo tool of the server behind `client` and call it.
async fn echo_through(client: &McpClient) -> Value {
    let mut registry = ToolRegistry::new();
    client.register_tools(&mut registry, "").await.unwrap();
    let ctx = ToolContext::new().grant(external_capability(client.label()));
    let output = registry
        .call(request_echo::NAME, json!({}), &ctx)
        .await
        .unwrap();
    assert!(!output.is_error(), "{output:?}");
    output
        .structured_content
        .expect("request_echo returns structured content")
}

#[tokio::test]
async fn a_tool_sees_stdio_and_no_headers_over_real_stdio() {
    let mut command =
        tokio::process::Command::new(env!("CARGO_BIN_EXE_terraphim_tools_mcp_harness"));
    command
        .arg("--request-echo")
        .env("RUST_LOG", "warn")
        .stderr(std::process::Stdio::null());
    let client = McpClient::spawn("stdio-echo", command).await.unwrap();

    let echo = echo_through(&client).await;
    assert_eq!(
        echo,
        json!({"transport": "stdio", "headers": null, "bearer": null})
    );
}

struct Running {
    addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Running {
    fn url(&self) -> String {
        format!("http://{}/mcp", self.addr)
    }

    async fn stop(mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), self.task)
            .await
            .expect("the server shuts down")
            .unwrap();
    }
}

/// `request_echo` served over streamable HTTP on loopback.
async fn start_echo_server() -> Running {
    let mut registry = ToolRegistry::new();
    registry.register(request_echo::RequestEcho::new()).unwrap();
    let server = McpServer::builder(
        registry,
        ToolContext::new().with_grants([request_echo::CAPABILITY]),
    )
    .build();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        server
            .serve_http(listener, &HttpConfig::default(), async {
                let _ = stopped.await;
            })
            .await
            .expect("serve");
    });
    Running {
        addr,
        stop: Some(stop),
        task,
    }
}

#[tokio::test]
async fn a_tool_sees_http_and_the_authorization_header_over_streamable_http() {
    let server = start_echo_server().await;

    let config = HttpClientConfig::new()
        .with_bearer_token("caller-token-1")
        .with_header("X-Tenant", "acme");
    let client = McpClient::connect_http_with("http-echo", server.url(), config)
        .await
        .unwrap();
    let echo = echo_through(&client).await;
    assert_eq!(echo["transport"], "http");
    assert_eq!(echo["bearer"], "caller-token-1");
    assert_eq!(
        echo["headers"]["authorization"],
        json!(["Bearer caller-token-1"])
    );
    assert_eq!(echo["headers"]["x-tenant"], json!(["acme"]));
    assert_eq!(
        echo["headers"]["host"],
        json!([server.addr.to_string()]),
        "the request's own headers are passed through too"
    );
    drop(client);

    // An anonymous HTTP caller is still HTTP: a tool can refuse it, where
    // it would let an anonymous stdio caller through.
    let anonymous = McpClient::connect_http("http-anonymous", server.url())
        .await
        .unwrap();
    let echo = echo_through(&anonymous).await;
    assert_eq!(echo["transport"], "http");
    assert_eq!(echo["bearer"], Value::Null);
    assert!(echo["headers"].get("authorization").is_none(), "{echo}");
    drop(anonymous);

    server.stop().await;
}

#[tokio::test]
async fn a_call_outside_any_transport_has_no_metadata() {
    let mut registry = ToolRegistry::new();
    registry.register(request_echo::RequestEcho::new()).unwrap();
    let server = McpServer::builder(
        registry,
        ToolContext::new().with_grants([request_echo::CAPABILITY]),
    )
    .build();
    let output = server.call(request_echo::NAME, json!({})).await.unwrap();
    assert_eq!(
        output.structured_content.unwrap(),
        json!({"transport": null, "headers": null, "bearer": null})
    );
}

/// Stop streaming here, so a client that ignores its limit fails the test
/// instead of exhausting the machine running it.
const SAFETY_CAP: usize = 256 * 1024 * 1024;

const CHUNK_SIZE: usize = 64 * 1024;

/// Read and discard the request head, then stream a JSON body that never
/// ends.
async fn serve_endless_json(mut socket: TcpStream, bytes_sent: Arc<AtomicUsize>) {
    let mut head = Vec::new();
    let mut buf = [0u8; 4096];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        match socket.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
    }
    let preamble = b"HTTP/1.1 200 OK\r\n\
        content-type: application/json\r\n\
        transfer-encoding: chunked\r\n\r\n";
    if socket.write_all(preamble).await.is_err() {
        return;
    }
    let opening = br#"{"jsonrpc":"2.0","id":0,"result":{"padding":""#;
    let mut first = format!("{:x}\r\n", opening.len()).into_bytes();
    first.extend_from_slice(opening);
    first.extend_from_slice(b"\r\n");
    if socket.write_all(&first).await.is_err() {
        return;
    }
    let mut chunk = format!("{CHUNK_SIZE:x}\r\n").into_bytes();
    chunk.extend(std::iter::repeat_n(b'a', CHUNK_SIZE));
    chunk.extend_from_slice(b"\r\n");
    while bytes_sent.load(Ordering::SeqCst) < SAFETY_CAP {
        if socket.write_all(&chunk).await.is_err() {
            // The client hung up, which is the expected outcome.
            return;
        }
        bytes_sent.fetch_add(CHUNK_SIZE, Ordering::SeqCst);
    }
}

async fn start_endless_server() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bytes_sent = Arc::new(AtomicUsize::new(0));
    let server_bytes_sent = Arc::clone(&bytes_sent);
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(serve_endless_json(socket, Arc::clone(&server_bytes_sent)));
        }
    });
    (format!("http://{addr}/mcp"), bytes_sent)
}

/// Connect with `config` to a peer whose `initialize` response never ends;
/// return the error and how many body bytes the peer managed to send.
async fn connect_to_endless_body(config: HttpClientConfig) -> (ClientError, usize) {
    let (url, bytes_sent) = start_endless_server().await;
    // A bound on the handshake only, so a regression fails rather than hangs.
    let outcome = tokio::time::timeout(
        Duration::from_secs(60),
        McpClient::connect_http_with("endless", url, config),
    )
    .await
    .expect("the client gives up on the endless body instead of reading forever");
    let error = outcome.expect_err("initialize fails against an endless response body");
    (error, bytes_sent.load(Ordering::SeqCst))
}

fn assert_refused_at(error: &ClientError, max_size: usize) {
    match error {
        ClientError::ResponseTooLarge {
            label,
            max_size: limit,
        } => {
            assert_eq!(label, "endless");
            assert_eq!(*limit, max_size, "{error}");
        }
        other => panic!("expected ResponseTooLarge at {max_size} bytes, got: {other:?}"),
    }
}

#[tokio::test]
async fn an_oversized_response_is_refused_at_the_configured_limit() {
    let limit = 256 * 1024;
    let (error, sent) =
        connect_to_endless_body(HttpClientConfig::new().with_max_json_response_size(limit)).await;
    assert_refused_at(&error, limit);
    assert!(
        sent < HttpClientConfig::DEFAULT_MAX_JSON_RESPONSE_SIZE,
        "the peer sent {sent} bytes, more than the default limit, before a {limit} byte limit stopped the client"
    );
}

#[tokio::test]
async fn an_oversized_response_is_refused_at_the_default_limit() {
    assert_eq!(
        HttpClientConfig::default().max_json_response_size,
        16 * 1024 * 1024
    );
    let (error, sent) = connect_to_endless_body(HttpClientConfig::default()).await;
    assert_refused_at(&error, HttpClientConfig::DEFAULT_MAX_JSON_RESPONSE_SIZE);
    assert!(
        sent < SAFETY_CAP,
        "the client read {sent} bytes, expected it to stop near {}",
        HttpClientConfig::DEFAULT_MAX_JSON_RESPONSE_SIZE
    );
}
