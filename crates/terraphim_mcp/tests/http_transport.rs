//! `McpServer` over real streamable HTTP: a TCP listener on loopback, raw
//! HTTP requests for the wire checks, and `McpClient::connect_http` (rmcp's
//! streamable HTTP client) for `tools/list` and `tools/call`. Nothing is
//! mocked.
#![cfg(all(feature = "http-server", feature = "http-client"))]

use std::net::SocketAddr;

use async_trait::async_trait;
use serde_json::{Value, json};
use terraphim_mcp::client::{McpClient, external_capability};
use terraphim_mcp::server::{HttpConfig, McpServer, ServerIdentity, ToolGate, ToolProfile};
use terraphim_tools::{ToolContext, ToolError, ToolRegistry, ToolSpec};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;

const THESAURUS: &str = r#"{"name":"t","data":{"foo":{"id":1,"nterm":"foo"}}}"#;

/// Refuses `json_decode`; everything else runs.
struct DenyJsonDecode;

#[async_trait]
impl ToolGate for DenyJsonDecode {
    async fn authorise(&self, name: &str, spec: Option<&ToolSpec>) -> Result<(), ToolError> {
        if name == "json_decode" {
            let capability = spec.map(|s| s.required_capability.as_str()).unwrap_or("?");
            return Err(ToolError::InvalidParams(format!(
                "{capability} not granted"
            )));
        }
        Ok(())
    }
}

struct Running {
    addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Running {
    async fn stop(mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), self.task)
            .await
            .expect("the server shuts down")
            .unwrap();
    }
}

async fn start(server: McpServer) -> Running {
    start_with(server, HttpConfig::default()).await
}

async fn start_with(server: McpServer, config: HttpConfig) -> Running {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        server
            .serve_http(listener, &config, async {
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

fn server() -> McpServer {
    McpServer::builder(ToolRegistry::with_builtin_tools(), ToolContext::new())
        .identity(ServerIdentity::new("http-test", "9.9.9").with_title("HTTP test"))
        .profile(ToolProfile::only([
            "kg_analyse",
            "load_thesaurus_from_json",
            "json_decode",
        ]))
        .gate(DenyJsonDecode)
        .build()
}

/// One raw HTTP/1.1 POST of `body` to `/mcp`; the status code and body.
async fn post(addr: SocketAddr, host: &str, body: &Value) -> (u16, String) {
    let body = body.to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    // An SSE response stays open; read until the first event is complete.
    let mut buf = [0u8; 4096];
    loop {
        let read = tokio::time::timeout(std::time::Duration::from_secs(10), stream.read(&mut buf))
            .await
            .expect("the server answers")
            .unwrap();
        response.extend_from_slice(&buf[..read]);
        let text = String::from_utf8_lossy(&response);
        if read == 0 || text.contains("\"jsonrpc\"") && text.contains("}\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&response).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("no status line: {text}"));
    (status, text)
}

fn initialize() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "raw-http", "version": "1.0.0"}
        }
    })
}

#[tokio::test]
async fn initialize_over_raw_http_carries_the_identity() {
    let running = start(server()).await;
    let (status, body) = post(running.addr, &running.addr.to_string(), &initialize()).await;
    assert_eq!(status, 200, "{body}");
    // The SSE stream opens with a priming event whose data is empty.
    let data = body
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .find(|data| data.trim_start().starts_with('{'))
        .unwrap_or_else(|| panic!("no JSON-RPC payload: {body}"));
    let message: Value = serde_json::from_str(data.trim()).unwrap();
    assert_eq!(message["id"], 1);
    let result = &message["result"];
    assert_eq!(result["serverInfo"]["name"], "http-test");
    assert_eq!(result["serverInfo"]["version"], "9.9.9");
    assert_eq!(result["serverInfo"]["title"], "HTTP test");
    assert_eq!(result["capabilities"], json!({"tools": {}}));
    running.stop().await;
}

#[tokio::test]
async fn a_foreign_host_is_refused() {
    let running = start(server()).await;
    let (status, body) = post(running.addr, "attacker.example", &initialize()).await;
    assert_eq!(status, 403, "{body}");
    running.stop().await;
}

#[tokio::test]
async fn list_and_call_over_streamable_http() {
    let running = start(server()).await;
    let url = format!("http://{}/mcp", running.addr);
    let client = McpClient::connect_http("local", &url)
        .await
        .expect("connect over HTTP");
    assert_eq!(client.server_name().as_deref(), Some("http-test"));

    // tools/list: only the profile's tools, in registry order, with the
    // registry's descriptions and schemas.
    let specs = client.tool_specs("").await.unwrap();
    let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        ["json_decode", "load_thesaurus_from_json", "kg_analyse"]
    );
    let local = ToolRegistry::with_builtin_tools();
    for spec in &specs {
        let local = local.spec(&spec.name).unwrap();
        assert_eq!(spec.description, local.description);
        assert_eq!(spec.input_schema_json(), local.input_schema_json());
    }

    let mut registry = ToolRegistry::new();
    client.register_tools(&mut registry, "").await.unwrap();
    let ctx = ToolContext::new().grant(external_capability("local"));

    // tools/call runs the tool on the server.
    let output = registry
        .call(
            "load_thesaurus_from_json",
            json!({"json_str": THESAURUS}),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(
        output.texts()[0],
        "Successfully loaded thesaurus from JSON with 1 terms"
    );

    // The gate refuses json_decode with an invalid-params error.
    let error = registry
        .call("json_decode", json!({"jsonlines": "{}"}), &ctx)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ToolError::InvalidParams("terraphim.kg.read not granted".to_owned())
    );

    running.stop().await;
}

#[tokio::test]
async fn a_tool_outside_the_profile_is_unknown() {
    let server = server();
    assert_eq!(
        server.tool_names(),
        ["json_decode", "load_thesaurus_from_json", "kg_analyse"]
    );
    let error = server
        .call("autocomplete_terms", json!({"query": "a"}))
        .await
        .unwrap_err();
    assert_eq!(error, ToolError::NotFound("autocomplete_terms".to_owned()));

    // A read-only profile exposes only read-only tools.
    let read_only = McpServer::builder(ToolRegistry::with_builtin_tools(), ToolContext::new())
        .profile(ToolProfile::ReadOnly)
        .build();
    let registry = ToolRegistry::with_builtin_tools();
    for name in read_only.tool_names() {
        assert!(registry.spec(name).unwrap().annotations.read_only, "{name}");
    }
    assert!(read_only.tool_names().len() < registry.len());
}

#[tokio::test]
async fn the_endpoint_can_sit_at_the_root() {
    let config = HttpConfig {
        path: "/".to_owned(),
        ..HttpConfig::default()
    };
    let running = start_with(server(), config).await;
    let client = McpClient::connect_http("root", format!("http://{}/", running.addr))
        .await
        .expect("connect at the root");
    assert_eq!(client.tool_specs("").await.unwrap().len(), 3);
    running.stop().await;
}
