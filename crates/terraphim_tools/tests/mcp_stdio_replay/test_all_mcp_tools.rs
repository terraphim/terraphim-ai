//! `tests/test_all_mcp_tools.rs` (10765b3).

use serde_json::{Value, json};

use crate::support::{HermeticRoot, Server};

/// `test_all_mcp_tools` (test_all_mcp_tools.rs:27). Each call, all with id 99
/// as in the original, must answer with valid JSON carrying `result` or
/// `error`. `find_files` and `grep_files` are not registered names, so the
/// server answered them with a JSON-RPC error, as the harness does.
#[test]
fn test_all_mcp_tools() {
    let root = HermeticRoot::new();
    let path = root.path().to_string_lossy().into_owned();
    let mut server = Server::start_with_initialize(
        &root,
        root.path(),
        &["--verbose"],
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "clientInfo": {"name": "MCP Test Client", "version": "1.0.0"}
        }),
    );
    let tools = server.list_tools();
    assert!(!tools.is_empty(), "tools/list returned no tools");

    for (tool, arguments) in [
        (
            "json_decode",
            json!({"jsonlines": "{\"a\":1}\n{\"b\":2}\n"}),
        ),
        (
            "find_files",
            json!({"query": "non-existent-prefix", "path": path, "limit": 5}),
        ),
        (
            "grep_files",
            json!({"query": "no-such-pattern-xyzzy", "path": path, "limit": 5}),
        ),
    ] {
        let response: Value = server.request_with_id(
            99,
            "tools/call",
            json!({"name": tool, "arguments": arguments}),
        );
        assert!(
            response.get("result").is_some() || response.get("error").is_some(),
            "{tool} response must carry result or error: {response}"
        );
    }
}
