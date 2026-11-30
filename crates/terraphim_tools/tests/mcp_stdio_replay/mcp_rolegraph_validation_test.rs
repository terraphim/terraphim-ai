//! `tests/mcp_rolegraph_validation_test.rs` (10765b3).
//!
//! `create_terraphim_engineer_config` builds the same configuration as
//! `mcp_autocomplete_e2e_test.rs`, except that it wrote the thesaurus to the
//! fixed path `$TMPDIR/terraphim_engineer_thesaurus.json`; here it goes to
//! the test's own hermetic root. The server starts with no arguments.

use serde_json::json;

use crate::mcp_autocomplete_e2e_test::create_autocomplete_test_config;
use crate::support::{CallResult, HermeticRoot, Server};

fn resource_count(result: &CallResult) -> usize {
    result.resources().len()
}

/// mcp_rolegraph_validation_test.rs:133
#[tokio::test]
async fn test_mcp_server_terraphim_engineer_search() {
    let root = HermeticRoot::new();
    let config_json = create_autocomplete_test_config(&root).await;
    let mut server = Server::start(&root, root.path(), &[]);
    let config_result = server.call("update_config_tool", json!({"config_str": config_json}));
    if config_result.is_error().unwrap_or(false) {
        panic!("Failed to update config: {config_result:?}");
    }
    for query in [
        "terraphim-graph",
        "graph embeddings",
        "graph",
        "knowledge graph based embeddings",
        "terraphim graph scorer",
    ] {
        let search_result = server.call("search", json!({"query": query, "limit": 5}));
        if search_result.is_error().unwrap_or(false) {
            panic!("Search failed for '{query}': {search_result:?}");
        }
    }
}

/// mcp_rolegraph_validation_test.rs:280
#[tokio::test]
async fn test_mcp_role_switching_before_search() {
    let root = HermeticRoot::new();
    let mut server = Server::start(&root, root.path(), &[]);
    let default_search = server.call("search", json!({"query": "terraphim-graph", "limit": 3}));
    let _default_results = resource_count(&default_search);

    let config_json = create_autocomplete_test_config(&root).await;
    let config_result = server.call("update_config_tool", json!({"config_str": config_json}));
    assert!(
        !config_result.is_error().unwrap_or(false),
        "Config update should succeed"
    );
    let updated_search = server.call("search", json!({"query": "terraphim-graph", "limit": 3}));
    let updated_results = resource_count(&updated_search);
    assert!(
        updated_results > 0,
        "Terraphim Engineer configuration should find documents for 'terraphim-graph'"
    );
}

/// mcp_rolegraph_validation_test.rs:614
#[tokio::test]
async fn test_mcp_search_uses_selected_role() {
    let root = HermeticRoot::new();
    let config_json = create_autocomplete_test_config(&root).await;
    let mut server = Server::start(&root, root.path(), &[]);
    let config_result = server.call("update_config_tool", json!({"config_str": config_json}));
    assert!(
        !config_result.is_error().unwrap_or(false),
        "Config update should succeed"
    );
    let search_without_role =
        server.call("search", json!({"query": "terraphim-graph", "limit": 5}));
    assert!(
        !search_without_role.is_error().unwrap_or(false),
        "Search without role should succeed"
    );
    let results_without_role = resource_count(&search_without_role);
    let search_with_role = server.call(
        "search",
        json!({"query": "terraphim-graph", "role": "Terraphim Engineer", "limit": 5}),
    );
    assert!(
        !search_with_role.is_error().unwrap_or(false),
        "Search with role should succeed"
    );
    let results_with_role = resource_count(&search_with_role);
    assert_eq!(
        results_without_role, results_with_role,
        "Search without role parameter should return same results as search with explicit role parameter"
    );
    // The original only logs this one, whatever it returns.
    server.call(
        "search",
        json!({"query": "terraphim-graph", "role": "Default", "limit": 5}),
    );
    let graph_search = server.call("search", json!({"query": "graph", "limit": 3}));
    assert!(
        !graph_search.is_error().unwrap_or(false),
        "Graph search should succeed"
    );
}
