//! `tests/test_mcp_role_contract.rs` (10765b3): authored synonyms and
//! role-bound autocomplete over real stdio.
//!
//! The fixture tree, flags (`--profile server --config-dir <project>`, the
//! project as working directory) and expectations are the original's. The
//! original inherited the caller's `HOME`; here it is the hermetic root's.

use std::collections::{BTreeMap, HashSet};
use std::fs;

use serde_json::{Value, json};

use crate::support::{HermeticRoot, Server};

struct Fixture {
    root: HermeticRoot,
    server: Server,
}

impl Fixture {
    fn start() -> Self {
        Self::with_fuzzy_candidate(false)
    }

    fn with_fuzzy_candidate(include_icon: bool) -> Self {
        let root = HermeticRoot::new();
        let project = root.path().join("project with spaces");
        fs::create_dir_all(project.join(".terraphim")).unwrap();
        let mut roles = serde_json::Map::new();
        for (name, canonical, alias) in [
            ("project", "Risk", "Concern"),
            ("garden", "Orchid", "Flower"),
        ] {
            let concepts = project.join(name).join("concepts");
            let corpus = project.join(name).join("corpus");
            fs::create_dir_all(&concepts).unwrap();
            fs::create_dir_all(&corpus).unwrap();
            fs::write(
                concepts.join(format!("{canonical}.md")),
                format!("# {canonical}\nsynonyms:: {alias}\n"),
            )
            .unwrap();
            for (i, suffix) in [
                "requires a decision.",
                "requires a mitigation.",
                "requires a review.",
            ]
            .iter()
            .enumerate()
            {
                fs::write(
                    corpus.join(format!("decision-{i}.md")),
                    format!("{canonical} {suffix}\n"),
                )
                .unwrap();
            }
            if include_icon && name == "project" {
                fs::write(concepts.join("Icon.md"), "# Icon\nsynonyms:: Pictogram\n").unwrap();
                fs::write(
                    corpus.join("icon.md"),
                    "Icon identifies the review action.\n",
                )
                .unwrap();
            }
            roles.insert(name.into(), json!({"name":name,"relevance_function":"terraphim-graph","terraphim_it":false,"theme":"lumen","kg":{"automata_path":null,"knowledge_graph_local":{"input_type":"markdown","path":concepts},"public":false,"publish":false},"haystacks":[{"location":corpus,"service":"Ripgrep","read_only":true,"extra_parameters":{}}],"extra":{}}));
        }
        // Replace the profile's remote-backed defaults with local, empty roles.
        for name in ["Default", "Engineer", "System Operator"] {
            roles.insert(name.into(), json!({"name":name,"relevance_function":"title-scorer","terraphim_it":false,"theme":"lumen","kg":null,"haystacks":[],"extra":{}}));
        }
        fs::write(
            project.join(".terraphim/config.json"),
            serde_json::to_vec_pretty(
                &json!({"selected_role":"project","default_role":"project","roles":roles}),
            )
            .unwrap(),
        )
        .unwrap();
        let project_arg = project.to_string_lossy().into_owned();
        let server = Server::start(
            &root,
            &project,
            &["--profile", "server", "--config-dir", &project_arg],
        );
        Self { root, server }
    }

    fn call(&mut self, name: &str, args: Value) -> Value {
        self.server.call(name, args).0
    }
}

fn resources(value: &Value) -> BTreeMap<String, String> {
    value["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| {
            let resource = item.get("resource")?;
            Some((
                resource["uri"].as_str()?.to_owned(),
                resource["text"].as_str()?.to_owned(),
            ))
        })
        .collect()
}

fn texts(value: &Value) -> String {
    value["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// test_mcp_role_contract.rs:150
#[test]
fn authored_synonym_retrieves_actual_canonical_documents() {
    let mut f = Fixture::start();
    let canonical = f.call(
        "search",
        json!({"query":"Risk","role":"project","limit":20}),
    );
    let synonym = f.call(
        "search",
        json!({"query":"Concern","role":"project","limit":20}),
    );
    let expected = resources(&canonical);
    assert_eq!(expected.len(), 3, "canonical retrieval: {canonical}");
    for text in expected.values() {
        assert!(text.contains("Risk requires"));
        assert!(!text.contains("Concern"));
    }
    assert_eq!(
        resources(&synonym),
        expected,
        "authored synonym must retrieve the same saved documents: {synonym}"
    );
    let baseline = f.call("search", json!({"query":"Unrelated","role":"project"}));
    assert!(resources(&baseline).is_empty());
    assert!(f.root.path().exists());
}

/// test_mcp_role_contract.rs:192
#[test]
fn autocomplete_refuses_unknown_roles() {
    let mut f = Fixture::start();
    f.call("build_autocomplete_index", json!({"role":"project"}));
    for tool in ["autocomplete_terms", "autocomplete_with_snippets"] {
        let value = f.call(tool, json!({"query":"Con","role":"missing-role","limit":8}));
        assert_eq!(
            value["isError"], true,
            "unknown role must not use another role's index: {value}"
        );
        assert!(!texts(&value).contains("\nConcern"));
    }
}

/// test_mcp_role_contract.rs:219
#[test]
fn autocomplete_retains_disjoint_role_indexes_and_selected_role() {
    let mut f = Fixture::start();
    for role in ["project", "garden"] {
        let result = f.call("build_autocomplete_index", json!({"role":role}));
        assert_ne!(result["isError"], true, "{result}");
    }
    for (role, query, expected, forbidden) in [
        ("project", "Con", "Concern", "Flower"),
        ("garden", "Flo", "Flower", "Concern"),
        ("project", "Con", "Concern", "Flower"),
    ] {
        for tool in ["autocomplete_terms", "autocomplete_with_snippets"] {
            let result = f.call(tool, json!({"query":query,"role":role,"limit":8}));
            assert_ne!(result["isError"], true, "{result}");
            assert!(
                texts(&result)
                    .to_lowercase()
                    .contains(&expected.to_lowercase()),
                "{result}"
            );
            assert!(
                !texts(&result)
                    .to_lowercase()
                    .contains(&forbidden.to_lowercase()),
                "{result}"
            );
        }
    }
    let selected = f.call("autocomplete_terms", json!({"query":"Con","limit":8}));
    assert!(
        texts(&selected).contains("concern"),
        "omitted role must use selected project role: {selected}"
    );
}

/// test_mcp_role_contract.rs:275
#[test]
fn synonym_union_deduplicates_before_pagination() {
    let mut f = Fixture::start();
    fs::write(
        f.root
            .path()
            .join("project with spaces/project/corpus/both.md"),
        "Risk and Concern refer to the same event.\n",
    )
    .unwrap();
    let all = f.call("search", json!({"query":"Concern","role":"project"}));
    assert_eq!(resources(&all).len(), 4, "{all}");
    let mut pages = BTreeMap::new();
    for skip in 0..4 {
        let alias = f.call(
            "search",
            json!({"query":"Concern","role":"project","limit":1,"skip":skip}),
        );
        let canonical = f.call(
            "search",
            json!({"query":"Risk","role":"project","limit":1,"skip":skip}),
        );
        assert_eq!(resources(&alias), resources(&canonical));
        assert_eq!(resources(&alias).len(), 1);
        pages.extend(resources(&alias));
    }
    assert_eq!(pages, resources(&all));
    for (name, args) in [
        (
            "zero",
            json!({"query":"Concern","role":"project","limit":0}),
        ),
        (
            "exhausted",
            json!({"query":"Concern","role":"project","skip":4}),
        ),
        (
            "substring",
            json!({"query":"UnrelatedConcern","role":"project"}),
        ),
        (
            "compound",
            json!({"query":"Concern requires","role":"project"}),
        ),
    ] {
        let result = f.call("search", args);
        assert!(resources(&result).is_empty(), "{name}: {result}");
    }
    for args in [
        json!({"query":"Concern","role":"project","limit":-1}),
        json!({"query":"Concern","role":"project","skip":-1}),
        json!({"query":"Concern","role":"missing-role"}),
    ] {
        let result = f.server.call_tool("search", args.clone());
        if args["role"] == "missing-role" {
            assert_eq!(result.unwrap().is_error(), Some(true));
        } else {
            assert!(
                result.is_err(),
                "invalid pagination must fail before execution"
            );
        }
    }
}

/// test_mcp_role_contract.rs:359
#[test]
fn autocomplete_snippets_use_the_requested_role_haystack() {
    let mut f = Fixture::start();
    f.call("build_autocomplete_index", json!({"role":"garden"}));
    let result = f.call(
        "autocomplete_with_snippets",
        json!({"query":"Flo","role":"garden","limit":2}),
    );
    assert_ne!(result["isError"], true, "{result}");
    assert!(texts(&result).contains("Orchid requires"), "{result}");
    assert!(!texts(&result).contains("Risk requires"), "{result}");
}

/// test_mcp_role_contract.rs:382
#[test]
fn deserialised_index_cannot_impersonate_a_role_and_config_changes_invalidate_cache() {
    let mut f = Fixture::start();
    for role in ["project", "garden"] {
        f.call("build_autocomplete_index", json!({"role":role}));
    }
    let serialised = f.call("serialize_autocomplete_index", json!({}));
    let encoded = serialised["content"][2]["text"]
        .as_str()
        .expect("encoded index")
        .to_owned();
    let loaded = f.call(
        "deserialize_autocomplete_index",
        json!({"base64_data":encoded}),
    );
    assert_ne!(loaded["isError"], true, "{loaded}");
    let project = f.call(
        "autocomplete_terms",
        json!({"query":"Con","role":"project"}),
    );
    assert!(texts(&project).contains("concern"), "{project}");
    let mut config: Value = serde_json::from_slice(
        &fs::read(
            f.root
                .path()
                .join("project with spaces/.terraphim/config.json"),
        )
        .unwrap(),
    )
    .unwrap();
    config["id"] = json!("Server");
    config["roles"]["project"]["kg"] = config["roles"]["garden"]["kg"].clone();
    config["roles"].as_object_mut().unwrap().remove("garden");
    let updated = f.call(
        "update_config_tool",
        json!({"config_str":config.to_string()}),
    );
    assert_ne!(updated["isError"], true, "{updated}");
    for role in ["project", "garden"] {
        let result = f.call("autocomplete_terms", json!({"query":"Con","role":role}));
        assert_eq!(result["isError"], true, "{result}");
    }
    f.call("build_autocomplete_index", json!({"role":"project"}));
    let new = f.call(
        "autocomplete_terms",
        json!({"query":"Flo","role":"project"}),
    );
    assert!(texts(&new).contains("flower"), "{new}");
    assert!(!texts(&new).contains("concern"), "{new}");
}

/// test_mcp_role_contract.rs:465
#[test]
fn pagination_schema_is_enforced_without_integer_wrapping() {
    let mut f = Fixture::start();
    let tools = f.server.list_tools();
    let search = tools
        .iter()
        .find(|tool| tool["name"] == "search")
        .expect("search tool");
    assert_eq!(
        search["inputSchema"]["properties"]["limit"]["maximum"],
        i32::MAX
    );
    for field in ["limit", "skip"] {
        for value in [
            json!(4294967296_u64),
            json!(i64::MAX),
            json!(1.5),
            json!("2"),
            json!(-1),
            json!(null),
        ] {
            let mut args = json!({"query":"Concern","role":"project"});
            args[field] = value;
            let result = f.server.call_tool("search", args.clone());
            assert!(
                result.is_err(),
                "{field} accepted invalid arguments: {args}"
            );
        }
    }
}

/// test_mcp_role_contract.rs:506
#[test]
fn fuzzy_autocomplete_returns_authored_terms_from_the_real_index() {
    let mut f = Fixture::start();
    let built = f.call("build_autocomplete_index", json!({"role":"project"}));
    assert_ne!(built["isError"], true);
    for (tool, arguments) in [
        (
            "fuzzy_autocomplete_search",
            json!({"query":"concrn","similarity":0.8,"limit":8}),
        ),
        (
            "fuzzy_autocomplete_search_jaro_winkler",
            json!({"query":"concrn","similarity":0.8,"limit":8}),
        ),
        (
            "fuzzy_autocomplete_search_levenshtein",
            json!({"query":"concrn","max_edit_distance":1,"limit":8}),
        ),
    ] {
        let result = f.call(tool, arguments);
        assert_ne!(result["isError"], true, "{result}");
        let suggestions = result["content"]
            .as_array()
            .unwrap()
            .iter()
            .skip(1)
            .filter_map(|item| item["text"].as_str())
            .collect::<Vec<_>>();
        assert!(
            suggestions
                .iter()
                .any(|value| value.to_lowercase().contains("concern")),
            "{result}"
        );
        assert!(
            suggestions
                .iter()
                .all(|value| !value.to_lowercase().contains("flower")),
            "{result}"
        );
    }
    let absent = f.call(
        "fuzzy_autocomplete_search",
        json!({"query":"zzzzzz","similarity":1.0,"limit":8}),
    );
    assert_ne!(absent["isError"], true);
    assert_eq!(absent["content"].as_array().unwrap().len(), 1, "{absent}");
}

fn check_unique_aliases_after_rebuild(tool: &str) {
    let mut f = Fixture::start();
    for role in ["project", "garden", "project"] {
        f.call("build_autocomplete_index", json!({"role":role}));
        let query = if role == "project" { "Con" } else { "Flo" };
        let alias = if role == "project" {
            "concern"
        } else {
            "flower"
        };
        let canonical = if role == "project" { "risk" } else { "orchid" };
        for limit in [0usize, 1, 2, 5] {
            let result = f.call(tool, json!({"query":query,"role":role,"limit":limit}));
            assert_ne!(result["isError"], true, "{result}");
            let items: Vec<_> = result["content"]
                .as_array()
                .unwrap()
                .iter()
                .skip(1)
                .map(|x| x["text"].as_str().unwrap())
                .collect();
            let unique: HashSet<_> = items.iter().copied().collect();
            assert_eq!(unique.len(), items.len(), "duplicate suggestions: {result}");
            let count = if tool == "autocomplete_terms" {
                limit.min(2)
            } else {
                limit.min(1)
            };
            assert_eq!(
                items.len(),
                count,
                "distinct aliases must fill their available slots: {result}"
            );
            assert_eq!(
                result["content"][0]["text"],
                format!("Found {count} suggestions")
            );
            if limit > 0 {
                assert!(items[0].starts_with(alias), "{result}");
            }
            if tool == "autocomplete_terms" && limit >= 2 {
                assert!(
                    items.contains(&canonical),
                    "same-concept alias must remain distinct: {result}"
                );
            }
        }
    }
}

fn check_distinct_fuzzy_slot(tool: &str) {
    let mut f = Fixture::with_fuzzy_candidate(true);
    f.call("build_autocomplete_index", json!({"role":"project"}));
    // The real fuzzy index must contain the distinct candidate before checking
    // that the combined autocomplete endpoints preserve its available slot.
    let fuzzy = f.call(
        "fuzzy_autocomplete_search",
        json!({"query":"con","similarity":0.6,"limit":2}),
    );
    assert!(texts(&fuzzy).contains("icon"), "{fuzzy}");
    let result = f.call(tool, json!({"query":"con","role":"project","limit":2}));
    assert_ne!(result["isError"], true, "{result}");
    let items: Vec<_> = result["content"]
        .as_array()
        .unwrap()
        .iter()
        .skip(1)
        .map(|x| x["text"].as_str().unwrap())
        .collect();
    assert_eq!(items.len(), 2, "{result}");
    assert!(
        items[0].starts_with("concern"),
        "prefix remains first: {result}"
    );
    assert!(
        items[1].starts_with("icon"),
        "duplicate prefix must not consume the fuzzy slot: {result}"
    );
    if tool == "autocomplete_with_snippets" {
        assert!(items[0].contains("Risk requires"), "{result}");
        assert!(
            items[1].contains("Icon identifies the review action."),
            "{result}"
        );
    }
    assert_eq!(result["content"][0]["text"], "Found 2 suggestions");
}

/// test_mcp_role_contract.rs:683
#[test]
fn autocomplete_terms_deduplicates_authored_aliases_after_rebuild() {
    check_unique_aliases_after_rebuild("autocomplete_terms");
}

/// test_mcp_role_contract.rs:687
#[test]
fn autocomplete_snippets_deduplicates_authored_aliases_after_rebuild() {
    check_unique_aliases_after_rebuild("autocomplete_with_snippets");
}

/// test_mcp_role_contract.rs:691
#[test]
fn autocomplete_terms_deduplicates_before_limit() {
    check_distinct_fuzzy_slot("autocomplete_terms");
}

/// test_mcp_role_contract.rs:695
#[test]
fn autocomplete_snippets_deduplicates_before_limit() {
    check_distinct_fuzzy_slot("autocomplete_with_snippets");
}
