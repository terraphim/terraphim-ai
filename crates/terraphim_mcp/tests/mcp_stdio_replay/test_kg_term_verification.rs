//! `tests/test_kg_term_verification.rs` (10765b3), replayed verbatim through
//! [`crate::support::rmcp_client`]: the bodies are the original's, with the
//! `println!` diagnostics removed and the child-process start replaced by
//! `Service::start` with the same arguments.

use crate::support::rmcp_client::{CallToolRequestParam, Service};
use anyhow::Result;
use serde_json::json;

/// Test that our bug reporting knowledge graph terms are available in autocomplete
/// test_kg_term_verification.rs:11
#[tokio::test]
async fn test_kg_bug_reporting_terms_available() -> Result<()> {
    let service = Service::start(&["--profile", "desktop"]);

    // Build autocomplete index
    let _build_result = service
        .call_tool(CallToolRequestParam {
            name: "build_autocomplete_index".into(),
            arguments: json!({
                "role": "Terraphim Engineer"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test autocomplete for "steps to reproduce" terms
    let _steps_autocomplete = service
        .call_tool(CallToolRequestParam {
            name: "autocomplete_terms".into(),
            arguments: json!({
                "query": "steps to reproduce",
                "limit": 10,
                "role": "Terraphim Engineer"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test autocomplete for "expected behavior" terms
    let _expected_autocomplete = service
        .call_tool(CallToolRequestParam {
            name: "autocomplete_terms".into(),
            arguments: json!({
                "query": "expected behavior",
                "limit": 10,
                "role": "Terraphim Engineer"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test autocomplete for "payroll system" terms
    let _payroll_autocomplete = service
        .call_tool(CallToolRequestParam {
            name: "autocomplete_terms".into(),
            arguments: json!({
                "query": "payroll",
                "limit": 10,
                "role": "Terraphim Engineer"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test autocomplete for "data consistency" terms
    let _data_autocomplete = service
        .call_tool(CallToolRequestParam {
            name: "autocomplete_terms".into(),
            arguments: json!({
                "query": "data consistency",
                "limit": 10,
                "role": "Terraphim Engineer"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    // Test autocomplete for general "quality assurance" terms
    let _qa_autocomplete = service
        .call_tool(CallToolRequestParam {
            name: "autocomplete_terms".into(),
            arguments: json!({
                "query": "quality assurance",
                "limit": 10,
                "role": "Terraphim Engineer"
            })
            .as_object()
            .cloned(),
        })
        .await?;

    Ok(())
}
