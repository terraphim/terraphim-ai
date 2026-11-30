//! `tests/mcp_autocomplete_e2e_test.rs` (10765b3).
//!
//! The configuration is built as the original built it: a Logseq thesaurus
//! of this repository's `docs/src/kg`, saved and reloaded through the real
//! in-memory persistence, written to a per-test JSON file used as the role's
//! `automata_path`. The server is started with no arguments (the desktop
//! profile). Differences are environmental only: each test has its own
//! hermetic root, so `#[serial]` and the process-wide `set_env_var` calls are
//! not needed, and the CI-only `--features zlob --release` server arguments,
//! which the server's argument parser rejects, are not passed.

use serde_json::{Value, json};
use terraphim_automata::builder::{Logseq, ThesaurusBuilder};
use terraphim_config::{ConfigBuilder, Role};
use terraphim_persistence::{DeviceStorage, Persistable};

use crate::support::{CallResult, HermeticRoot, Server, repo_root};

/// `create_autocomplete_test_config` (mcp_autocomplete_e2e_test.rs:78).
pub(crate) async fn create_autocomplete_test_config(root: &HermeticRoot) -> String {
    let _ = DeviceStorage::init_memory_only().await;
    let docs_src_path = repo_root().join("docs/src");
    let kg_path = docs_src_path.join("kg");
    assert!(
        kg_path.exists(),
        "Knowledge graph directory not found: {kg_path:?}"
    );
    assert!(
        kg_path.join("terraphim-graph.md").exists(),
        "terraphim-graph.md not found in kg directory"
    );

    let mut thesaurus = Logseq::default()
        .build("Terraphim Engineer".to_string(), kg_path.clone())
        .await
        .expect("build thesaurus");
    thesaurus.save().await.expect("save thesaurus");
    thesaurus = thesaurus.load().await.expect("reload thesaurus");

    let thesaurus_path = root
        .path()
        .join("terraphim_engineer_autocomplete_thesaurus.json");
    std::fs::write(
        &thesaurus_path,
        serde_json::to_string_pretty(&thesaurus).unwrap(),
    )
    .unwrap();

    let role: Role = serde_json::from_value(json!({
        "shortname": "Terraphim Engineer",
        "name": "Terraphim Engineer",
        "relevance_function": "terraphim-graph",
        "terraphim_it": true,
        "theme": "lumen",
        "kg": {
            "automata_path": {"Local": thesaurus_path},
            "knowledge_graph_local": {"input_type": "markdown", "path": kg_path},
            "public": true,
            "publish": true
        },
        "haystacks": [{
            "location": docs_src_path.to_string_lossy(),
            "service": "Ripgrep",
            "read_only": true,
            "atomic_server_secret": null,
            "extra_parameters": {},
            "fetch_content": false
        }],
        "llm_enabled": false,
        "llm_api_key": null,
        "llm_model": null,
        "llm_auto_summarize": false,
        "llm_chat_enabled": false,
        "llm_chat_system_prompt": null,
        "llm_chat_model": null,
        "llm_context_window": 4096,
        "llm_router_enabled": false,
        "llm_router_config": null
    }))
    .expect("role");
    let mut config = ConfigBuilder::new()
        .global_shortcut("Ctrl+Shift+T")
        .add_role("Terraphim Engineer", role)
        .build()
        .expect("config");
    config.selected_role = terraphim_types::RoleName::new("Terraphim Engineer");
    serde_json::to_string_pretty(&config).unwrap()
}

/// `start_mcp_server` (mcp_autocomplete_e2e_test.rs:180): no arguments.
fn start(root: &HermeticRoot) -> Server {
    Server::start(root, root.path(), &[])
}

fn first_text(result: &CallResult) -> Option<String> {
    result.text(0).map(str::to_owned)
}

/// Config update then index build for "Terraphim Engineer".
async fn configured_server(root: &HermeticRoot) -> (Server, CallResult, CallResult) {
    let config_json = create_autocomplete_test_config(root).await;
    let mut server = start(root);
    let update = server.call("update_config_tool", json!({"config_str": config_json}));
    let build = server.call(
        "build_autocomplete_index",
        json!({"role": "Terraphim Engineer"}),
    );
    (server, update, build)
}

/// mcp_autocomplete_e2e_test.rs:197
#[tokio::test]
async fn test_build_autocomplete_index_terraphim_engineer() {
    let root = HermeticRoot::new();
    let (_server, update_result, build_result) = configured_server(&root).await;
    assert!(update_result.is_error() != Some(true));
    assert!(build_result.is_error() != Some(true));
    let content_text = first_text(&build_result)
        .unwrap_or_else(|| panic!("No content returned from build_autocomplete_index"));
    assert!(content_text.contains("Autocomplete index built successfully"));
    assert!(content_text.contains("Terraphim Engineer"));
}

/// mcp_autocomplete_e2e_test.rs:252
#[tokio::test]
#[ignore = "Test expects specific autocomplete results that may not be available"]
async fn test_fuzzy_autocomplete_search_kg_terms() {
    let root = HermeticRoot::new();
    let (mut server, _update, build_result) = configured_server(&root).await;
    assert!(build_result.is_error() != Some(true));
    let test_queries: Vec<(&str, Vec<&str>)> = vec![
        ("terrapi", vec!["terraphim-graph"]),
        ("graph", vec!["terraphim-graph", "graph embeddings"]),
        ("embedd", vec!["graph embeddings"]),
        ("hayst", vec!["haystack"]),
        ("servic", vec!["service"]),
        ("machine", vec![]),
    ];
    for (query, expected_terms) in test_queries {
        let search_result = server.call(
            "fuzzy_autocomplete_search",
            json!({"query": query, "similarity": 0.6, "limit": 10}),
        );
        assert!(search_result.is_error() != Some(true));
        if let Some(summary_text) = first_text(&search_result)
            && !expected_terms.is_empty()
        {
            assert!(summary_text.contains("Found"));
            assert!(!summary_text.contains("Found 0"));
        }
    }
}

/// mcp_autocomplete_e2e_test.rs:353
#[tokio::test]
async fn test_levenshtein_autocomplete_search_kg_terms() {
    let root = HermeticRoot::new();
    let (mut server, _update, build_result) = configured_server(&root).await;
    assert!(build_result.is_error() != Some(true));
    for (query, max_edit_distance) in [("graph", 1), ("grap", 1), ("graff", 2), ("terrapi", 2)] {
        let search_result = server.call(
            "fuzzy_autocomplete_search_levenshtein",
            json!({"query": query, "max_edit_distance": max_edit_distance, "limit": 10}),
        );
        assert!(search_result.is_error() != Some(true));
    }
}

/// mcp_autocomplete_e2e_test.rs:432
#[tokio::test]
async fn test_autocomplete_algorithm_comparison() {
    let root = HermeticRoot::new();
    let (mut server, _update, build_result) = configured_server(&root).await;
    assert!(build_result.is_error() != Some(true));
    for query in ["terrapi", "graff", "embedd", "servic"] {
        server.call(
            "fuzzy_autocomplete_search",
            json!({"query": query, "similarity": 0.6, "limit": 5}),
        );
        server.call(
            "fuzzy_autocomplete_search_levenshtein",
            json!({"query": query, "max_edit_distance": 2, "limit": 5}),
        );
    }
}

/// mcp_autocomplete_e2e_test.rs:521
#[tokio::test]
#[ignore = "Test expects specific autocomplete results that may not be available"]
async fn test_autocomplete_terms_tool() {
    let root = HermeticRoot::new();
    let (mut server, _update, build_result) = configured_server(&root).await;
    assert!(build_result.is_error() != Some(true));
    let ac_result = server.call(
        "autocomplete_terms",
        json!({"query": "terraph", "limit": 8}),
    );
    assert!(ac_result.is_error() != Some(true));
    if let Some(text) = first_text(&ac_result) {
        assert!(text.contains("Found"));
    }
    let all_texts: Vec<String> = ac_result
        .content()
        .iter()
        .skip(1)
        .filter_map(|c| c.get("text").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let has_graph_related = all_texts.iter().any(|t| t.to_lowercase().contains("graph"));
    assert!(
        has_graph_related,
        "Autocomplete should include graph-related synonyms via concept expansion: {all_texts:?}"
    );
}

/// mcp_autocomplete_e2e_test.rs:579
///
/// One `autocomplete_with_snippets` call searches the whole of `docs/src`
/// once per suggestion and takes about two minutes on a debug build, so the
/// test is opt-in: `TERRAPHIM_TOOLS_REPLAY_SLOW=1 cargo test -p terraphim_tools
/// --features mcp-harness --test mcp_stdio_replay -- --ignored
/// test_autocomplete_with_snippets_tool`. Without the variable it fails.
#[tokio::test]
#[ignore = "slow: set TERRAPHIM_TOOLS_REPLAY_SLOW=1"]
async fn test_autocomplete_with_snippets_tool() {
    assert_eq!(
        std::env::var("TERRAPHIM_TOOLS_REPLAY_SLOW").as_deref(),
        Ok("1"),
        "set TERRAPHIM_TOOLS_REPLAY_SLOW=1 to run this slow replay"
    );
    let root = HermeticRoot::new();
    let (server, _update, _build) = configured_server(&root).await;
    let mut server = server.with_timeout(std::time::Duration::from_secs(600));
    let ac_result = server.call(
        "autocomplete_with_snippets",
        json!({"query": "graph", "limit": 5}),
    );
    assert!(ac_result.is_error() != Some(true));
    assert!(!ac_result.content().is_empty());
}

/// mcp_autocomplete_e2e_test.rs:626
#[tokio::test]
async fn test_autocomplete_error_handling() {
    let root = HermeticRoot::new();
    let mut server = start(&root);
    let invalid_role: Role = serde_json::from_value(json!({
        "shortname": "Invalid Role",
        "name": "Invalid Role",
        "relevance_function": "title-scorer",
        "terraphim_it": false,
        "theme": "spacelab",
        "kg": null,
        "haystacks": [],
        "llm_enabled": false,
        "llm_api_key": null,
        "llm_model": null,
        "llm_auto_summarize": false,
        "llm_chat_enabled": false,
        "llm_chat_system_prompt": null,
        "llm_chat_model": null,
        "llm_context_window": 4096,
        "llm_router_enabled": false,
        "llm_router_config": null
    }))
    .expect("role");
    let invalid_config = ConfigBuilder::new()
        .add_role("Invalid Role", invalid_role)
        .build()
        .expect("config");
    let config_json = serde_json::to_string_pretty(&invalid_config).unwrap();
    server.call("update_config_tool", json!({"config_str": config_json}));

    let build_result = server.call("build_autocomplete_index", json!({"role": "Invalid Role"}));
    assert!(build_result.is_error() == Some(true));
    if let Some(error_text) = first_text(&build_result) {
        assert!(error_text.contains("does not use knowledge graph ranking"));
    }

    let search_result = server.call(
        "fuzzy_autocomplete_search",
        json!({"query": "test", "similarity": 0.6, "limit": 5}),
    );
    assert!(search_result.is_error() == Some(true));
    if let Some(error_text) = first_text(&search_result) {
        assert!(error_text.contains("Autocomplete index not built"));
    }
}

/// mcp_autocomplete_e2e_test.rs:724
#[tokio::test]
async fn test_role_specific_autocomplete() {
    let root = HermeticRoot::new();
    let (mut server, _update, build_result) = configured_server(&root).await;
    assert!(build_result.is_error() != Some(true));
    for query in ["terraphim", "graph", "haystack", "service"] {
        let search_result = server.call(
            "fuzzy_autocomplete_search",
            json!({"query": query, "similarity": 0.5, "limit": 10}),
        );
        assert!(search_result.is_error() != Some(true));
        if let Some(summary_text) = first_text(&search_result) {
            assert!(summary_text.contains("Found"));
        }
    }
    let build_default_result = server.call("build_autocomplete_index", json!({}));
    assert!(build_default_result.is_error() != Some(true));
    if let Some(content_text) = first_text(&build_default_result) {
        assert!(content_text.contains("Terraphim Engineer"));
    }
}
