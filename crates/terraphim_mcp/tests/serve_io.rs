//! `McpServer::serve_io` over a real in-process byte stream: the two ends of
//! a `tokio::io::duplex` pair, the server on one and a newline-delimited
//! JSON-RPC client on the other. The tool is a real `terraphim_tools::Tool`;
//! nothing imitates an MCP peer.

mod io_session;

use io_session::Session;
use serde_json::{Value, json};
use terraphim_mcp::server::{McpServer, ServerIdentity};
use terraphim_tools::{
    Content, Tool, ToolAnnotations, ToolContext, ToolOutput, ToolRegistry, ToolResult, ToolSpec,
};
use tokio::io::BufReader;

const CAPABILITY: &str = "terraphim.test.reverse";

/// Reverses the string it is given and reports the transport it saw.
struct Reverse(ToolSpec);

impl Reverse {
    fn new() -> Self {
        Self(ToolSpec::new(
            "reverse",
            "Reverse",
            "Reverse a string.",
            json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"]
            }),
            ToolAnnotations::READ_ONLY_CLOSED,
            CAPABILITY,
        ))
    }
}

#[async_trait::async_trait]
impl Tool for Reverse {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let text = args["text"].as_str().unwrap_or_default();
        let reversed: String = text.chars().rev().collect();
        let transport = format!("{:?}", ctx.request().map(|request| request.transport()));
        Ok(ToolOutput::success(vec![
            Content::text(reversed),
            Content::text(transport),
        ]))
    }
}

fn server() -> McpServer {
    let mut registry = ToolRegistry::new();
    registry.register(Reverse::new()).unwrap();
    McpServer::builder(registry, ToolContext::new().with_grants([CAPABILITY]))
        .identity(ServerIdentity::new("serve-io-test", "1.2.3"))
        .build()
}

#[tokio::test]
async fn serves_initialize_tools_list_and_tools_call_over_a_duplex_pair() {
    let (client_end, server_end) = tokio::io::duplex(64 * 1024);
    let (server_read, server_write) = tokio::io::split(server_end);
    let serving = tokio::spawn(server().serve_io(server_read, server_write));

    let (client_read, client_write) = tokio::io::split(client_end);
    let mut session = Session::new(BufReader::new(client_read), client_write);

    let initialize = session.initialize().await;
    let info = &initialize["result"]["serverInfo"];
    assert_eq!(info["name"], "serve-io-test", "{initialize}");
    assert_eq!(info["version"], "1.2.3", "{initialize}");
    assert!(
        initialize["result"]["capabilities"]["tools"].is_object(),
        "{initialize}"
    );

    let list = session.request("tools/list", json!({})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools/list result: {list}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["reverse"]);

    let call = session
        .request(
            "tools/call",
            json!({"name": "reverse", "arguments": {"text": "terraphim"}}),
        )
        .await;
    let result = &call["result"];
    assert_eq!(result["isError"], false, "{call}");
    assert_eq!(result["content"][0]["text"], "mihparret", "{call}");
    // A caller-provided stream is a stdio-like session.
    assert_eq!(result["content"][1]["text"], "Some(Stdio)", "{call}");

    let unknown = session
        .request("tools/call", json!({"name": "absent", "arguments": {}}))
        .await;
    assert!(unknown["error"].is_object(), "{unknown}");

    // Every line the server wrote is a JSON-RPC 2.0 message.
    let received = session.finish().await;
    for line in &received {
        let message: Value = serde_json::from_str(line).unwrap();
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
    }

    // The peer hung up, so the session ends cleanly.
    serving
        .await
        .expect("the serving task does not panic")
        .expect("serve_io returns Ok when the peer disconnects");
}
