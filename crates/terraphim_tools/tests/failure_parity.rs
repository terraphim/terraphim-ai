//! Failure-path parity with terraphim-clients' `terraphim_mcp_server` at 10765b3.
//!
//! Every failure path of every tool that a client can reach through
//! `tools/call`, called through the registry, with the server's kind and exact
//! text. A tool-level error (`Ok(CallToolResult::error(..))` in the server) must
//! come back as `Ok(output)` with `is_error`; a protocol error
//! (`Err(ErrorData::..)`) as `Err(ToolError::..)`. Each row cites the server
//! code it reproduces as `lib.rs:<line>`, meaning
//! `crates/terraphim_mcp_server/src/lib.rs` at terraphim-clients 10765b3.
//!
//! Where the server message embeds text from a dependency (a serde or base64
//! error, a `Debug` list of roles), the row spells that text out literally, so
//! a change in either the template or the embedded text fails the row.
#![cfg(feature = "native")]

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use terraphim_config::{Config, ConfigState};
use terraphim_tools::{ToolContext, ToolError, ToolRegistry};

const ENGINEER: &str = "Terraphim Engineer";
const TITLE_ROLE: &str = "Title Role";
/// A graph-ranked role with no knowledge graph configured at all.
const NO_KG_ROLE: &str = "Graph Role Without KG";
/// A graph-ranked role whose automata file does not exist, so no role graph
/// is built for it and its thesaurus cannot be loaded.
const BROKEN_KG_ROLE: &str = "Graph Role With Missing Automata";
const MISSING_AUTOMATA: &str = "/nonexistent/terraphim-tools-parity/thesaurus.json";
const MISSING_RLM: &str = "/nonexistent/terraphim-tools-parity/terraphim_rlm";

const INDEX_NOT_BUILT: &str =
    "Autocomplete index not built. Please run 'build_autocomplete_index' first.";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn config_json() -> Value {
    let root = repo_root();
    let role = |name: &str, relevance: &str, kg: Value, haystack: PathBuf| {
        json!({
            "name": name,
            "relevance_function": relevance,
            "terraphim_it": false,
            "theme": "lumen",
            "kg": kg,
            "haystacks": [{"location": haystack, "service": "Ripgrep", "read_only": true, "extra_parameters": {}}],
            "extra": {}
        })
    };
    let kg = root.join("docs/src/kg");
    let fixtures = root.join("terraphim_server/fixtures/haystack");
    json!({
        "id": "Server",
        "global_shortcut": null,
        "default_role": ENGINEER,
        "selected_role": ENGINEER,
        "roles": {
            ENGINEER: role(ENGINEER, "terraphim-graph", json!({
                "automata_path": null,
                "knowledge_graph_local": {"input_type": "markdown", "path": kg},
                "public": false,
                "publish": false
            }), kg.clone()),
            TITLE_ROLE: role(TITLE_ROLE, "title-scorer", Value::Null, fixtures.clone()),
            NO_KG_ROLE: role(NO_KG_ROLE, "terraphim-graph", Value::Null, fixtures.clone()),
            BROKEN_KG_ROLE: role(BROKEN_KG_ROLE, "terraphim-graph", json!({
                "automata_path": {"Local": MISSING_AUTOMATA},
                "knowledge_graph_local": null,
                "public": false,
                "publish": false
            }), fixtures),
        }
    })
}

async fn context() -> ToolContext {
    terraphim_persistence::DeviceStorage::init_memory_only()
        .await
        .expect("in-memory persistence");
    let mut config: Config = serde_json::from_value(config_json()).expect("config fixture");
    let config_state = ConfigState::new(&mut config).await.expect("config state");
    ToolContext::new()
        .with_config_state(Arc::new(config_state))
        .with_rlm_binary(MISSING_RLM)
}

/// What the server returned for a call.
#[derive(Debug, PartialEq)]
enum Expect {
    /// `Ok(CallToolResult::error(vec![Content::text(..)]))`.
    ToolLevel(String),
    /// `Err(ErrorData::invalid_params(..))`, JSON-RPC -32602.
    InvalidParams(String),
    /// `Err(ErrorData::internal_error(..))`, JSON-RPC -32603.
    Internal(String),
}

struct Case {
    tool: &'static str,
    args: Value,
    expect: Expect,
    /// The server code this row reproduces.
    server: &'static str,
}

fn tool_level(text: impl Into<String>) -> Expect {
    Expect::ToolLevel(text.into())
}

fn invalid(text: impl Into<String>) -> Expect {
    Expect::InvalidParams(text.into())
}

fn missing(name: &str) -> Expect {
    invalid(format!("Missing '{name}' parameter"))
}

/// The `Debug` list of loaded role graphs the server prints. Only the
/// Engineer role has one, so the list has a single, ordered entry.
const LOADED_ROLES: &str =
    r#"[RoleName { original: "Terraphim Engineer", lowercase: "terraphim engineer" }]"#;

fn not_graph_ranked(role: &str, feature: &str) -> Expect {
    tool_level(format!(
        "Role '{role}' does not use knowledge graph ranking (TerraphimGraph). {feature} is only available for roles with knowledge graph-based ranking. Current relevance function: TitleScorer"
    ))
}

fn no_kg(role: &str, feature: &str) -> Expect {
    tool_level(format!(
        "Role '{role}' does not have a properly configured knowledge graph. {feature} requires a role with defined automata_path or local knowledge graph."
    ))
}

fn unknown_role_with_list(role: &str) -> Expect {
    tool_level(format!(
        "Role '{role}' not found in configuration. Available roles: {LOADED_ROLES}"
    ))
}

/// The service loads an empty thesaurus for the missing automata file rather
/// than failing, so these rows reach the server's empty-thesaurus branch. Its
/// "Failed to load thesaurus" branches need a service error that real
/// configuration does not produce here.
fn no_thesaurus() -> Expect {
    tool_level(format!(
        "No thesaurus data available for role '{BROKEN_KG_ROLE}'. Please ensure the role has a properly configured and loaded knowledge graph."
    ))
}

fn spawn_failed() -> Expect {
    Expect::Internal(
        "Failed to spawn terraphim_rlm: No such file or directory (os error 2)".to_owned(),
    )
}

fn cases() -> Vec<Case> {
    let mut cases = vec![
        // search
        Case {
            tool: "search",
            args: json!({}),
            expect: missing("query"),
            server: "lib.rs:2950-2955",
        },
        Case {
            tool: "search",
            args: json!({"query": "graph", "limit": -1}),
            expect: invalid("'limit' must be an integer from 0 to 2147483647"),
            server: "lib.rs:2963-2983",
        },
        Case {
            tool: "search",
            args: json!({"query": "graph", "skip": "1"}),
            expect: invalid("'skip' must be an integer from 0 to 2147483647"),
            server: "lib.rs:2963-2984",
        },
        Case {
            tool: "search",
            args: json!({"query": "graph", "role": "Nope"}),
            expect: tool_level("Search failed: Role 'Nope' not found in configuration"),
            server: "lib.rs:685-688, lib.rs:667-670",
        },
        // update_config_tool
        Case {
            tool: "update_config_tool",
            args: json!({}),
            expect: missing("config_str"),
            server: "lib.rs:2993-3001",
        },
        Case {
            tool: "update_config_tool",
            args: json!({"config_str": "not json"}),
            expect: tool_level("Invalid configuration JSON: expected ident at line 1 column 2"),
            server: "lib.rs:828-831",
        },
        // build_autocomplete_index
        Case {
            tool: "build_autocomplete_index",
            args: json!({"role": "Nope"}),
            expect: unknown_role_with_list("Nope"),
            server: "lib.rs:874-880",
        },
        Case {
            tool: "build_autocomplete_index",
            args: json!({"role": TITLE_ROLE}),
            expect: not_graph_ranked(TITLE_ROLE, "Autocomplete"),
            server: "lib.rs:852-857",
        },
        Case {
            tool: "build_autocomplete_index",
            args: json!({"role": NO_KG_ROLE}),
            expect: no_kg(NO_KG_ROLE, "Autocomplete"),
            server: "lib.rs:861-872",
        },
        Case {
            tool: "build_autocomplete_index",
            args: json!({"role": BROKEN_KG_ROLE}),
            expect: no_thesaurus(),
            server: "lib.rs:889-896",
        },
        // The three fuzzy searches and serialisation read the shared index.
        Case {
            tool: "fuzzy_autocomplete_search",
            args: json!({}),
            expect: missing("query"),
            server: "lib.rs:3023-3028",
        },
        Case {
            tool: "fuzzy_autocomplete_search",
            args: json!({"query": "graph"}),
            expect: tool_level(INDEX_NOT_BUILT),
            server: "lib.rs:1110-1116",
        },
        Case {
            tool: "fuzzy_autocomplete_search_levenshtein",
            args: json!({}),
            expect: missing("query"),
            server: "lib.rs:3089-3094",
        },
        Case {
            tool: "fuzzy_autocomplete_search_levenshtein",
            args: json!({"query": "graph"}),
            expect: tool_level(INDEX_NOT_BUILT),
            server: "lib.rs:1161-1167",
        },
        Case {
            tool: "fuzzy_autocomplete_search_jaro_winkler",
            args: json!({}),
            expect: missing("query"),
            server: "lib.rs:3114-3119",
        },
        Case {
            tool: "fuzzy_autocomplete_search_jaro_winkler",
            args: json!({"query": "graph"}),
            expect: tool_level(INDEX_NOT_BUILT),
            server: "lib.rs:1212-1218",
        },
        Case {
            tool: "serialize_autocomplete_index",
            args: json!({}),
            expect: tool_level(INDEX_NOT_BUILT),
            server: "lib.rs:1248-1254",
        },
        Case {
            tool: "deserialize_autocomplete_index",
            args: json!({}),
            expect: missing("base64_data"),
            server: "lib.rs:3141-3149",
        },
        Case {
            tool: "deserialize_autocomplete_index",
            args: json!({"base64_data": "!!"}),
            expect: tool_level("Invalid base64 data: Invalid symbol 33, offset 0."),
            server: "lib.rs:1263-1268",
        },
        Case {
            tool: "deserialize_autocomplete_index",
            args: json!({"base64_data": "AAAA"}),
            expect: tool_level(
                "Deserialize autocomplete index failed: Dict error: Deserialization error: io error: unexpected end of file",
            ),
            server: "lib.rs:1286-1290",
        },
        // Role-bound autocomplete
        Case {
            tool: "autocomplete_terms",
            args: json!({}),
            expect: missing("query"),
            server: "lib.rs:3045-3050",
        },
        Case {
            tool: "autocomplete_terms",
            args: json!({"query": "graph", "role": "Nope"}),
            expect: tool_level("Role 'Nope' not found in configuration"),
            server: "lib.rs:794-799",
        },
        Case {
            tool: "autocomplete_terms",
            args: json!({"query": "graph"}),
            expect: tool_level(format!(
                "Autocomplete index not built for role '{ENGINEER}'. Run 'build_autocomplete_index' for this role first."
            )),
            server: "lib.rs:800-806",
        },
        Case {
            tool: "autocomplete_with_snippets",
            args: json!({}),
            expect: missing("query"),
            server: "lib.rs:3067-3072",
        },
        Case {
            tool: "autocomplete_with_snippets",
            args: json!({"query": "graph", "role": "Nope"}),
            expect: tool_level("Role 'Nope' not found in configuration"),
            server: "lib.rs:794-799",
        },
        Case {
            tool: "autocomplete_with_snippets",
            args: json!({"query": "graph", "role": TITLE_ROLE}),
            expect: tool_level(format!(
                "Autocomplete index not built for role '{TITLE_ROLE}'. Run 'build_autocomplete_index' for this role first."
            )),
            server: "lib.rs:800-806",
        },
        // Thesaurus matching over a role
        Case {
            tool: "find_matches",
            args: json!({}),
            expect: missing("text"),
            server: "lib.rs:3159-3164",
        },
        Case {
            tool: "find_matches",
            args: json!({"text": "graph", "role": BROKEN_KG_ROLE}),
            expect: no_thesaurus(),
            server: "lib.rs:1315-1322",
        },
        Case {
            tool: "replace_matches",
            args: json!({"link_type": "wiki"}),
            expect: missing("text"),
            server: "lib.rs:3182-3187",
        },
        Case {
            tool: "replace_matches",
            args: json!({"text": "graph"}),
            expect: missing("link_type"),
            server: "lib.rs:3193-3198",
        },
        Case {
            tool: "replace_matches",
            args: json!({"text": "graph", "link_type": "rtf"}),
            expect: tool_level(
                "Invalid link type 'rtf'. Supported types: wiki, html, markdown, plain",
            ),
            server: "lib.rs:1388-1398",
        },
        Case {
            tool: "replace_matches",
            args: json!({"text": "graph", "link_type": "wiki", "role": BROKEN_KG_ROLE}),
            expect: no_thesaurus(),
            server: "lib.rs:1402-1409",
        },
        Case {
            tool: "extract_paragraphs_from_automata",
            args: json!({}),
            expect: missing("text"),
            server: "lib.rs:3208-3213",
        },
        Case {
            tool: "extract_paragraphs_from_automata",
            args: json!({"text": "graph", "role": BROKEN_KG_ROLE}),
            expect: no_thesaurus(),
            server: "lib.rs:1463-1470",
        },
        // Thesaurus parsing
        Case {
            tool: "json_decode",
            args: json!({}),
            expect: missing("jsonlines"),
            server: "lib.rs:3231-3236",
        },
        Case {
            tool: "json_decode",
            args: json!({"jsonlines": "not json"}),
            expect: tool_level("JSON decode failed: JSON error"),
            server: "lib.rs:1528-1531",
        },
        Case {
            tool: "load_thesaurus",
            args: json!({}),
            expect: missing("automata_path"),
            server: "lib.rs:3246-3254",
        },
        Case {
            tool: "load_thesaurus",
            args: json!({"automata_path": MISSING_AUTOMATA}),
            expect: tool_level(
                "Load thesaurus failed: Invalid thesaurus: Thesaurus file not found: /nonexistent/terraphim-tools-parity/thesaurus.json",
            ),
            server: "lib.rs:1576-1579",
        },
        Case {
            tool: "load_thesaurus_from_json",
            args: json!({}),
            expect: missing("json_str"),
            server: "lib.rs:3264-3269",
        },
        Case {
            tool: "load_thesaurus_from_json",
            args: json!({"json_str": "not json"}),
            expect: tool_level(
                "Load thesaurus from JSON failed: Serde deserialization error: expected ident at line 1 column 2",
            ),
            server: "lib.rs:1617-1621",
        },
        // Graph connectivity
        Case {
            tool: "is_all_terms_connected_by_path",
            args: json!({}),
            expect: missing("text"),
            server: "lib.rs:3279-3284",
        },
        Case {
            tool: "is_all_terms_connected_by_path",
            args: json!({"text": "graph", "role": "Nope"}),
            expect: unknown_role_with_list("Nope"),
            server: "lib.rs:1665-1671",
        },
        Case {
            tool: "is_all_terms_connected_by_path",
            args: json!({"text": "graph", "role": TITLE_ROLE}),
            expect: not_graph_ranked(TITLE_ROLE, "Graph connectivity check"),
            server: "lib.rs:1643-1648",
        },
        Case {
            tool: "is_all_terms_connected_by_path",
            args: json!({"text": "graph", "role": NO_KG_ROLE}),
            expect: no_kg(NO_KG_ROLE, "Graph connectivity check"),
            server: "lib.rs:1652-1663",
        },
        Case {
            tool: "is_all_terms_connected_by_path",
            args: json!({"text": "graph", "role": BROKEN_KG_ROLE}),
            expect: tool_level(format!(
                "RoleGraph not loaded for role '{BROKEN_KG_ROLE}'. The role may not have been initialized with a knowledge graph. Available loaded roles: {LOADED_ROLES}"
            )),
            server: "lib.rs:1675-1684",
        },
        // File search. The hostile-tree refusals (lib.rs:1762-1763,
        // 1861-1862, 1980-1981) are covered by native_tools.rs.
        Case {
            tool: "terraphim_find_files",
            args: json!({}),
            expect: missing("query"),
            server: "lib.rs:3298-3303",
        },
        Case {
            tool: "terraphim_grep",
            args: json!({}),
            expect: missing("query"),
            server: "lib.rs:3318-3323",
        },
        // The dispatcher rejects empty patterns as a protocol error before
        // `multi_grep_files` runs, so that function's own tool-level
        // "At least one pattern is required" (lib.rs:1985-1989) is unreachable
        // through `tools/call`.
        Case {
            tool: "terraphim_multi_grep",
            args: json!({}),
            expect: invalid("Missing or empty 'patterns' parameter"),
            server: "lib.rs:3348-3363",
        },
        Case {
            tool: "terraphim_multi_grep",
            args: json!({"patterns": []}),
            expect: invalid("Missing or empty 'patterns' parameter"),
            server: "lib.rs:3348-3363",
        },
        Case {
            tool: "terraphim_multi_grep",
            args: json!({"patterns": [1, true]}),
            expect: invalid("Missing or empty 'patterns' parameter"),
            server: "lib.rs:3351-3363",
        },
    ];
    // RLM: a binary that cannot be spawned is a protocol error, not wrapped
    // by the dispatcher (lib.rs:3390-3395).
    for tool in [
        "rlm_code",
        "rlm_bash",
        "rlm_query",
        "rlm_context",
        "rlm_snapshot",
        "rlm_status",
    ] {
        cases.push(Case {
            tool,
            args: json!({"session_id": "parity"}),
            expect: spawn_failed(),
            server: "lib.rs:2126-2136",
        });
    }
    cases
}

fn observed(result: Result<terraphim_tools::ToolOutput, ToolError>) -> Expect {
    match result {
        Ok(output) if output.is_error() => tool_level(output.texts().join("\n")),
        Ok(output) => panic!("expected a failure, got success: {:?}", output.texts()),
        Err(ToolError::InvalidParams(text)) => Expect::InvalidParams(text),
        Err(ToolError::Internal(text)) => Expect::Internal(text),
        Err(other) => panic!("unexpected error kind: {other:?}"),
    }
}

#[tokio::test]
async fn every_failure_path_matches_the_server_kind_and_text() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = context().await;
    let mut mismatches = Vec::new();
    let mut covered = std::collections::BTreeSet::new();
    for case in cases() {
        covered.insert(case.tool);
        let got = observed(registry.call(case.tool, case.args.clone(), &ctx).await);
        if got != case.expect {
            mismatches.push(format!(
                "{} {} ({}):\n  expected {:?}\n  got      {:?}",
                case.tool, case.args, case.server, case.expect, got
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));

    // Every one of the 26 tools has at least one failure row. The tools over
    // the newer crates have no server counterpart; their failure paths are
    // tested in tests/crate_tools.rs.
    let all: std::collections::BTreeSet<_> = registry
        .list()
        .into_iter()
        .map(|spec| spec.name.as_str())
        .filter(|name| !["kg_analyse", "sessions_search", "mcp_tool_search"].contains(name))
        .collect();
    let uncovered: Vec<_> = all.difference(&covered).collect();
    assert!(uncovered.is_empty(), "no failure row for {uncovered:?}");
    assert_eq!(all.len(), 26);
}

#[tokio::test]
async fn an_unknown_tool_is_not_found() {
    // The server answered with `ErrorData::method_not_found::<CallToolRequestMethod>()`
    // (lib.rs:3396-3398); the MCP edge maps `NotFound` to that.
    let registry = ToolRegistry::with_builtin_tools();
    let result = registry
        .call("no_such_tool", json!({}), &ToolContext::new())
        .await;
    assert_eq!(result, Err(ToolError::NotFound("no_such_tool".to_owned())));
}
