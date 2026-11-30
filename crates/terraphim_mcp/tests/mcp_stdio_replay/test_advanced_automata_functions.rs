//! `tests/test_advanced_automata_functions.rs` (10765b3), replayed verbatim through
//! [`crate::support::rmcp_client`]: the bodies are the original's, with the
//! `println!` diagnostics removed and the child-process start replaced by
//! `Service::start` with the same arguments.

use crate::support::rmcp_client::{CallToolRequestParam, Service};
use anyhow::Result;
use serde_json::json;

/// Test extract_paragraphs_from_automata with Terraphim Engineer role and real content
/// test_advanced_automata_functions.rs:11
#[tokio::test]
async fn test_extract_paragraphs_with_terraphim_engineer() -> Result<()> {
    let service = Service::start(&["--profile", "desktop"]);

    // Configure the server to use Terraphim Engineer role with proper KG setup
    let current_dir = std::env::current_dir()?;
    let workspace_root = current_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| anyhow::anyhow!("Cannot find workspace root"))?;
    let kg_path = workspace_root.join("docs/src/kg");

    let terraphim_config = json!({
        "roles": {
            "Terraphim Engineer": {
                "shortname": "terraphim_engineer",
                "name": "Terraphim Engineer",
                "relevance_function": "TerraphimGraph",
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
        "default_role": "Terraphim Engineer",
        "global_shortcut": "Ctrl+Space"
    });

    let _config_result = service
        .call_tool(CallToolRequestParam {
            name: "update_config_tool".into(),
            arguments: json!({
                "config_str": terraphim_config.to_string()
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Build autocomplete index for Terraphim Engineer role
    let _build_index_result = service
        .call_tool(CallToolRequestParam {
            name: "build_autocomplete_index".into(),
            arguments: json!({
                "role": "Terraphim Engineer"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test with realistic content that contains terms from our knowledge graph
    let test_text = r#"
This document discusses the Terraphim Graph system and its components.

The haystack provides data sources for indexing. The haystack can be configured
as a service that acts as a datasource for the knowledge graph system.

Graph embeddings are used by the Terraphim Graph scorer to rank terms based on
their connections. The graph embeddings technique allows for knowledge graph
based embeddings that improve search relevance.

The service layer coordinates between different components. The provider
implements the middleware functionality that connects haystacks to the
knowledge graph system.
"#;

    // Test 1: Extract paragraphs containing 'haystack' term
    let _haystack_result = service
        .call_tool(CallToolRequestParam {
            name: "extract_paragraphs_from_automata".into(),
            arguments: json!({
                "text": test_text,
                "terms": ["haystack"]
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test 2: Extract paragraphs containing 'graph embeddings' term
    let _graph_result = service
        .call_tool(CallToolRequestParam {
            name: "extract_paragraphs_from_automata".into(),
            arguments: json!({
                "text": test_text,
                "terms": ["graph embeddings"]
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test 3: Extract paragraphs with multiple terms
    let _multiple_result = service
        .call_tool(CallToolRequestParam {
            name: "extract_paragraphs_from_automata".into(),
            arguments: json!({
                "text": test_text,
                "terms": ["service", "provider", "middleware"]
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test 4: Test with content from actual KG files
    let kg_content = r#"
# Terraphim-graph

## Terraphim Graph scorer

Terraphim Graph (scorer) is using unique graph embeddings, where the rank of the term is defined by number of synonyms connected to the concept.

synonyms:: graph embeddings, graph, knowledge graph based embeddings

Now we will have a concept "Terraphim Graph Scorer" with synonyms "graph embeddings".

# Haystack
synonyms:: datasource, service, agent

The haystack provides access to various data sources and acts as an agent for data retrieval.

# Terraphim Service
synonyms:: provider, middleware

The service layer acts as a provider and middleware between components.
"#;

    let _kg_result = service
        .call_tool(CallToolRequestParam {
            name: "extract_paragraphs_from_automata".into(),
            arguments: json!({
                "text": kg_content,
                "terms": ["terraphim", "synonyms", "knowledge graph"]
            })
            .as_object()
            .cloned(),
        })
        .await?;

    Ok(())
}

/// Test is_all_terms_connected_by_path with knowledge graph connections
/// test_advanced_automata_functions.rs:212
#[tokio::test]
async fn test_terms_connectivity_with_knowledge_graph() -> Result<()> {
    let service = Service::start(&["--profile", "desktop"]);

    // Test 1: Check if terms that should be connected via synonyms are connected
    // API expects "text" containing terms to be extracted and checked for connectivity
    let _synonym_connectivity = service
        .call_tool(CallToolRequestParam {
            name: "is_all_terms_connected_by_path".into(),
            arguments: json!({
                "text": "The haystack datasource provides a service interface"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test 2: Check connectivity of graph embedding related terms
    let _graph_connectivity = service
        .call_tool(CallToolRequestParam {
            name: "is_all_terms_connected_by_path".into(),
            arguments: json!({
                "text": "The graph uses graph embeddings and knowledge graph based embeddings"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test 3: Check connectivity of service-related terms
    let _service_connectivity = service
        .call_tool(CallToolRequestParam {
            name: "is_all_terms_connected_by_path".into(),
            arguments: json!({
                "text": "The service uses a provider and middleware layer"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test 4: Test with text containing no known terms (should handle gracefully)
    let _unconnected_test = service
        .call_tool(CallToolRequestParam {
            name: "is_all_terms_connected_by_path".into(),
            arguments: json!({
                "text": "completely random unrelated words that are not in the knowledge graph"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test 5: Test single term (should always be connected to itself)
    let _single_term = service
        .call_tool(CallToolRequestParam {
            name: "is_all_terms_connected_by_path".into(),
            arguments: json!({
                "text": "haystack is a useful concept"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test 6: Test with role parameter
    let _role_connectivity = service
        .call_tool(CallToolRequestParam {
            name: "is_all_terms_connected_by_path".into(),
            arguments: json!({
                "text": "The haystack service uses automata",
                "role": "Terraphim Engineer"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    Ok(())
}

/// Comprehensive test that validates both functions work together
/// test_advanced_automata_functions.rs:340
#[tokio::test]
async fn test_advanced_automata_integration() -> Result<()> {
    let service = Service::start(&["--profile", "desktop"]);

    // Scenario: Extract paragraphs and then check if found terms are connected
    let document_text = r#"
Introduction

This document explains how the Terraphim system works with various components.

Architecture Overview

The haystack component serves as a datasource for the system. It works closely
with the service layer to provide data access. The haystack can be configured
as different types of agents depending on the data source.

Graph Processing

The Terraphim Graph uses sophisticated graph embeddings for ranking. These
graph embeddings are a type of knowledge graph based embeddings that create
connections between related concepts.

Service Layer

The service layer acts as both a provider and middleware. The provider
functionality handles data requests while the middleware coordinates between
different system components.
"#;

    // Step 1: Extract paragraphs containing service-related terms
    let _paragraphs = service
        .call_tool(CallToolRequestParam {
            name: "extract_paragraphs_from_automata".into(),
            arguments: json!({
                "text": document_text,
                "terms": ["service", "provider", "middleware"]
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Step 2: Check if these terms are connected in the knowledge graph
    // The API expects "text" parameter - terms are extracted from text automatically
    let _connectivity = service
        .call_tool(CallToolRequestParam {
            name: "is_all_terms_connected_by_path".into(),
            arguments: json!({
                "text": "The service uses a provider and middleware architecture"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Step 3: Test with haystack-related terms
    let _haystack_paragraphs = service
        .call_tool(CallToolRequestParam {
            name: "extract_paragraphs_from_automata".into(),
            arguments: json!({
                "text": document_text
            })
            .as_object()
            .cloned(),
        })
        .await?;

    let _haystack_connectivity = service
        .call_tool(CallToolRequestParam {
            name: "is_all_terms_connected_by_path".into(),
            arguments: json!({
                "text": "The haystack datasource connects to the agent"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Step 4: Test cross-domain connectivity (should likely be false)
    let _cross_domain = service
        .call_tool(CallToolRequestParam {
            name: "is_all_terms_connected_by_path".into(),
            arguments: json!({
                "text": "The haystack uses graph embeddings and service layer"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    Ok(())
}

/// Test error handling and edge cases
/// test_advanced_automata_functions.rs:464
#[tokio::test]
async fn test_advanced_automata_edge_cases() -> Result<()> {
    let service = Service::start(&["--profile", "desktop"]);

    // Test 1: Empty text
    let empty_result = service
        .call_tool(CallToolRequestParam {
            name: "extract_paragraphs_from_automata".into(),
            arguments: json!({
                "text": "",
                "terms": ["haystack"]
            })
            .as_object()
            .cloned(),
        })
        .await;

    match empty_result {
        Ok(result) => println!(" Empty text handled: {:?}", result.content),
        Err(e) => println!(" Empty text error (expected): {}", e),
    }

    // Test 2: Empty terms array
    let empty_terms = service
        .call_tool(CallToolRequestParam {
            name: "extract_paragraphs_from_automata".into(),
            arguments: json!({
                "text": "Some text here",
                "terms": []
            })
            .as_object()
            .cloned(),
        })
        .await;

    match empty_terms {
        Ok(result) => println!(" Empty terms handled: {:?}", result.content),
        Err(e) => println!(" Empty terms error (expected): {}", e),
    }

    // Test 3: Connectivity with text that has no known terms
    let empty_connectivity = service
        .call_tool(CallToolRequestParam {
            name: "is_all_terms_connected_by_path".into(),
            arguments: json!({
                "text": "This text contains no terms from the knowledge graph"
            })
            .as_object()
            .cloned(),
        })
        .await;

    match empty_connectivity {
        Ok(result) => println!(" No-terms connectivity handled: {:?}", result.content),
        Err(e) => println!(" No-terms connectivity error (expected): {}", e),
    }

    // Test 4: Very long text
    let long_text =
        "This is a test paragraph. ".repeat(100) + "The haystack provides excellent service.";
    let _long_result = service
        .call_tool(CallToolRequestParam {
            name: "extract_paragraphs_from_automata".into(),
            arguments: json!({
                "text": long_text
            })
            .as_object()
            .cloned(),
        })
        .await?;

    Ok(())
}
