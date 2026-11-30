//! `tests/test_selected_role_usage.rs` (10765b3), replayed verbatim through
//! [`crate::support::rmcp_client`]: the bodies are the original's, with the
//! `println!` diagnostics removed and the child-process start replaced by
//! `Service::start` with the same arguments.

use crate::support::rmcp_client::{CallToolRequestParam, Service};
use anyhow::Result;
use serde_json::json;

/// Test that MCP server properly uses the selected role for responses
/// test_selected_role_usage.rs:11
#[tokio::test]
async fn test_mcp_server_uses_selected_role() -> Result<()> {
    let service = Service::start(&["--profile", "desktop"]);

    // Step 1: Configure with Terraphim Engineer as selected role
    let current_dir = std::env::current_dir()?;
    let workspace_root = current_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| anyhow::anyhow!("Cannot find workspace root"))?;
    let kg_path = workspace_root.join("docs/src/kg");

    let config_with_selected_role = json!({
        "roles": {
            "Default": {
                "shortname": "default",
                "name": "Default",
                "relevance_function": "title-scorer",
                "theme": "lumen",
                "terraphim_it": false,
                "kg": null,
                "haystacks": [{
                    "location": workspace_root.join("docs/src").to_string_lossy().to_string(),
                    "service": "Ripgrep",
                    "read_only": true,
                    "atomic_server_secret": null,
                    "extra_parameters": {}
                }],
                "extra": {}
            },
            "Terraphim Engineer": {
                "shortname": "terraphim_engineer",
                "name": "Terraphim Engineer",
                "relevance_function": "terraphim-graph",
                "theme": "lumen",
                "terraphim_it": true,
                "kg": {
                    "automata_path": null,
                    "knowledge_graph_local": {
                        "input_type": "markdown",
                        "path": kg_path.to_string_lossy().to_string()
                    },
                    "public": true,
                    "publish": true
                },
                "haystacks": [{
                    "location": workspace_root.join("docs/src").to_string_lossy().to_string(),
                    "service": "Ripgrep",
                    "read_only": true,
                    "atomic_server_secret": null,
                    "extra_parameters": {}
                }],
                "extra": {}
            }
        },
        "selected_role": "Terraphim Engineer",
        "default_role": "Default",
        "global_shortcut": "Ctrl+Space"
    });

    let _config_result = service
        .call_tool(CallToolRequestParam {
            name: "update_config_tool".into(),
            arguments: json!({
                "config_str": config_with_selected_role.to_string()
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Step 2: Build autocomplete index for selected role
    let _build_result = service
        .call_tool(CallToolRequestParam {
            name: "build_autocomplete_index".into(),
            arguments: json!({}) // No role specified - should use selected role
                .as_object()
                .cloned(),
        })
        .await?;

    // Step 3: Test autocomplete without specifying role (should use selected role)
    let _autocomplete_result = service
        .call_tool(CallToolRequestParam {
            name: "autocomplete_terms".into(),
            arguments: json!({
                "query": "terraphim",
                "limit": 5
                // No role parameter - should use selected role automatically
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Step 4: Test extract_paragraphs without specifying role
    let text_with_kg_terms = r#"
    The Terraphim Graph system uses advanced graph embeddings for semantic search.

    The haystack component serves as a datasource for the system. Multiple haystacks
    can be configured to provide different types of data sources.

    The service layer coordinates between different components and acts as middleware
    between the user interface and the data processing components.
    "#;

    let _extract_result = service
        .call_tool(CallToolRequestParam {
            name: "extract_paragraphs_from_automata".into(),
            arguments: json!({
                "text": text_with_kg_terms,
                "include_term": true
                // No role parameter - should use selected role
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Step 5: Test connectivity without specifying role
    let _connectivity_result = service
        .call_tool(CallToolRequestParam {
            name: "is_all_terms_connected_by_path".into(),
            arguments: json!({
                "text": "The haystack provides service functionality as a datasource for the system."
                // No role parameter - should use selected role
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Step 6: Test search without specifying role
    let _search_result = service
        .call_tool(CallToolRequestParam {
            name: "search".into(),
            arguments: json!({
                "query": "terraphim",
                "limit": 3
                // No role parameter - should use selected role
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Step 7: Change selected role and test again
    let mut config_default_selected = config_with_selected_role.clone();
    config_default_selected["selected_role"] = json!("Default");

    let _config_change_result = service
        .call_tool(CallToolRequestParam {
            name: "update_config_tool".into(),
            arguments: json!({
                "config_str": config_default_selected.to_string()
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test autocomplete with Default role selected (should fail or behave differently)
    let _default_autocomplete = service
        .call_tool(CallToolRequestParam {
            name: "autocomplete_terms".into(),
            arguments: json!({
                "query": "test",
                "limit": 3
                // No role parameter - should now use Default role
            })
            .as_object()
            .cloned(),
        })
        .await?;

    Ok(())
}

/// Test that role parameter overrides selected role when provided
/// test_selected_role_usage.rs:251
#[tokio::test]
async fn test_role_parameter_overrides_selected_role() -> Result<()> {
    let service = Service::start(&["--profile", "desktop"]);

    // Set up config with Default as selected role but Terraphim Engineer available
    let current_dir = std::env::current_dir()?;
    let workspace_root = current_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| anyhow::anyhow!("Cannot find workspace root"))?;
    let kg_path = workspace_root.join("docs/src/kg");

    let config = json!({
        "roles": {
            "Default": {
                "shortname": "default",
                "name": "Default",
                "relevance_function": "title-scorer",
                "theme": "lumen",
                "terraphim_it": false,
                "kg": null,
                "haystacks": [{
                    "location": workspace_root.join("docs/src").to_string_lossy().to_string(),
                    "service": "Ripgrep",
                    "read_only": true,
                    "atomic_server_secret": null,
                    "extra_parameters": {}
                }],
                "extra": {}
            },
            "Terraphim Engineer": {
                "shortname": "terraphim_engineer",
                "name": "Terraphim Engineer",
                "relevance_function": "terraphim-graph",
                "theme": "lumen",
                "terraphim_it": true,
                "kg": {
                    "automata_path": null,
                    "knowledge_graph_local": {
                        "input_type": "markdown",
                        "path": kg_path.to_string_lossy().to_string()
                    },
                    "public": true,
                    "publish": true
                },
                "haystacks": [{
                    "location": workspace_root.join("docs/src").to_string_lossy().to_string(),
                    "service": "Ripgrep",
                    "read_only": true,
                    "atomic_server_secret": null,
                    "extra_parameters": {}
                }],
                "extra": {}
            }
        },
        "selected_role": "Default",  // Default is selected
        "default_role": "Default",
        "global_shortcut": "Ctrl+Space"
    });

    let _config_result = service
        .call_tool(CallToolRequestParam {
            name: "update_config_tool".into(),
            arguments: json!({
                "config_str": config.to_string()
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Build index for Terraphim Engineer specifically
    let _build_result = service
        .call_tool(CallToolRequestParam {
            name: "build_autocomplete_index".into(),
            arguments: json!({
                "role": "Terraphim Engineer"  // Explicit role parameter
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test 1: Call without role parameter (should use Default - selected role)
    let _default_result = service
        .call_tool(CallToolRequestParam {
            name: "autocomplete_terms".into(),
            arguments: json!({
                "query": "test",
                "limit": 3
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test 2: Call with explicit role parameter (should override selected role)
    let _explicit_role_result = service
        .call_tool(CallToolRequestParam {
            name: "autocomplete_terms".into(),
            arguments: json!({
                "query": "terraphim",
                "limit": 3,
                "role": "Terraphim Engineer"  // Explicit role parameter overrides selected
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test 3: Advanced functions with explicit role
    let _extract_explicit = service
        .call_tool(CallToolRequestParam {
            name: "extract_paragraphs_from_automata".into(),
            arguments: json!({
                "text": "The haystack provides service functionality for graph embeddings.",
                "include_term": true,
                "role": "Terraphim Engineer"  // Explicit role
            })
            .as_object()
            .cloned(),
        })
        .await?;

    Ok(())
}
