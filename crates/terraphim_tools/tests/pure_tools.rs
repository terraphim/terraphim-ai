//! Registry behaviour and the `pure` tools, called through the registry.
//!
//! Data is real: the Engineering thesaurus fixture in `terraphim_server/fixtures`,
//! ripgrep's own `--json` output for `json_decode`, and the tool specs of
//! terraphim-clients' `terraphim_mcp_server` at 10765b3, captured in
//! `tests/fixtures/mcp_server_tools_10765b3.json` by compiling that server's
//! `list_tools` literals unchanged.

use std::path::PathBuf;
use std::process::Command;

use base64::Engine;
use serde_json::{Value, json};
use terraphim_tools::{
    Content, Tool, ToolAnnotations, ToolContext, ToolError, ToolOutput, ToolRegistry, ToolResult,
    ToolSpec, capability,
};

/// A host-defined tool: answers with its arguments as text.
struct EchoTool {
    spec: ToolSpec,
}

impl EchoTool {
    fn new(name: &str, capability: &str, annotations: ToolAnnotations) -> Self {
        Self {
            spec: ToolSpec::new(
                name,
                "Echo",
                "Answers with its arguments",
                json!({"type": "object"}),
                annotations,
                capability,
            ),
        }
    }
}

#[async_trait::async_trait]
impl Tool for EchoTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> ToolResult {
        Ok(ToolOutput::success(vec![Content::text(args.to_string())]))
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn thesaurus_fixture() -> String {
    std::fs::read_to_string(repo_root().join("terraphim_server/fixtures/thesaurus_Default.json"))
        .expect("thesaurus fixture")
}

/// Term count of the fixture, read with serde_json rather than the code under test.
fn fixture_term_count() -> usize {
    let value: Value = serde_json::from_str(&thesaurus_fixture()).unwrap();
    value["data"].as_object().unwrap().len()
}

fn golden_specs() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/mcp_server_tools_10765b3.json")).unwrap()
}

const PURE_TOOLS: [&str; 7] = [
    "fuzzy_autocomplete_search",
    "fuzzy_autocomplete_search_levenshtein",
    "fuzzy_autocomplete_search_jaro_winkler",
    "serialize_autocomplete_index",
    "deserialize_autocomplete_index",
    "json_decode",
    "load_thesaurus_from_json",
];

#[test]
fn registry_lists_the_mcp_server_tools_in_order_with_identical_specs() {
    let registry = ToolRegistry::with_builtin_tools();
    let golden = golden_specs();
    assert_eq!(golden.len(), 26);
    let expected: Vec<&Value> = golden
        .iter()
        .filter(|spec| {
            cfg!(feature = "native") || PURE_TOOLS.contains(&spec["name"].as_str().unwrap())
        })
        .collect();
    let listed = registry.list();
    // The 26 legacy tools come first; the tools over terraphim_lsp_core,
    // terraphim_sessions and terraphim_mcp_search follow (tests/crate_tools.rs).
    let added: Vec<&str> = listed[expected.len()..]
        .iter()
        .map(|spec| spec.name.as_str())
        .collect();
    if cfg!(feature = "native") {
        assert_eq!(added, ["kg_analyse", "sessions_search", "mcp_tool_search"]);
    } else {
        assert_eq!(added, ["kg_analyse", "mcp_tool_search"]);
    }
    for (spec, golden) in listed.iter().zip(expected) {
        assert_eq!(spec.name, golden["name"].as_str().unwrap());
        assert_eq!(spec.title.as_deref(), golden["title"].as_str());
        assert_eq!(spec.description, golden["description"].as_str().unwrap());
        assert_eq!(
            spec.input_schema_json(),
            &golden["inputSchema"],
            "schema of {}",
            spec.name
        );
        assert!(
            spec.required_capability.starts_with("terraphim."),
            "{} needs a capability",
            spec.name
        );
    }
}

#[test]
fn registry_rejects_duplicates_and_reports_unknown_tools() {
    let mut registry = ToolRegistry::with_builtin_tools();
    let clash = EchoTool::new(
        "json_decode",
        capability::KG_READ,
        ToolAnnotations::READ_ONLY_CLOSED,
    );
    assert_eq!(
        registry.register(clash),
        Err(terraphim_tools::RegistryError::Duplicate(
            "json_decode".to_owned()
        ))
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let result = runtime.block_on(registry.call("no_such_tool", json!({}), &ToolContext::new()));
    assert_eq!(result, Err(ToolError::NotFound("no_such_tool".to_owned())));
}

#[test]
fn a_new_context_grants_exactly_the_builtin_capabilities() {
    let ctx = ToolContext::new();
    let mut builtin: Vec<&str> = capability::BUILTIN.to_vec();
    builtin.sort_unstable();
    assert_eq!(ctx.grants().collect::<Vec<_>>(), builtin);
    // Every built-in tool needs one of them, so each runs under the default.
    for spec in ToolRegistry::with_builtin_tools().list() {
        assert!(ctx.is_granted(&spec.required_capability), "{}", spec.name);
    }
}

#[tokio::test]
async fn a_builtin_tool_runs_under_the_default_grants_and_not_when_narrowed() {
    let registry = ToolRegistry::with_builtin_tools();
    let args = json!({"json_str": r#"{"name":"t","data":{"foo":{"id":1,"nterm":"foo"}}}"#});
    let output = registry
        .call(
            "load_thesaurus_from_json",
            args.clone(),
            &ToolContext::new(),
        )
        .await
        .expect("the built-in default grants terraphim.kg.read");
    assert!(!output.is_error());

    let narrowed = ToolContext::new().with_grants([capability::TOOLS_SEARCH]);
    assert_eq!(
        registry
            .call("load_thesaurus_from_json", args.clone(), &narrowed)
            .await,
        Err(ToolError::PermissionDenied {
            tool: "load_thesaurus_from_json".to_owned(),
            capability: capability::KG_READ.to_owned(),
        })
    );
    let regranted = narrowed.grant(capability::KG_READ);
    assert!(
        registry
            .call("load_thesaurus_from_json", args, &regranted)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_tool_needing_a_capability_outside_the_default_runs_only_when_granted() {
    const EXTERNAL: &str = "terraphim.mcp.external.echo";
    let mut registry = ToolRegistry::new();
    registry
        .register(EchoTool::new(
            "echo",
            EXTERNAL,
            ToolAnnotations::READ_ONLY_OPEN,
        ))
        .unwrap();
    let base = ToolContext::new();

    let denied = registry.call("echo", json!({"a": 1}), &base).await;
    assert_eq!(
        denied,
        Err(ToolError::PermissionDenied {
            tool: "echo".to_owned(),
            capability: EXTERNAL.to_owned(),
        })
    );
    assert_eq!(
        denied.unwrap_err().to_string(),
        "permission denied: tool `echo` needs capability `terraphim.mcp.external.echo`"
    );

    // A grant on a clone leaves the original context as it was.
    let granted = base.clone().grant(EXTERNAL);
    let output = registry
        .call("echo", json!({"a": 1}), &granted)
        .await
        .unwrap();
    assert_eq!(output.texts(), [r#"{"a":1}"#]);
    assert!(!base.is_granted(EXTERNAL));
    assert!(registry.call("echo", json!({}), &base).await.is_err());

    // An unknown tool is still unknown, whatever is granted.
    assert_eq!(
        registry
            .call(
                "nope",
                json!({}),
                &ToolContext::new().with_grants(Vec::<String>::new())
            )
            .await,
        Err(ToolError::NotFound("nope".to_owned()))
    );
    assert_eq!(registry.spec("echo").unwrap().required_capability, EXTERNAL);
    assert!(registry.contains("echo") && !registry.contains("nope"));
}

#[test]
fn tool_output_serialises_to_the_mcp_call_tool_result_shape() {
    let output = ToolOutput::success(vec![
        Content::text("Found 1 documents matching your query."),
        Content::resource("terraphim://doc-1", "# Title\n\nBody"),
    ]);
    assert_eq!(
        serde_json::to_value(&output).unwrap(),
        json!({
            "content": [
                {"type": "text", "text": "Found 1 documents matching your query."},
                {"type": "resource", "resource": {"uri": "terraphim://doc-1", "mimeType": "text", "text": "# Title\n\nBody"}}
            ],
            "isError": false
        })
    );
    assert_eq!(
        serde_json::to_value(ToolOutput::error_text("boom")).unwrap(),
        json!({"content": [{"type": "text", "text": "boom"}], "isError": true})
    );
}

#[tokio::test]
async fn load_thesaurus_from_json_previews_the_fixture() {
    let registry = ToolRegistry::with_builtin_tools();
    let output = registry
        .call(
            "load_thesaurus_from_json",
            json!({"json_str": thesaurus_fixture()}),
            &ToolContext::new(),
        )
        .await
        .unwrap();
    let count = fixture_term_count();
    let texts = output.texts();
    assert!(!output.is_error());
    assert_eq!(
        texts[0],
        format!("Successfully loaded thesaurus from JSON with {count} terms")
    );
    assert_eq!(texts[1], "Preview of terms:");
    assert_eq!(texts.len(), 2 + 10 + 1);
    assert!(
        texts[2..12]
            .iter()
            .all(|line| line.starts_with("• ") && line.contains(" -> "))
    );
    assert_eq!(texts[12], format!("... and {} more terms", count - 10));

    let invalid = registry
        .call(
            "load_thesaurus_from_json",
            json!({"json_str": "not json"}),
            &ToolContext::new(),
        )
        .await
        .unwrap();
    assert!(invalid.is_error());
    assert!(invalid.texts()[0].starts_with("Load thesaurus from JSON failed: "));
}

#[tokio::test]
async fn json_decode_parses_real_ripgrep_json() {
    // json_decode reads ripgrep `--json` messages; produce real ones.
    let fixture = repo_root().join("terraphim_server/fixtures/haystack/machine_learning.md");
    let rg = Command::new("rg")
        .args(["--json", "learning"])
        .arg(&fixture)
        .output()
        .expect("ripgrep (rg) must be installed");
    let jsonlines = String::from_utf8(rg.stdout).unwrap();
    let lines = jsonlines.lines().filter(|l| !l.is_empty()).count();
    assert!(lines >= 3, "begin, match and end messages expected");

    let registry = ToolRegistry::with_builtin_tools();
    let output = registry
        .call(
            "json_decode",
            json!({"jsonlines": jsonlines}),
            &ToolContext::new(),
        )
        .await
        .unwrap();
    let texts = output.texts();
    assert!(!output.is_error(), "{texts:?}");
    assert_eq!(
        texts[0],
        format!("Successfully parsed {lines} Logseq messages")
    );
    assert_eq!(texts.len(), 1 + lines);
    assert!(texts[1].starts_with("Message 1: Begin("), "{}", texts[1]);

    let missing = registry
        .call("json_decode", json!({}), &ToolContext::new())
        .await;
    assert_eq!(
        missing,
        Err(ToolError::InvalidParams(
            "Missing 'jsonlines' parameter".to_owned()
        ))
    );
}

#[tokio::test]
async fn autocomplete_tools_need_an_index_first() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = ToolContext::new();
    for (tool, args) in [
        ("fuzzy_autocomplete_search", json!({"query": "life"})),
        (
            "fuzzy_autocomplete_search_jaro_winkler",
            json!({"query": "life"}),
        ),
        (
            "fuzzy_autocomplete_search_levenshtein",
            json!({"query": "life"}),
        ),
        ("serialize_autocomplete_index", json!({})),
    ] {
        let output = registry.call(tool, args, &ctx).await.unwrap();
        assert!(output.is_error());
        assert_eq!(
            output.texts(),
            ["Autocomplete index not built. Please run 'build_autocomplete_index' first."],
            "{tool}"
        );
    }
    assert_eq!(
        registry
            .call("fuzzy_autocomplete_search", json!({"limit": 3}), &ctx)
            .await,
        Err(ToolError::InvalidParams(
            "Missing 'query' parameter".to_owned()
        ))
    );
}

/// An index of the fixture thesaurus, serialised and base64 encoded.
fn fixture_index_base64() -> (String, usize) {
    let thesaurus = terraphim_automata::load_thesaurus_from_json(&thesaurus_fixture()).unwrap();
    let index = terraphim_automata::build_autocomplete_index(thesaurus, None).unwrap();
    let bytes = terraphim_automata::serialize_autocomplete_index(&index).unwrap();
    (
        base64::engine::general_purpose::STANDARD.encode(bytes),
        index.len(),
    )
}

#[tokio::test]
async fn deserialised_index_backs_the_fuzzy_and_serialise_tools() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = ToolContext::new();
    let (base64_data, terms) = fixture_index_base64();

    let loaded = registry
        .call(
            "deserialize_autocomplete_index",
            json!({"base64_data": base64_data}),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(
        loaded.texts(),
        [format!(
            "Successfully deserialized autocomplete index with {terms} terms"
        )]
    );

    for (tool, label) in [
        ("fuzzy_autocomplete_search", ""),
        ("fuzzy_autocomplete_search_jaro_winkler", "Jaro-Winkler "),
        ("fuzzy_autocomplete_search_levenshtein", "Levenshtein "),
    ] {
        let output = registry
            .call(tool, json!({"query": "life cycle", "limit": 4}), &ctx)
            .await
            .unwrap();
        let texts = output.texts();
        assert!(!output.is_error(), "{tool}: {texts:?}");
        let found = texts.len() - 1;
        assert!(found > 0 && found <= 4, "{tool}: {texts:?}");
        assert_eq!(
            texts[0],
            format!("Found {found} {label}autocomplete suggestions for 'life cycle'")
        );
        assert!(
            texts[1..]
                .iter()
                .all(|line| line.starts_with("• ") && line.contains(" (score: ")),
            "{tool}: {texts:?}"
        );
    }

    let serialised = registry
        .call("serialize_autocomplete_index", json!({}), &ctx)
        .await
        .unwrap();
    let texts = serialised.texts();
    assert_eq!(texts.len(), 3);
    assert_eq!(texts[1], "Base64 encoded data:");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(texts[2])
        .unwrap();
    assert_eq!(
        texts[0],
        format!(
            "Successfully serialized autocomplete index to {} bytes",
            bytes.len()
        )
    );
    let round_trip = terraphim_automata::deserialize_autocomplete_index(&bytes).unwrap();
    assert_eq!(round_trip.len(), terms);
}

#[tokio::test]
async fn deserialise_rejects_bad_input() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = ToolContext::new();
    let not_base64 = registry
        .call(
            "deserialize_autocomplete_index",
            json!({"base64_data": "***"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(not_base64.is_error());
    assert!(not_base64.texts()[0].starts_with("Invalid base64 data: "));

    let not_an_index = registry
        .call(
            "deserialize_autocomplete_index",
            json!({"base64_data": base64::engine::general_purpose::STANDARD.encode(b"not an index")}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(not_an_index.is_error());
    assert!(not_an_index.texts()[0].starts_with("Deserialize autocomplete index failed: "));
}

#[tokio::test]
async fn contexts_share_state_across_clones() {
    let registry = ToolRegistry::with_builtin_tools();
    let ctx = ToolContext::new();
    let clone = ctx.clone();
    let (base64_data, _) = fixture_index_base64();
    registry
        .call(
            "deserialize_autocomplete_index",
            json!({"base64_data": base64_data}),
            &clone,
        )
        .await
        .unwrap();
    let output = registry
        .call(
            "fuzzy_autocomplete_search",
            json!({"query": "operation"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!output.is_error(), "{:?}", output.texts());
}
