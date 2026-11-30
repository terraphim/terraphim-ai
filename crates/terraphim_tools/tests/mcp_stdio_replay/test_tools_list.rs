//! `tests/test_tools_list.rs` (10765b3).

use serde_json::json;

use crate::support::{HermeticRoot, Server};

/// `test_tools_list_only` (test_tools_list.rs:24): `--verbose`, the hermetic
/// root as working directory, the "MCP Test Client" initialize request.
#[test]
fn test_tools_list_only() {
    let root = HermeticRoot::new();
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
    // The initialize response carries `result` (checked by Server::start).
    assert!(server.initialize_result.is_object());
    let tools = server.list_tools();
    assert!(!tools.is_empty(), "tools/list returned no tools");
}
