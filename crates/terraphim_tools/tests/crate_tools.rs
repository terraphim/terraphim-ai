//! The tools over the newer crates: `kg_analyse` (terraphim_lsp_core),
//! `mcp_tool_search` (terraphim_mcp_search) and `sessions_search`
//! (terraphim_sessions), called through the registry against real data.
//!
//! - Thesaurus: `terraphim_server/fixtures/thesaurus_Default.json`, the
//!   repo's Engineering thesaurus.
//! - Catalogues: the MCP server's own `tools/list` at terraphim-clients
//!   10765b3 (`tests/fixtures/mcp_server_tools_10765b3.json`) and this
//!   registry's catalogue.
//! - Sessions: `tests/fixtures/sessions`, two sessions captured from the real
//!   Claude Code CLI (see the README there).
//!
//! Expected values are computed from the fixtures with serde_json and plain
//! string operations, not with the crates under test.

use std::path::PathBuf;

use serde_json::{Value, json};
use terraphim_tools::{ToolContext, ToolError, ToolOutput, ToolRegistry, capability};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn thesaurus_fixture() -> String {
    std::fs::read_to_string(repo_root().join("terraphim_server/fixtures/thesaurus_Default.json"))
        .expect("thesaurus fixture")
}

fn mcp_server_catalogue() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/mcp_server_tools_10765b3.json")).unwrap()
}

async fn call(registry: &ToolRegistry, ctx: &ToolContext, name: &str, args: Value) -> ToolOutput {
    let output = registry.call(name, args, ctx).await.expect("tool call");
    assert!(!output.is_error(), "{name} failed: {:?}", output.texts());
    output
}

/// The JSON a tool returns as its second content item.
fn json_body(output: &ToolOutput) -> Value {
    serde_json::from_str(output.texts()[1]).expect("second content item is JSON")
}

fn utf16_offset(text: &str, byte: usize) -> usize {
    text[..byte].encode_utf16().count()
}

#[test]
fn the_new_tools_are_listed_after_the_mcp_server_tools_with_their_capabilities() {
    let registry = ToolRegistry::with_builtin_tools();
    let names: Vec<&str> = registry.list().iter().map(|s| s.name.as_str()).collect();
    let expected: &[(&str, &str)] = if cfg!(feature = "native") {
        &[
            ("kg_analyse", capability::KG_READ),
            ("sessions_search", capability::SESSIONS_READ),
            ("mcp_tool_search", capability::TOOLS_SEARCH),
        ]
    } else {
        &[
            ("kg_analyse", capability::KG_READ),
            ("mcp_tool_search", capability::TOOLS_SEARCH),
        ]
    };
    let tail = &names[names.len() - expected.len()..];
    assert_eq!(tail, expected.iter().map(|(n, _)| *n).collect::<Vec<_>>());
    for (name, cap) in expected {
        let spec = registry.get(name).unwrap().spec();
        assert_eq!(spec.required_capability, *cap);
        assert!(cap.starts_with("terraphim."));
        assert!(spec.annotations.read_only && !spec.annotations.destructive);
        let schema = spec.input_schema_json();
        assert_eq!(schema["type"], "object");
        assert!(
            schema["required"].is_array(),
            "{name} declares required arguments"
        );
    }
}

// ---- kg_analyse --------------------------------------------------------

#[tokio::test]
async fn kg_analyse_reports_concepts_with_byte_and_utf16_ranges() {
    let registry = ToolRegistry::with_builtin_tools();
    let thesaurus_json = thesaurus_fixture();
    let thesaurus: Value = serde_json::from_str(&thesaurus_json).unwrap();
    // Non-ASCII text before the terms makes byte and UTF-16 offsets differ.
    let text = "Résumé 🚀: the RFQ covers quality management and the project timeline.";
    let output = call(
        &registry,
        &ToolContext::new(),
        "kg_analyse",
        json!({"text": text, "thesaurus_json": thesaurus_json}),
    )
    .await;
    let analysis = json_body(&output);
    let matches = analysis["matches"].as_array().unwrap();
    assert_eq!(
        output.texts()[0],
        format!("Found {} KG terms in text", matches.len())
    );

    // Every match agrees with the text and the thesaurus.
    for found in matches {
        let term = found["term"].as_str().unwrap();
        let start = found["range"]["start"]["byte"].as_u64().unwrap() as usize;
        let end = found["range"]["end"]["byte"].as_u64().unwrap() as usize;
        assert_eq!(&text[start..end], found["text"].as_str().unwrap());
        assert_eq!(text[start..end].to_lowercase(), term);
        assert_eq!(found["range"]["start"]["utf16"], utf16_offset(text, start));
        assert_eq!(found["range"]["end"]["utf16"], utf16_offset(text, end));
        let entry = &thesaurus["data"][term];
        assert_eq!(found["concept_id"], entry["id"], "{term}");
        assert_eq!(found["nterm"], entry["nterm"], "{term}");
    }

    // The three terms the sentence names are found, in document order.
    let expected = [
        ("RFQ", "rfq", "acquisition need", 934),
        (
            "quality management",
            "quality management",
            "quality management",
            1249,
        ),
        (
            "project timeline",
            "project timeline",
            "project schedule",
            1243,
        ),
    ];
    for (surface, term, nterm, id) in expected {
        let start = text.find(surface).unwrap();
        let found = matches
            .iter()
            .find(|m| m["term"] == term)
            .unwrap_or_else(|| panic!("{term} not found in {matches:?}"));
        assert_eq!(found["text"], surface);
        assert_eq!(found["nterm"], nterm);
        assert_eq!(found["concept_id"], id);
        assert_eq!(found["range"]["start"]["byte"], start);
        assert_eq!(found["range"]["start"]["utf16"], utf16_offset(text, start));
        assert!(
            start != utf16_offset(text, start),
            "offsets differ for {term}"
        );
    }
    let starts: Vec<u64> = matches
        .iter()
        .map(|m| m["range"]["start"]["byte"].as_u64().unwrap())
        .collect();
    assert!(starts.windows(2).all(|w| w[0] < w[1]), "document order");
}

#[tokio::test]
async fn kg_analyse_excludes_the_annotation_block() {
    let registry = ToolRegistry::with_builtin_tools();
    let body = "An RFQ.";
    // A malformed block (its content is not JSON) holding a KG term: it is
    // still excluded, and reported as one diagnostic.
    let text = format!("{body}\n\n```terraphim-alternatives\nquality management\n```\n");
    let output = call(
        &registry,
        &ToolContext::new(),
        "kg_analyse",
        json!({"text": text, "thesaurus_json": thesaurus_fixture()}),
    )
    .await;
    let analysis = json_body(&output);
    let terms: Vec<&str> = analysis["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["term"].as_str().unwrap())
        .collect();
    assert_eq!(terms, ["rfq"]);
    assert_eq!(analysis["body_end"]["byte"], body.len());
    assert_eq!(analysis["diagnostics"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn kg_analyse_failure_paths() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = ToolContext::new();
    assert_eq!(
        registry.call("kg_analyse", json!({}), &ctx).await,
        Err(ToolError::InvalidParams(
            "Missing 'text' parameter".to_owned()
        ))
    );
    assert_eq!(
        registry
            .call(
                "kg_analyse",
                json!({"text": "x", "thesaurus_json": "{}", "role": "r"}),
                &ctx
            )
            .await,
        Err(ToolError::InvalidParams(
            "Pass either 'thesaurus_json' or 'role', not both".to_owned()
        ))
    );
    let output = registry
        .call(
            "kg_analyse",
            json!({"text": "x", "thesaurus_json": "not json"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(output.is_error());
    assert!(
        output.texts()[0].starts_with("KG analysis failed: thesaurus JSON could not be read"),
        "{:?}",
        output.texts()
    );
}

#[cfg(not(feature = "native"))]
#[tokio::test]
async fn kg_analyse_needs_thesaurus_json_without_native() {
    let registry = ToolRegistry::with_builtin_tools();
    assert_eq!(
        registry
            .call("kg_analyse", json!({"text": "x"}), &ToolContext::new())
            .await,
        Err(ToolError::InvalidParams(
            "Missing 'thesaurus_json' parameter (role thesauri need the native feature)".to_owned()
        ))
    );
}

// ---- mcp_tool_search -----------------------------------------------------

/// The names whose name or description contains a keyword of `query`,
/// ignoring case, in catalogue order.
fn expected_hits(catalogue: &[Value], query: &str) -> Vec<String> {
    let keywords: Vec<String> = query
        .split_whitespace()
        .filter(|k| k.len() >= 2)
        .map(str::to_lowercase)
        .collect();
    catalogue
        .iter()
        .filter(|tool| {
            let text = format!(
                "{} {}",
                tool["name"].as_str().unwrap(),
                tool["description"].as_str().unwrap_or_default()
            )
            .to_lowercase();
            keywords.iter().any(|k| text.contains(k.as_str()))
        })
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

fn hit_names(output: &ToolOutput) -> Vec<String> {
    json_body(output)
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn mcp_tool_search_over_the_mcp_server_catalogue() {
    let registry = ToolRegistry::with_builtin_tools();
    let catalogue = mcp_server_catalogue();
    let tools: Vec<Value> = catalogue
        .iter()
        .map(|tool| {
            json!({
                "name": tool["name"],
                "description": tool["description"],
                "server_name": "terraphim_mcp_server",
            })
        })
        .collect();
    for query in ["thesaurus", "fuzzy autocomplete", "rlm", "grep"] {
        let output = call(
            &registry,
            &ToolContext::new(),
            "mcp_tool_search",
            json!({"query": query, "tools": tools}),
        )
        .await;
        let expected = expected_hits(&catalogue, query);
        assert!(!expected.is_empty(), "{query} matches something");
        assert_eq!(hit_names(&output), expected, "query {query}");
        assert_eq!(
            output.texts()[0],
            format!(
                "Found {} of {} catalogue tools matching '{}'",
                expected.len(),
                catalogue.len(),
                query
            )
        );
    }
    let output = call(
        &registry,
        &ToolContext::new(),
        "mcp_tool_search",
        json!({"query": "thesaurus", "tools": tools, "limit": 1}),
    )
    .await;
    assert_eq!(
        hit_names(&output),
        expected_hits(&catalogue, "thesaurus")[..1]
    );
}

#[tokio::test]
async fn mcp_tool_search_defaults_to_the_attached_catalogue() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = ToolContext::new().with_tool_catalogue(registry.catalogue("terraphim_tools"));
    assert_eq!(ctx.tool_catalogue().len(), registry.len());
    let listed: Vec<Value> = registry
        .list()
        .iter()
        .map(|spec| json!({"name": spec.name, "description": spec.description}))
        .collect();
    let output = call(
        &registry,
        &ctx,
        "mcp_tool_search",
        json!({"query": "knowledge-graph"}),
    )
    .await;
    let names = hit_names(&output);
    assert!(names.contains(&"kg_analyse".to_owned()), "{names:?}");
    // The catalogue also matches on the capability tag.
    let output = call(
        &registry,
        &ctx,
        "mcp_tool_search",
        json!({"query": "terraphim.tools.search"}),
    )
    .await;
    assert_eq!(hit_names(&output), ["mcp_tool_search"]);
    let output = call(
        &registry,
        &ctx,
        "mcp_tool_search",
        json!({"query": "thesaurus"}),
    )
    .await;
    assert_eq!(hit_names(&output), expected_hits(&listed, "thesaurus"));
    assert_eq!(json_body(&output)[0]["server_name"], "terraphim_tools");
}

#[tokio::test]
async fn mcp_tool_search_failure_paths() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = ToolContext::new();
    assert_eq!(
        registry.call("mcp_tool_search", json!({}), &ctx).await,
        Err(ToolError::InvalidParams(
            "Missing 'query' parameter".to_owned()
        ))
    );
    let invalid = registry
        .call(
            "mcp_tool_search",
            json!({"query": "x", "tools": [{"description": "no name"}]}),
            &ctx,
        )
        .await;
    assert!(
        matches!(&invalid, Err(ToolError::InvalidParams(text)) if text.starts_with("Invalid 'tools' parameter: missing field `name`")),
        "{invalid:?}"
    );
    let output = registry
        .call("mcp_tool_search", json!({"query": "thesaurus"}), &ctx)
        .await
        .unwrap();
    assert!(output.is_error());
    assert_eq!(
        output.texts(),
        ["No tool catalogue: pass 'tools' or attach one with ToolContext::with_tool_catalogue"]
    );
}

// ---- sessions_search -----------------------------------------------------

#[cfg(feature = "native")]
mod sessions {
    use super::*;

    const AHO_CORASICK_SESSION: &str = "claude-code-native:4d1b7292-2792-43fb-b064-0f6cb87267e2";
    const TOKIO_SESSION: &str = "claude-code-native:3a3dfb25-61ca-4abf-aa1e-cca5482ab757";

    fn sessions_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sessions")
    }

    fn ctx() -> ToolContext {
        ToolContext::new().with_sessions_path(sessions_dir())
    }

    fn ranked_ids(output: &ToolOutput) -> Vec<String> {
        json_body(output)
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn sessions_search_ranks_the_captured_sessions() {
        let registry = ToolRegistry::with_builtin_tools();
        let output = call(
            &registry,
            &ctx(),
            "sessions_search",
            json!({"query": "tokio scheduler"}),
        )
        .await;
        assert_eq!(ranked_ids(&output), [TOKIO_SESSION]);
        assert_eq!(
            output.texts()[0],
            "Found 1 sessions matching 'tokio scheduler' among 2 sessions"
        );
        let top = &json_body(&output)[0];
        assert_eq!(top["rank"], 1);
        assert_eq!(top["source"], "claude-code-native");
        assert_eq!(top["message_count"], 2);
        assert!(top["score"].as_f64().unwrap() > 0.0);
        // The session summary is the first user message, cut at 100 characters.
        let prompt = "In two sentences, how does the tokio runtime schedule async tasks? Reply in British English, no tool use.";
        assert_eq!(
            top["summary"].as_str().unwrap(),
            format!("{}...", &prompt[..100])
        );
        assert!(
            top["path"]
                .as_str()
                .unwrap()
                .ends_with("3a3dfb25-61ca-4abf-aa1e-cca5482ab757.jsonl")
        );

        let output = call(
            &registry,
            &ctx(),
            "sessions_search",
            json!({"query": "Aho-Corasick thesaurus", "source": "claude-code-native"}),
        )
        .await;
        assert_eq!(ranked_ids(&output)[0], AHO_CORASICK_SESSION);
    }

    #[tokio::test]
    async fn sessions_search_ranks_both_sessions_and_honours_the_limit() {
        let registry = ToolRegistry::with_builtin_tools();
        // "British English" is in both prompts.
        let output = call(
            &registry,
            &ctx(),
            "sessions_search",
            json!({"query": "British English"}),
        )
        .await;
        let ids = ranked_ids(&output);
        assert_eq!(ids.len(), 2, "{ids:?}");
        let scores: Vec<f64> = json_body(&output)
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["score"].as_f64().unwrap())
            .collect();
        assert!(scores[0] >= scores[1]);
        let output = call(
            &registry,
            &ctx(),
            "sessions_search",
            json!({"query": "British English", "limit": 1}),
        )
        .await;
        assert_eq!(ranked_ids(&output), ids[..1]);
    }

    #[tokio::test]
    async fn sessions_search_failure_and_empty_paths() {
        let registry = ToolRegistry::with_builtin_tools();
        assert_eq!(
            registry.call("sessions_search", json!({}), &ctx()).await,
            Err(ToolError::InvalidParams(
                "Missing 'query' parameter".to_owned()
            ))
        );
        let output = registry
            .call(
                "sessions_search",
                json!({"query": "tokio", "source": "no-such-source"}),
                &ctx(),
            )
            .await
            .unwrap();
        assert!(output.is_error());
        // The test build has both Claude Code connectors (see the
        // dev-dependency in Cargo.toml), so the counts of "2 sessions" in the
        // tests above show that a session both import is kept once.
        assert_eq!(
            output.texts(),
            [
                "Unknown session source 'no-such-source'. Known sources: claude-code-native, claude-code"
            ]
        );
        let output = call(
            &registry,
            &ctx(),
            "sessions_search",
            json!({"query": "zzzunmatchedword"}),
        )
        .await;
        assert!(ranked_ids(&output).is_empty(), "{:?}", output.texts());
        // An empty directory has no sessions.
        let empty = tempfile::tempdir().unwrap();
        let output = call(
            &registry,
            &ToolContext::new().with_sessions_path(empty.path()),
            "sessions_search",
            json!({"query": "tokio"}),
        )
        .await;
        assert_eq!(
            output.texts()[0],
            "Found 0 sessions matching 'tokio' among 0 sessions"
        );
    }
}
