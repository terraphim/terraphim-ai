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

/// Not a replay: the tools over terraphim_lsp_core, terraphim_sessions and
/// terraphim_mcp_search, which the MCP server never had, are listed after
/// its tools with the registry's specs, and answer `tools/call` over stdio.
#[test]
fn tools_list_includes_the_tools_over_the_newer_crates() {
    let registry = terraphim_tools::ToolRegistry::with_builtin_tools();
    let root = HermeticRoot::new();
    let mut server = Server::start(&root, root.path(), &[]);
    let tools = server.list_tools();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    let added = ["kg_analyse", "sessions_search", "mcp_tool_search"];
    assert_eq!(names[names.len() - added.len()..], added, "{names:?}");
    assert_eq!(names.len(), 26 + added.len());
    for name in added {
        let listed = tools.iter().find(|t| t["name"] == name).unwrap();
        let spec = registry.get(name).unwrap().spec();
        assert_eq!(listed["description"], spec.description.as_str());
        assert_eq!(&listed["inputSchema"], spec.input_schema_json(), "{name}");
    }

    // kg_analyse over the repo's Engineering thesaurus.
    let thesaurus = std::fs::read_to_string(
        crate::support::repo_root().join("terraphim_server/fixtures/thesaurus_Default.json"),
    )
    .unwrap();
    let result = server.call(
        "kg_analyse",
        json!({"text": "An RFQ for quality management.", "thesaurus_json": thesaurus}),
    );
    assert_eq!(result.is_error(), Some(false));
    let analysis: serde_json::Value = serde_json::from_str(result.text(1).unwrap()).unwrap();
    let terms: Vec<&str> = analysis["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["term"].as_str().unwrap())
        .collect();
    assert_eq!(terms, ["rfq", "quality management"]);
    assert_eq!(analysis["matches"][0]["range"]["start"]["utf16"], 3);

    // mcp_tool_search over the harness's own catalogue (its tools/list).
    let result = server.call("mcp_tool_search", json!({"query": "rlm"}));
    assert_eq!(result.is_error(), Some(false));
    let hits: serde_json::Value = serde_json::from_str(result.text(1).unwrap()).unwrap();
    let hit_names: Vec<&str> = hits
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["name"].as_str().unwrap())
        .collect();
    let expected: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| {
            let tool = tools.iter().find(|t| t["name"] == *n).unwrap();
            format!("{} {}", n, tool["description"].as_str().unwrap())
                .to_lowercase()
                .contains("rlm")
        })
        .collect();
    assert_eq!(hit_names, expected);

    // sessions_search in the hermetic HOME, which holds no sessions.
    let result = server.call("sessions_search", json!({"query": "tokio"}));
    assert_eq!(result.is_error(), Some(false));
    assert_eq!(
        result.text(0),
        Some("Found 0 sessions matching 'tokio' among 0 sessions")
    );
}
