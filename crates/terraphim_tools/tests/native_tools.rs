//! The `native` tools, called through the registry against real data.
//!
//! The "Terraphim Engineer" role mirrors the one terraphim-clients'
//! `mcp_autocomplete_e2e_test.rs` builds: its knowledge graph is this repo's
//! `docs/src/kg`. Its haystack is the same directory, searched with ripgrep
//! (the e2e test used all of `docs/src`, which makes each search take seconds). A
//! title-scorer role over `terraphim_server/fixtures/haystack` covers the
//! non-graph branches. Persistence is the real in-memory backend. Expected
//! texts come from the MCP server's integration tests where they assert any.
#![cfg(feature = "native")]

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use terraphim_config::{Config, ConfigState};
use terraphim_tools::{ToolContext, ToolError, ToolOutput, ToolRegistry};

const ENGINEER: &str = "Terraphim Engineer";
const TITLE_ROLE: &str = "Title Role";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn config_json() -> Value {
    let root = repo_root();
    json!({
        "id": "Server",
        "global_shortcut": null,
        "default_role": ENGINEER,
        "selected_role": ENGINEER,
        "roles": {
            ENGINEER: {
                "name": ENGINEER,
                "shortname": ENGINEER,
                "relevance_function": "terraphim-graph",
                "terraphim_it": false,
                "theme": "lumen",
                "kg": {
                    "automata_path": null,
                    "knowledge_graph_local": {"input_type": "markdown", "path": root.join("docs/src/kg")},
                    "public": false,
                    "publish": false
                },
                "haystacks": [{"location": root.join("docs/src/kg"), "service": "Ripgrep", "read_only": true, "extra_parameters": {}}],
                "extra": {}
            },
            TITLE_ROLE: {
                "name": TITLE_ROLE,
                "relevance_function": "title-scorer",
                "terraphim_it": false,
                "theme": "lumen",
                "kg": null,
                "haystacks": [{"location": root.join("terraphim_server/fixtures/haystack"), "service": "Ripgrep", "read_only": true, "extra_parameters": {}}],
                "extra": {}
            }
        }
    })
}

async fn context() -> ToolContext {
    terraphim_persistence::DeviceStorage::init_memory_only()
        .await
        .expect("in-memory persistence");
    let mut config: Config = serde_json::from_value(config_json()).expect("config fixture");
    let config_state = ConfigState::new(&mut config).await.expect("config state");
    ToolContext::new().with_config_state(Arc::new(config_state))
}

async fn call(registry: &ToolRegistry, ctx: &ToolContext, tool: &str, args: Value) -> ToolOutput {
    registry
        .call(tool, args, ctx)
        .await
        .unwrap_or_else(|e| panic!("{tool} failed: {e}"))
}

fn joined(output: &ToolOutput) -> String {
    output.texts().join("\n")
}

#[tokio::test]
async fn update_config_tool_replaces_the_config_and_rejects_bad_json() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = context().await;
    let updated = call(
        &registry,
        &ctx,
        "update_config_tool",
        json!({"config_str": config_json().to_string()}),
    )
    .await;
    assert_eq!(updated.texts(), ["Configuration updated successfully"]);
    assert!(!updated.is_error());

    let invalid = call(
        &registry,
        &ctx,
        "update_config_tool",
        json!({"config_str": "{"}),
    )
    .await;
    assert!(invalid.is_error());
    assert!(invalid.texts()[0].starts_with("Invalid configuration JSON: "));
}

#[tokio::test]
async fn build_autocomplete_index_checks_the_role() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = context().await;

    let built = call(
        &registry,
        &ctx,
        "build_autocomplete_index",
        json!({"role": ENGINEER}),
    )
    .await;
    let text = joined(&built);
    assert!(!built.is_error(), "{text}");
    // mcp_autocomplete_e2e_test.rs asserts both of these.
    assert!(
        text.contains("Autocomplete index built successfully"),
        "{text}"
    );
    assert!(text.contains(ENGINEER), "{text}");

    let title = call(
        &registry,
        &ctx,
        "build_autocomplete_index",
        json!({"role": TITLE_ROLE}),
    )
    .await;
    assert!(title.is_error());
    assert!(joined(&title).contains("does not use knowledge graph ranking"));

    let missing = call(
        &registry,
        &ctx,
        "build_autocomplete_index",
        json!({"role": "Invalid Role"}),
    )
    .await;
    assert!(missing.is_error());
    assert!(joined(&missing).starts_with("Role 'Invalid Role' not found in configuration."));

    // No role: the selected role is used.
    let selected = call(&registry, &ctx, "build_autocomplete_index", json!({})).await;
    assert!(joined(&selected).contains(ENGINEER));
}

#[tokio::test]
async fn role_bound_autocomplete_needs_its_own_index() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = context().await;
    let before = call(
        &registry,
        &ctx,
        "autocomplete_terms",
        json!({"query": "terraph"}),
    )
    .await;
    assert!(before.is_error());
    assert_eq!(
        before.texts(),
        [format!(
            "Autocomplete index not built for role '{ENGINEER}'. Run 'build_autocomplete_index' for this role first."
        )]
    );
    let unknown = call(
        &registry,
        &ctx,
        "autocomplete_terms",
        json!({"query": "x", "role": "Nobody"}),
    )
    .await;
    assert_eq!(
        unknown.texts(),
        ["Role 'Nobody' not found in configuration"]
    );
}

#[tokio::test]
async fn autocomplete_terms_and_snippets_after_build() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = context().await;
    call(
        &registry,
        &ctx,
        "build_autocomplete_index",
        json!({"role": ENGINEER}),
    )
    .await;

    // mcp_autocomplete_e2e_test.rs: {"query": "terraph", "limit": 8} finds something.
    let terms = call(
        &registry,
        &ctx,
        "autocomplete_terms",
        json!({"query": "terraph", "limit": 8}),
    )
    .await;
    let texts = terms.texts();
    assert!(!terms.is_error(), "{texts:?}");
    let found = texts.len() - 1;
    assert!(found > 0 && found <= 8, "{texts:?}");
    assert_eq!(texts[0], format!("Found {found} suggestions"));
    let unique: std::collections::HashSet<_> = texts[1..].iter().collect();
    assert_eq!(unique.len(), found, "duplicate suggestions: {texts:?}");

    // mcp_autocomplete_e2e_test.rs: {"query": "graph", "limit": 5} returns a " — " snippet.
    let snippets = call(
        &registry,
        &ctx,
        "autocomplete_with_snippets",
        json!({"query": "graph", "limit": 5}),
    )
    .await;
    let texts = snippets.texts();
    assert!(!snippets.is_error(), "{texts:?}");
    assert_eq!(texts[0], format!("Found {} suggestions", texts.len() - 1));
    assert!(texts[1..].iter().any(|t| t.contains(" — ")), "{texts:?}");

    // The role build also set the active index the fuzzy tools read.
    let fuzzy = call(
        &registry,
        &ctx,
        "fuzzy_autocomplete_search",
        json!({"query": "graph"}),
    )
    .await;
    assert!(!fuzzy.is_error());
    assert!(fuzzy.texts()[0].starts_with("Found "));
}

#[tokio::test]
async fn update_config_invalidates_built_indices() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = context().await;
    call(
        &registry,
        &ctx,
        "build_autocomplete_index",
        json!({"role": ENGINEER}),
    )
    .await;
    call(
        &registry,
        &ctx,
        "update_config_tool",
        json!({"config_str": config_json().to_string()}),
    )
    .await;
    let fuzzy = call(
        &registry,
        &ctx,
        "fuzzy_autocomplete_search",
        json!({"query": "graph"}),
    )
    .await;
    assert!(fuzzy.is_error());
    let terms = call(
        &registry,
        &ctx,
        "autocomplete_terms",
        json!({"query": "graph"}),
    )
    .await;
    assert!(terms.is_error());
}

const KG_TEXT: &str = "The knowledge graph uses graph embeddings.\n\nA middleware pipeline stores data in a database.";

#[tokio::test]
async fn find_matches_lists_terms_with_optional_positions() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = context().await;
    let plain = call(&registry, &ctx, "find_matches", json!({"text": KG_TEXT})).await;
    let texts = plain.texts();
    assert!(!plain.is_error(), "{texts:?}");
    let count = texts.len() - 1;
    assert!(count >= 3, "{texts:?}");
    assert_eq!(
        texts[0],
        format!("Found {count} term matches in text for role '{ENGINEER}'")
    );
    assert!(
        texts[1..]
            .iter()
            .all(|t| t.starts_with("• ") && !t.contains("(pos:"))
    );

    let positioned = call(
        &registry,
        &ctx,
        "find_matches",
        json!({"text": KG_TEXT, "role": ENGINEER, "return_positions": true}),
    )
    .await;
    assert!(
        positioned.texts()[1..]
            .iter()
            .all(|t| t.contains(" (pos: "))
    );
}

/// `kg_analyse` with a role reference: the role's thesaurus, built from this
/// repo's `docs/src/kg`, through terraphim_lsp_core's engine.
#[tokio::test]
async fn kg_analyse_uses_the_role_thesaurus() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = context().await;
    let selected = call(&registry, &ctx, "kg_analyse", json!({"text": KG_TEXT})).await;
    assert!(!selected.is_error(), "{:?}", selected.texts());
    let named = call(
        &registry,
        &ctx,
        "kg_analyse",
        json!({"text": KG_TEXT, "role": ENGINEER}),
    )
    .await;
    // Each call rebuilds the thesaurus from `docs/src/kg`, and that build
    // numbers concepts in a varying order (a synonym such as "middleware"
    // that two pages claim can even change concept), so only the terms and
    // their ranges are compared across the two calls.
    let positions = |output: &ToolOutput| -> Vec<(Value, Value, Value)> {
        let analysis: Value = serde_json::from_str(output.texts()[1]).unwrap();
        analysis["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| (m["term"].clone(), m["text"].clone(), m["range"].clone()))
            .collect()
    };
    assert_eq!(selected.texts()[0], named.texts()[0]);
    assert_eq!(positions(&selected), positions(&named));

    let analysis: Value = serde_json::from_str(named.texts()[1]).unwrap();
    let matches = analysis["matches"].as_array().unwrap();
    assert!(matches.len() >= 3, "{matches:?}");
    assert_eq!(
        named.texts()[0],
        format!("Found {} KG terms in text", matches.len())
    );
    for found in matches {
        let start = found["range"]["start"]["byte"].as_u64().unwrap() as usize;
        let end = found["range"]["end"]["byte"].as_u64().unwrap() as usize;
        assert_eq!(&KG_TEXT[start..end], found["text"].as_str().unwrap());
        // ASCII text: UTF-16 offsets equal byte offsets.
        assert_eq!(found["range"]["start"]["utf16"], start);
        assert!(found["concept_id"].as_u64().is_some());
        assert!(!found["nterm"].as_str().unwrap().is_empty());
    }
    let terms: Vec<&str> = matches
        .iter()
        .map(|m| m["term"].as_str().unwrap())
        .collect();
    assert!(terms.contains(&"knowledge graph"), "{terms:?}");

    // A role without a knowledge graph has no thesaurus to analyse with.
    let output = registry
        .call(
            "kg_analyse",
            json!({"text": KG_TEXT, "role": TITLE_ROLE}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(output.is_error());
    assert!(
        output.texts()[0].contains(&format!("role '{TITLE_ROLE}'")),
        "{:?}",
        output.texts()
    );
}

#[tokio::test]
async fn replace_matches_links_terms() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = context().await;
    let wiki = call(
        &registry,
        &ctx,
        "replace_matches",
        json!({"text": KG_TEXT, "link_type": "wiki"}),
    )
    .await;
    let texts = wiki.texts();
    assert!(!wiki.is_error(), "{texts:?}");
    assert!(texts[0].starts_with("Replaced "), "{texts:?}");
    assert!(texts[0].ends_with(&format!("for role '{ENGINEER}' using wiki format")));
    assert!(texts[1].contains("[["), "{texts:?}");

    let bad = call(
        &registry,
        &ctx,
        "replace_matches",
        json!({"text": KG_TEXT, "link_type": "rtf"}),
    )
    .await;
    assert_eq!(
        bad.texts(),
        ["Invalid link type 'rtf'. Supported types: wiki, html, markdown, plain"]
    );
    assert_eq!(
        registry
            .call("replace_matches", json!({"text": "x"}), &ctx)
            .await,
        Err(ToolError::InvalidParams(
            "Missing 'link_type' parameter".to_owned()
        ))
    );
}

#[tokio::test]
async fn extract_paragraphs_reports_each_match() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = context().await;
    let output = call(
        &registry,
        &ctx,
        "extract_paragraphs_from_automata",
        json!({"text": KG_TEXT}),
    )
    .await;
    let texts = output.texts();
    assert!(!output.is_error(), "{texts:?}");
    let paragraphs = (texts.len() - 1) / 3;
    assert!(paragraphs > 0);
    assert_eq!(
        texts[0],
        format!("Extracted {paragraphs} paragraphs containing matched terms for role '{ENGINEER}'")
    );
    assert!(texts[1].starts_with("Match 1: "));
    assert!(texts[2].starts_with("Paragraph: "));
    assert_eq!(texts[3], "---");
}

#[tokio::test]
async fn connectivity_reports_matched_terms() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = context().await;
    let output = call(
        &registry,
        &ctx,
        "is_all_terms_connected_by_path",
        json!({"text": KG_TEXT}),
    )
    .await;
    let texts = output.texts();
    assert!(!output.is_error(), "{texts:?}");
    assert!(texts[0].starts_with(&format!(
        "Graph Connectivity Result for role '{ENGINEER}':\n- Connected: "
    )));
    assert_eq!(texts.len(), 2);

    let none = call(
        &registry,
        &ctx,
        "is_all_terms_connected_by_path",
        json!({"text": "zzqx wvut"}),
    )
    .await;
    assert_eq!(
        none.texts(),
        [format!(
            "No terms from role '{ENGINEER}' knowledge graph found in the provided text. Cannot check graph connectivity."
        )]
    );

    let title = call(
        &registry,
        &ctx,
        "is_all_terms_connected_by_path",
        json!({"text": KG_TEXT, "role": TITLE_ROLE}),
    )
    .await;
    assert!(joined(&title).contains("Graph connectivity check is only available"));
}

#[tokio::test]
async fn load_thesaurus_reads_a_local_file() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = ToolContext::new();
    let path = repo_root().join("terraphim_server/fixtures/thesaurus_Default.json");
    let terms =
        serde_json::from_str::<Value>(&std::fs::read_to_string(&path).unwrap()).unwrap()["data"]
            .as_object()
            .unwrap()
            .len();
    let path = path.to_string_lossy().into_owned();
    let output = call(
        &registry,
        &ctx,
        "load_thesaurus",
        json!({"automata_path": path}),
    )
    .await;
    let texts = output.texts();
    assert_eq!(
        texts[0],
        format!("Successfully loaded thesaurus from '{path}' with {terms} terms")
    );
    assert_eq!(texts[1], "Preview of terms:");

    let missing = call(
        &registry,
        &ctx,
        "load_thesaurus",
        json!({"automata_path": "/nonexistent/thesaurus.json"}),
    )
    .await;
    assert!(missing.is_error());
    assert!(missing.texts()[0].starts_with("Load thesaurus failed: "));
}

#[tokio::test]
async fn search_returns_documents_as_resources() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = context().await;
    let output = call(
        &registry,
        &ctx,
        "search",
        json!({"query": "graph", "role": ENGINEER, "limit": 3}),
    )
    .await;
    let texts = output.texts();
    assert!(!output.is_error(), "{texts:?}");
    let resources: Vec<_> = output
        .content
        .iter()
        .filter_map(|c| c.as_resource())
        .collect();
    assert!(!resources.is_empty() && resources.len() <= 3, "{texts:?}");
    // An explicit role suppresses the auto-route line (auto_route.rs).
    assert!(
        texts[0].starts_with("Found ") && texts[0].ends_with(" documents matching your query.")
    );
    for resource in resources {
        assert!(resource.uri.starts_with("terraphim://"), "{}", resource.uri);
        assert_eq!(resource.mime_type.as_deref(), Some("text"));
        assert!(resource.text.starts_with("# "), "{}", resource.text);
    }

    // auto_route.rs: without a role the first item explains the routing.
    let routed = call(
        &registry,
        &ctx,
        "search",
        json!({"query": "graph", "limit": 1}),
    )
    .await;
    assert!(
        routed.texts()[0].starts_with("[auto-route]"),
        "{:?}",
        routed.texts()
    );

    // A synonym and its canonical concept return the same documents
    // (test_mcp_role_contract.rs); "datastore" is a synonym of database.
    let canonical = call(
        &registry,
        &ctx,
        "search",
        json!({"query": "database", "role": ENGINEER, "limit": 5}),
    )
    .await;
    let synonym = call(
        &registry,
        &ctx,
        "search",
        json!({"query": "datastore", "role": ENGINEER, "limit": 5}),
    )
    .await;
    // Compared as sets, as test_mcp_role_contract.rs does (it collects a BTreeMap).
    let uris = |output: &ToolOutput| -> std::collections::BTreeSet<String> {
        output
            .content
            .iter()
            .filter_map(|c| c.as_resource().map(|r| r.uri.clone()))
            .collect()
    };
    assert!(!uris(&canonical).is_empty(), "{:?}", canonical.texts());
    assert_eq!(uris(&canonical), uris(&synonym));

    assert_eq!(
        registry
            .call("search", json!({"query": "graph", "limit": -1}), &ctx)
            .await,
        Err(ToolError::InvalidParams(
            "'limit' must be an integer from 0 to 2147483647".to_owned()
        ))
    );
}

#[tokio::test]
async fn role_tools_without_a_config_fail_cleanly() {
    let registry = ToolRegistry::with_builtin_tools();
    let result = registry
        .call("search", json!({"query": "graph"}), &ToolContext::new())
        .await;
    assert!(
        matches!(result, Err(ToolError::Internal(message)) if message.contains("with_config_state"))
    );
}

fn crate_dir() -> String {
    env!("CARGO_MANIFEST_DIR").to_owned()
}

/// Parse `"{score:>5}  {path}"` lines into (score, path).
fn scored_paths(output: &ToolOutput) -> Vec<(i32, String)> {
    output.texts()[1..]
        .iter()
        .map(|line| {
            let (score, path) = line.trim_start().split_once("  ").unwrap();
            (score.parse().unwrap(), path.to_owned())
        })
        .collect()
}

#[tokio::test]
async fn find_files_ranks_paths_and_applies_the_kg_boost() {
    let registry = ToolRegistry::with_builtin_tools();
    let args = json!({"query": "registry", "path": crate_dir(), "limit": 5});
    let plain = call(
        &registry,
        &ToolContext::new(),
        "terraphim_find_files",
        args.clone(),
    )
    .await;
    assert!(!plain.is_error());
    assert!(
        plain.texts()[0].starts_with("Found "),
        "{:?}",
        plain.texts()
    );
    assert!(plain.texts()[0].contains(&format!("files under '{}'", crate_dir())));
    let plain_scores = scored_paths(&plain);
    let registry_rs = plain_scores
        .iter()
        .find(|(_, path)| path == "src/registry.rs")
        .expect("src/registry.rs is found");

    // A thesaurus whose concept matches the path boosts it.
    let thesaurus = terraphim_automata::load_thesaurus_from_json(
        r#"{"name":"t","data":{"registry":{"id":1,"nterm":"registry"}}}"#,
    )
    .unwrap();
    let scorer = Arc::new(terraphim_file_search::kg_scorer::KgPathScorer::new(
        thesaurus,
    ));
    let boosted = call(
        &registry,
        &ToolContext::new().with_kg_scorer(scorer),
        "terraphim_find_files",
        args,
    )
    .await;
    let boosted_score = scored_paths(&boosted)
        .into_iter()
        .find(|(_, path)| path == "src/registry.rs")
        .unwrap()
        .0;
    assert!(
        boosted_score > registry_rs.0,
        "{boosted_score} > {}",
        registry_rs.0
    );
}

#[tokio::test]
async fn find_files_survives_a_negative_limit() {
    // The server read `limit` with `as usize`, so -1 is usize::MAX; the
    // over-fetch multiplication must not overflow and panic the caller.
    let registry = ToolRegistry::with_builtin_tools();
    let output = call(
        &registry,
        &ToolContext::new(),
        "terraphim_find_files",
        json!({"query": "registry", "path": format!("{}/src", crate_dir()), "limit": -1}),
    )
    .await;
    assert!(!output.is_error(), "{:?}", output.texts());
    assert!(
        scored_paths(&output)
            .iter()
            .any(|(_, path)| path == "registry.rs")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn file_tools_refuse_a_non_utf8_tree() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(std::ffi::OsStr::from_bytes(b"bad\xff.txt")),
        "x",
    )
    .unwrap();
    let registry = ToolRegistry::with_builtin_tools();
    let path = dir.path().to_string_lossy().into_owned();
    for (tool, args) in [
        (
            "terraphim_find_files",
            json!({"query": "bad", "path": path}),
        ),
        ("terraphim_grep", json!({"query": "x", "path": path})),
        (
            "terraphim_multi_grep",
            json!({"patterns": ["x"], "path": path}),
        ),
    ] {
        match registry.call(tool, args, &ToolContext::new()).await {
            // test_find_files.rs asserts this wording and the escaped byte.
            Err(ToolError::InvalidParams(message)) => {
                assert!(message.contains("not valid UTF-8"), "{message}");
                assert!(
                    message.contains("\\xff") || message.contains("\\xFF"),
                    "{message}"
                );
            }
            other => panic!("{tool}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn file_tools_report_an_empty_tree() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_string_lossy().into_owned();
    let registry = ToolRegistry::with_builtin_tools();
    let output = call(
        &registry,
        &ToolContext::new(),
        "terraphim_grep",
        json!({"query": "x", "path": path}),
    )
    .await;
    assert_eq!(output.texts(), [format!("No files found under '{path}'")]);
}

#[tokio::test]
async fn grep_returns_file_line_text_and_pages_with_a_cursor() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = ToolContext::new();
    let src = format!("{}/src", crate_dir());
    let content = call(
        &registry,
        &ctx,
        "terraphim_grep",
        json!({"query": "pub struct ToolRegistry", "path": src}),
    )
    .await;
    let texts = content.texts();
    assert!(
        texts[0].starts_with("Found 1 matches across 1 files"),
        "{texts:?}"
    );
    assert!(
        texts[1].starts_with("registry.rs:") && texts[1].ends_with(":pub struct ToolRegistry {"),
        "{texts:?}"
    );

    let files = call(
        &registry,
        &ctx,
        "terraphim_grep",
        json!({"query": "ToolContext", "path": src, "output_mode": "files"}),
    )
    .await;
    let names = &files.texts()[1..];
    assert!(
        names
            .iter()
            .all(|n| !n.contains(':') || n.starts_with("next_cursor: ")),
        "{names:?}"
    );
    assert!(names.contains(&"registry.rs"), "{names:?}");

    // One match per page: follow the cursor and see a different file.
    let first = call(
        &registry,
        &ctx,
        "terraphim_grep",
        json!({"query": "ToolContext", "path": src, "limit": 1}),
    )
    .await;
    let cursor = first
        .texts()
        .iter()
        .find_map(|t| t.strip_prefix("next_cursor: "))
        .expect("a next_cursor with limit 1")
        .to_owned();
    let second = call(
        &registry,
        &ctx,
        "terraphim_grep",
        json!({"query": "ToolContext", "path": src, "limit": 1, "cursor": cursor}),
    )
    .await;
    let file_of = |output: &ToolOutput| output.texts()[1].split(':').next().unwrap().to_owned();
    assert_ne!(file_of(&first), file_of(&second));
}

#[tokio::test]
async fn multi_grep_matches_any_pattern_within_constraints() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = ToolContext::new();
    let output = call(
        &registry,
        &ctx,
        "terraphim_multi_grep",
        json!({"patterns": ["pub struct ToolRegistry", "pub struct ToolSpec"], "path": format!("{}/src", crate_dir()), "constraints": "*.rs"}),
    )
    .await;
    let texts = output.texts();
    assert!(
        texts[0].starts_with("Found 2 matches across 2 files for patterns [\"pub struct ToolRegistry\", \"pub struct ToolSpec\"]"),
        "{texts:?}"
    );
    assert_eq!(
        registry
            .call("terraphim_multi_grep", json!({"patterns": []}), &ctx)
            .await,
        Err(ToolError::InvalidParams(
            "Missing or empty 'patterns' parameter".to_owned()
        ))
    );
}

#[tokio::test]
async fn rlm_tools_relay_a_failed_process() {
    // `false` is a real process that exits 1 whatever its arguments, which is
    // how a failing terraphim_rlm run reaches the tool. It exits without
    // reading stdin, so this also covers the broken-pipe path.
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = ToolContext::new().with_rlm_binary("false");
    for tool in [
        "rlm_code",
        "rlm_bash",
        "rlm_query",
        "rlm_context",
        "rlm_snapshot",
        "rlm_status",
    ] {
        let output = call(&registry, &ctx, tool, json!({"session_id": "s1"})).await;
        assert!(output.is_error(), "{tool}");
        assert!(
            output.texts()[0]
                .starts_with("RLM execution failed (exit code Some(1)):\nstdout: \nstderr: "),
            "{tool}: {:?}",
            output.texts()
        );
    }
    let absent = ToolContext::new().with_rlm_binary("/nonexistent/terraphim_rlm");
    assert!(matches!(
        registry.call("rlm_status", json!({}), &absent).await,
        Err(ToolError::Internal(message)) if message.starts_with("Failed to spawn terraphim_rlm: ")
    ));
}

/// Needs a real `terraphim_rlm` built with its `cli` feature:
/// `cargo build -p terraphim_rlm --features cli` then
/// `TERRAPHIM_RLM_BIN=<target>/debug/terraphim_rlm cargo test -p terraphim_tools --test native_tools -- --ignored`.
#[tokio::test]
#[ignore = "needs TERRAPHIM_RLM_BIN pointing at a terraphim_rlm CLI build"]
async fn rlm_status_relays_the_real_cli_reply() {
    let binary = std::env::var("TERRAPHIM_RLM_BIN")
        .expect("TERRAPHIM_RLM_BIN must point at a terraphim_rlm CLI build");
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = ToolContext::new().with_rlm_binary(binary);
    let output = call(&registry, &ctx, "rlm_status", json!({})).await;
    let text = joined(&output);
    assert!(!text.starts_with("Failed to parse RLM output"), "{text}");
    assert!(!text.starts_with("RLM execution failed"), "{text}");
}
