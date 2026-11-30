//! `tests/integration_test.rs` (10765b3).
//!
//! The configuration is `ConfigBuilder::new().build_default_server()` built in
//! the test process, as in the original, with every role's haystack replaced
//! by this repository's `docs/src`. Its `Engineer` and `System Operator`
//! roles keep the profile's remote `automata_path`, so the server reaches for
//! the network when it builds a configuration state. The server starts with
//! no arguments.

use serde_json::json;
use terraphim_config::{ConfigBuilder, Haystack, ServiceType};

use crate::support::{CallResult, HermeticRoot, Server, repo_root};

/// `create_test_config` (integration_test.rs:46).
fn create_test_config() -> String {
    let mut config = ConfigBuilder::new()
        .build_default_server()
        .build()
        .expect("Failed to build test configuration");
    let docs_src_path = repo_root().join("docs/src");
    for role in config.roles.values_mut() {
        role.haystacks = vec![Haystack {
            location: docs_src_path.to_string_lossy().to_string(),
            service: ServiceType::Ripgrep,
            read_only: false,
            atomic_server_secret: None,
            extra_parameters: std::collections::HashMap::new(),
            fetch_content: false,
        }];
    }
    serde_json::to_string(&config).expect("Failed to serialize config")
}

/// The leading integer of "Found 7 documents matching your query."
/// (`extract_found_count`, integration_test.rs:126, regex `Found (\d+) documents?`).
fn extract_found_count(message: &str) -> Option<usize> {
    let rest = &message[message.find("Found ")? + "Found ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() || !rest[digits.len()..].starts_with(" document") {
        return None;
    }
    digits.parse().ok()
}

fn start() -> (HermeticRoot, Server) {
    let root = HermeticRoot::new();
    let server = Server::start(&root, root.path(), &[]);
    (root, server)
}

fn configure(server: &mut Server) -> CallResult {
    server.call(
        "update_config_tool",
        json!({"config_str": create_test_config()}),
    )
}

/// integration_test.rs:134
#[test]
fn test_mcp_server_integration() {
    let (_root, mut server) = start();
    let tools = server.list_tools();
    assert!(!tools.is_empty());
    let config_result = configure(&mut server);
    assert!(!config_result.is_error().unwrap_or(false));
    for query in [
        "terraphim",
        "machine learning",
        "system operator",
        "neural networks",
    ] {
        let search_result = server.call(
            "search",
            json!({"query": query, "role": "Default", "limit": 5}),
        );
        assert!(!search_result.is_error().unwrap_or(false));
        if let Some(text) = search_result.text(0) {
            match extract_found_count(text) {
                Some(found) => assert!(
                    found >= search_result.content().len() - 1,
                    "found {found} < {}",
                    search_result.content().len() - 1
                ),
                None => panic!("Failed to parse found-count message: {text}"),
            }
        }
    }
}

/// integration_test.rs:204
#[test]
fn test_search_with_different_roles() {
    let (_root, mut server) = start();
    configure(&mut server);
    for (role, query) in [
        ("Default", "terraphim"),
        ("Engineer", "system operator"),
        ("System Operator", "system operator"),
    ] {
        let search_result =
            server.call("search", json!({"query": query, "role": role, "limit": 3}));
        if let Some(found) = search_result.text(0).and_then(extract_found_count)
            && role == "Default"
        {
            assert!(
                found > 0,
                "Default role should return at least one document"
            );
        }
    }
}

/// integration_test.rs:323
#[test]
fn test_simple_search_with_debug() {
    let (_root, mut server) = start();
    configure(&mut server);
    for search_term in ["Machine Learning", "Terraphim", "neural", "system"] {
        server.call("search", json!({"query": search_term, "limit": 10}));
    }
}

/// integration_test.rs:391
#[test]
fn test_search_pagination() {
    let (_root, mut server) = start();
    configure(&mut server);
    let first_page = server.call(
        "search",
        json!({"query": "terraphim", "role": "Default", "limit": 2}),
    );
    assert!(!first_page.is_error().unwrap_or(false));
    assert!(first_page.content().len() <= 3);
    let second_page = server.call(
        "search",
        json!({"query": "terraphim", "role": "Default", "limit": 2, "skip": 2}),
    );
    assert!(!second_page.is_error().unwrap_or(false));
    assert!(second_page.resources().len() <= 2);
}

/// integration_test.rs:458
#[test]
fn test_search_invalid_pagination_params() {
    let (_root, mut server) = start();
    let res = server.call_tool("search", json!({"query": "test", "limit": -5}));
    assert!(res.is_err(), "negative limit must be rejected: {res:?}");
    let res2 = server.call("search", json!({"query": "test", "limit": 10_000}));
    assert!(!res2.is_error().unwrap_or(false));
    assert!(!res2.content().is_empty());
}

#[test]
fn found_count_parses_like_the_original_regex() {
    assert_eq!(
        extract_found_count("Found 7 documents matching your query."),
        Some(7)
    );
    assert_eq!(extract_found_count("Found 1 document"), Some(1));
    assert_eq!(extract_found_count("Found 3 suggestions"), None);
}
