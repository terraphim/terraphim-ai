//! `terraphim_rlm mcp` over real stdio: the binary is spawned as a child
//! process and spoken to in newline-delimited JSON-RPC, as an MCP client
//! does. Nothing is mocked; the server is the RLM tools in a
//! `terraphim_mcp::server::McpServer`, with a real `TerraphimRlm` and the
//! session it creates at startup.
#![cfg(feature = "mcp-server")]

use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use terraphim_types::McpToolEntry;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const DEADLINE: Duration = Duration::from_secs(30);

/// The protocol version the rmcp 0.9 server pinned. A client asking for it
/// must still get it.
const PROTOCOL_VERSION: &str = "2025-03-26";

struct Session {
    child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    next_id: u64,
}

impl Session {
    fn spawn() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_terraphim_rlm"))
            .arg("mcp")
            // No LLM provider and no 1Password lookup: the tools under test
            // need neither.
            .env_remove("RLM_PROVIDER")
            .env_remove("OPENROUTER_API_KEY")
            .env_remove("LLM_PROXY_URL")
            .env("RLM_SKIP_OP", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn terraphim_rlm mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    async fn send(&mut self, message: Value) {
        let mut line = message.to_string();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    /// Send a request and return its response, skipping any notification
    /// the server sends first.
    async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        loop {
            let line = tokio::time::timeout(DEADLINE, self.stdout.next_line())
                .await
                .expect("server answers in time")
                .unwrap()
                .expect("server keeps stdout open");
            let message: Value = serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("stdout carries only JSON-RPC ({e}): {line}"));
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
        }
    }

    async fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
            .await
    }

    async fn initialize(&mut self) -> Value {
        let response = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "terraphim_rlm-mcp-stdio-test", "version": "0"}
                }),
            )
            .await;
        self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        response
    }

    /// Close stdin and expect the server to exit cleanly.
    async fn close(mut self) {
        drop(self.stdin);
        let status = tokio::time::timeout(DEADLINE, self.child.wait())
            .await
            .expect("server exits once stdin closes")
            .unwrap();
        assert!(status.success(), "server exit status: {status}");
    }
}

/// The text of the one content item of a `tools/call` result.
fn single_text(result: &Value) -> &str {
    let content = result["content"].as_array().expect("content array");
    assert_eq!(content.len(), 1, "one content item: {result}");
    assert_eq!(content[0]["type"], "text");
    content[0]["text"].as_str().expect("text item")
}

#[tokio::test]
async fn serves_initialize_tools_list_and_tools_call_over_stdio() {
    let mut session = Session::spawn();

    // initialize: the identity, the tools capability, and the protocol
    // version the client asked for.
    let init = session.initialize().await;
    let result = &init["result"];
    assert_eq!(result["protocolVersion"], PROTOCOL_VERSION, "{init}");
    assert_eq!(result["serverInfo"]["name"], "terraphim_rlm");
    assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(result["capabilities"]["tools"].is_object(), "{init}");
    assert!(result["capabilities"].get("resources").is_none(), "{init}");

    // tools/list: the eight tools, in order, with the specs get_tools()
    // returns.
    let list = session.request("tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "rlm_code",
            "rlm_bash",
            "rlm_query",
            "rlm_context",
            "rlm_snapshot",
            "rlm_status",
            "mcp_search_tools",
            "mcp_search_skills",
        ]
    );
    for (listed, spec) in tools.iter().zip(terraphim_rlm::RlmMcpService::get_tools()) {
        assert_eq!(listed["title"], spec.title.as_deref().unwrap());
        assert_eq!(listed["description"], spec.description.as_str());
        assert_eq!(&listed["inputSchema"], spec.input_schema_json());
        assert!(listed.get("outputSchema").is_none());
    }
    let status_hints = &tools[5]["annotations"];
    assert_eq!(status_hints["readOnlyHint"], true, "{status_hints}");

    // tools/call: a stateless search, returning the same JSON body as before.
    // The corpus is serialised McpToolEntry values: the tool deserialises
    // each entry strictly (every field but `input_schema` is required, though
    // the input schema documents only `name` and `description` as such), as
    // the rmcp 0.9 server did.
    let corpus = [
        McpToolEntry::new("search_files", "Search for files", "filesystem"),
        McpToolEntry::new("read_file", "Read file contents", "filesystem"),
        McpToolEntry::new("grep_text", "Grep text with regex", "search"),
    ];
    let search = session
        .call_tool(
            "mcp_search_tools",
            json!({"query": "file", "tools": corpus}),
        )
        .await;
    let result = &search["result"];
    assert_eq!(result["isError"], false, "{search}");
    let body: Value = serde_json::from_str(single_text(result)).unwrap();
    assert_eq!(body["query"], "file");
    assert_eq!(body["count"], 2);
    let found: Vec<&str> = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(found, ["search_files", "read_file"]);

    // tools/call into the real RLM: set then read a context variable in the
    // session the server created, with no session_id in the arguments.
    let set = session
        .call_tool(
            "rlm_context",
            json!({"action": "set", "key": "greeting", "value": "hello"}),
        )
        .await;
    assert_eq!(set["result"]["isError"], false, "{set}");
    let get = session
        .call_tool("rlm_context", json!({"action": "get", "key": "greeting"}))
        .await;
    let body: Value = serde_json::from_str(single_text(&get["result"])).unwrap();
    assert_eq!(
        body,
        json!({"action": "get", "key": "greeting", "value": "hello"})
    );

    // Errors keep their JSON-RPC codes: missing arguments are invalid params
    // (-32602) with the same message, an unknown action too, and an unknown
    // tool is method not found (-32601).
    let missing = session
        .call_tool("mcp_search_tools", json!({"query": "x"}))
        .await;
    assert_eq!(missing["error"]["code"], -32602, "{missing}");
    assert_eq!(missing["error"]["message"], "Missing 'tools' parameter");
    let bad_action = session
        .call_tool("rlm_snapshot", json!({"action": "explode"}))
        .await;
    assert_eq!(bad_action["error"]["code"], -32602, "{bad_action}");
    assert_eq!(bad_action["error"]["message"], "Invalid action: explode");
    let unknown = session.call_tool("rlm_nope", json!({})).await;
    assert_eq!(unknown["error"]["code"], -32601, "{unknown}");

    session.close().await;
}
