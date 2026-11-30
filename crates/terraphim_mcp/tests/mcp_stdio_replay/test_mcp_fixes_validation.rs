//! `tests/test_mcp_fixes_validation.rs` (10765b3), replayed verbatim through
//! [`crate::support::rmcp_client`]: the bodies are the original's, with the
//! `println!` diagnostics removed and the child-process start replaced by
//! `Service::start` with the same arguments.

use crate::support::rmcp_client::{CallToolRequestParam, Service};
use anyhow::Result;
use serde_json::json;

/// Test that MCP server properly separates logs from JSON-RPC responses
/// test_mcp_fixes_validation.rs:11
#[tokio::test]
async fn test_mcp_log_separation_and_tools() -> Result<()> {
    // Cargo builds terraphim_mcp_server before this test runs; a nested
    // `cargo build` would deadlock on the outer build lock. Refs #113.

    let service = Service::start(&[]);

    // Test 1: List tools to verify server is working
    let tools = service.list_tools(Default::default()).await?;

    // Verify we have expected tools
    let expected_tools = vec![
        "search",
        "autocomplete_terms",
        "find_matches",
        "load_thesaurus",
        "update_config_tool",
    ];

    // The original only logged whether each of these is listed.
    for expected_tool in &expected_tools {
        let _tool_found = tools.tools.iter().any(|t| t.name == *expected_tool);
    }

    assert!(
        !tools.tools.is_empty(),
        "Should have at least some tools available"
    );

    // Test 2: Test autocomplete functionality
    let _autocomplete_result = service
        .call_tool(CallToolRequestParam {
            name: "autocomplete_terms".into(),
            arguments: json!({
                "query": "terra",
                "limit": 5
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test 3: Test search functionality (should work without errors even if no results)
    let _search_result = service
        .call_tool(CallToolRequestParam {
            name: "search".into(),
            arguments: json!({
                "query": "test",
                "limit": 5
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test 4: Test thesaurus loading
    let _thesaurus_result = service
        .call_tool(CallToolRequestParam {
            name: "load_thesaurus".into(),
            arguments: json!({
                "role_name": "Default",
                // Use local KG that exists in this repo; avoids needing role config automata_path
                "automata_path": "docs/src/kg"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    Ok(())
}

/// Test MCP server with role switching and configuration updates
/// test_mcp_fixes_validation.rs:115
#[tokio::test]
async fn test_mcp_role_configuration() -> Result<()> {
    let service = Service::start(&[]);

    // Test configuration update
    let test_config = json!({
        "roles": {
            "Test Role": {
                "name": "Test Role",
                "shortname": "test",
                "relevance_function": "TitleScorer",
                "theme": "lumen",
                "haystacks": [],
                "kg": null,
                "terraphim_it": false,
                "extra": {}
            }
        },
        "selected_role": "Test Role",
        "default_role": "Test Role",
        "global_shortcut": "Ctrl+Space"
    });

    let _config_result = service
        .call_tool(CallToolRequestParam {
            name: "update_config_tool".into(),
            arguments: json!({
                "config_str": test_config.to_string()
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test search with updated config
    let _search_result = service
        .call_tool(CallToolRequestParam {
            name: "search".into(),
            arguments: json!({
                "query": "test",
                "role": "Test Role",
                "limit": 3
            })
            .as_object()
            .cloned(),
        })
        .await?;

    Ok(())
}

/// Test text processing tools (find_matches, replace_matches, etc.)
/// test_mcp_fixes_validation.rs:187
#[tokio::test]
async fn test_mcp_text_processing_tools() -> Result<()> {
    let service = Service::start(&[]);

    // Test find_matches
    let _find_result = service
        .call_tool(CallToolRequestParam {
            name: "find_matches".into(),
            arguments: json!({
                "text": "This is a test document with some test words",
                "patterns": ["test", "document"]
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test replace_matches
    let _replace_result = service
        .call_tool(CallToolRequestParam {
            name: "replace_matches".into(),
            arguments: json!({
                "text": "This is a test document",
                "patterns": ["test"],
                "replacement": "sample",
                // required by tool schema
                "link_type": "PlainText"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test extract_paragraphs_from_automata
    let _extract_result = service
        .call_tool(CallToolRequestParam {
            name: "extract_paragraphs_from_automata".into(),
            arguments: json!({
                "text": "First paragraph.\n\nSecond paragraph with test content.\n\nThird paragraph.",
                "terms": ["test"]
            })
            .as_object()
            .cloned(),
        })
        .await?;

    Ok(())
}
