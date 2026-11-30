//! Autocomplete tools over the context's active index (`pure`).
//!
//! Ported from terraphim-clients `crates/terraphim_mcp_server/src/lib.rs`
//! (`fuzzy_autocomplete_search`, `fuzzy_autocomplete_search_levenshtein`,
//! `fuzzy_autocomplete_search_jaro_winkler`, `serialize_autocomplete_index`,
//! `deserialize_autocomplete_index`, `prefix_fuzzy_suggestions`).

use std::sync::Arc;

use base64::Engine;
use serde_json::{Value, json};
use terraphim_automata::AutocompleteIndex;

use crate::args::Args;
use crate::registry::{BuiltinTool, ToolContext, builtin};
use crate::result::{Content, ToolOutput, ToolResult};
use crate::spec::{ToolAnnotations, ToolSpec, capability};

/// The autocomplete indices a context holds.
///
/// `active` is what the fuzzy and serialise tools read. `roles` keeps one
/// index per role, with the role configuration it was built from, for the
/// role-bound `autocomplete_terms` and `autocomplete_with_snippets` (native).
#[derive(Default)]
pub(crate) struct AutocompleteState {
    pub(crate) active: Option<Arc<AutocompleteIndex>>,
    #[cfg(feature = "native")]
    pub(crate) roles: std::collections::HashMap<
        terraphim_types::RoleName,
        (terraphim_config::Role, Arc<AutocompleteIndex>),
    >,
}

pub(crate) const INDEX_NOT_BUILT: &str =
    "Autocomplete index not built. Please run 'build_autocomplete_index' first.";

/// Merge prefix and fuzzy suggestions without letting repeated terms consume slots.
///
/// The fuzzy search already includes prefix matches. Keep distinct authored
/// aliases of one concept, but accept each normalised displayed term/concept
/// pair only once. Used by the role-bound tools, hence `native` only.
#[cfg(feature = "native")]
pub(crate) fn prefix_fuzzy_suggestions(
    index: &AutocompleteIndex,
    query: &str,
    limit: usize,
) -> Vec<terraphim_automata::AutocompleteResult> {
    use terraphim_types::NormalizedTermValue;
    let mut results = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if limit == 0 {
        return results;
    }
    if let Ok(prefix) = terraphim_automata::autocomplete_search(index, query, Some(limit)) {
        for result in prefix {
            if seen.insert((NormalizedTermValue::from(result.term.as_str()), result.id)) {
                results.push(result);
            }
        }
    }
    if results.len() < limit
        && let Ok(fuzzy) =
            terraphim_automata::fuzzy_autocomplete_search(index, query, 0.6, Some(limit))
    {
        for result in fuzzy {
            if seen.insert((NormalizedTermValue::from(result.term.as_str()), result.id)) {
                results.push(result);
                if results.len() == limit {
                    break;
                }
            }
        }
    }
    results
}

fn fuzzy_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "description": "The text to get autocomplete suggestions for"
            },
            "similarity": {
                "type": "number",
                "description": "Minimum Jaro-Winkler similarity threshold (0.0-1.0, default: 0.6)"
            },
            "limit": {
                "type": "integer",
                "description": "Maximum number of suggestions to return (default: 10)"
            }
        },
        "required": ["query"]
    })
}

/// Which algorithm, and how its summary line and error are worded.
#[derive(Clone, Copy)]
enum Fuzzy {
    Default,
    JaroWinkler,
    Levenshtein,
}

impl Fuzzy {
    fn summary(self, count: usize, query: &str) -> String {
        match self {
            Self::Default => format!("Found {count} autocomplete suggestions for '{query}'"),
            Self::JaroWinkler => {
                format!("Found {count} Jaro-Winkler autocomplete suggestions for '{query}'")
            }
            Self::Levenshtein => {
                format!("Found {count} Levenshtein autocomplete suggestions for '{query}'")
            }
        }
    }

    fn failure(self) -> &'static str {
        match self {
            Self::Default => "Autocomplete search failed",
            Self::JaroWinkler => "Jaro-Winkler autocomplete search failed",
            Self::Levenshtein => "Levenshtein autocomplete search failed",
        }
    }
}

async fn run_fuzzy(args: Value, ctx: &ToolContext, algorithm: Fuzzy) -> ToolResult {
    let args = Args::new(args);
    let query = args.required_str("query")?;
    let max_results = args.opt_usize("limit").unwrap_or(10);
    let state = ctx.autocomplete.read().await;
    let Some(index) = state.active.as_deref() else {
        return Ok(ToolOutput::error_text(INDEX_NOT_BUILT));
    };
    let results = match algorithm {
        Fuzzy::Levenshtein => terraphim_automata::fuzzy_autocomplete_search_levenshtein(
            index,
            &query,
            args.opt_usize("max_edit_distance").unwrap_or(2),
            Some(max_results),
        ),
        Fuzzy::Default | Fuzzy::JaroWinkler => terraphim_automata::fuzzy_autocomplete_search(
            index,
            &query,
            args.opt_f64("similarity").unwrap_or(0.6),
            Some(max_results),
        ),
    };
    match results {
        Ok(results) => {
            let mut contents = vec![Content::text(algorithm.summary(results.len(), &query))];
            contents.extend(
                results
                    .iter()
                    .map(|r| Content::text(format!("• {} (score: {:.3})", r.term, r.score))),
            );
            Ok(ToolOutput::success(contents))
        }
        Err(e) => Ok(ToolOutput::error_text(format!(
            "{}: {e}",
            algorithm.failure()
        ))),
    }
}

async fn fuzzy_autocomplete_search(args: Value, ctx: &ToolContext) -> ToolResult {
    run_fuzzy(args, ctx, Fuzzy::Default).await
}

async fn fuzzy_autocomplete_search_jaro_winkler(args: Value, ctx: &ToolContext) -> ToolResult {
    run_fuzzy(args, ctx, Fuzzy::JaroWinkler).await
}

async fn fuzzy_autocomplete_search_levenshtein(args: Value, ctx: &ToolContext) -> ToolResult {
    run_fuzzy(args, ctx, Fuzzy::Levenshtein).await
}

async fn serialize_autocomplete_index(_args: Value, ctx: &ToolContext) -> ToolResult {
    let state = ctx.autocomplete.read().await;
    let Some(index) = state.active.as_deref() else {
        return Ok(ToolOutput::error_text(INDEX_NOT_BUILT));
    };
    match terraphim_automata::serialize_autocomplete_index(index) {
        Ok(bytes) => Ok(ToolOutput::success(vec![
            Content::text(format!(
                "Successfully serialized autocomplete index to {} bytes",
                bytes.len()
            )),
            Content::text("Base64 encoded data:"),
            Content::text(base64::engine::general_purpose::STANDARD.encode(&bytes)),
        ])),
        Err(e) => Ok(ToolOutput::error_text(format!(
            "Serialize autocomplete index failed: {e}"
        ))),
    }
}

async fn deserialize_autocomplete_index(args: Value, ctx: &ToolContext) -> ToolResult {
    let base64_data = Args::new(args).required_str("base64_data")?;
    let bytes = match base64::engine::general_purpose::STANDARD.decode(&base64_data) {
        Ok(bytes) => bytes,
        Err(e) => return Ok(ToolOutput::error_text(format!("Invalid base64 data: {e}"))),
    };
    match terraphim_automata::deserialize_autocomplete_index(&bytes) {
        Ok(index) => {
            let count = index.len();
            ctx.autocomplete.write().await.active = Some(Arc::new(index));
            Ok(ToolOutput::success(vec![Content::text(format!(
                "Successfully deserialized autocomplete index with {count} terms"
            ))]))
        }
        Err(e) => Ok(ToolOutput::error_text(format!(
            "Deserialize autocomplete index failed: {e}"
        ))),
    }
}

pub(crate) fn fuzzy_autocomplete_search_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "fuzzy_autocomplete_search",
            "Fuzzy Autocomplete Search",
            "Perform fuzzy autocomplete search using Jaro-Winkler similarity (default, faster and higher quality)",
            fuzzy_schema(),
            ToolAnnotations::READ_ONLY_CLOSED,
            capability::KG_READ,
        ),
        fuzzy_autocomplete_search
    )
}

pub(crate) fn fuzzy_autocomplete_search_levenshtein_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "fuzzy_autocomplete_search_levenshtein",
            "Fuzzy Search (Levenshtein)",
            "Perform fuzzy autocomplete search using Levenshtein distance (baseline comparison algorithm)",
            json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "The text to get autocomplete suggestions for"
                    },
                    "max_edit_distance": {
                        "type": "integer",
                        "description": "Maximum Levenshtein edit distance allowed (default: 2)"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of suggestions to return (default: 10)"
                    }
                },
                "required": ["query"]
            }),
            ToolAnnotations::READ_ONLY_CLOSED,
            capability::KG_READ,
        ),
        fuzzy_autocomplete_search_levenshtein
    )
}

pub(crate) fn fuzzy_autocomplete_search_jaro_winkler_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "fuzzy_autocomplete_search_jaro_winkler",
            "Fuzzy Search (Jaro-Winkler)",
            "Perform fuzzy autocomplete search using Jaro-Winkler similarity (explicit)",
            fuzzy_schema(),
            ToolAnnotations::READ_ONLY_CLOSED,
            capability::KG_READ,
        ),
        fuzzy_autocomplete_search_jaro_winkler
    )
}

pub(crate) fn serialize_autocomplete_index_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "serialize_autocomplete_index",
            "Serialize Index",
            "Serialize the current autocomplete index to a base64-encoded string for storage/transmission",
            json!({
                "type": "object",
                "properties": {},
                "required": []
            }),
            ToolAnnotations::READ_ONLY_CLOSED,
            capability::KG_READ,
        ),
        serialize_autocomplete_index
    )
}

pub(crate) fn deserialize_autocomplete_index_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "deserialize_autocomplete_index",
            "Deserialize Index",
            "Deserialize an autocomplete index from a base64-encoded string",
            json!({
                "type": "object",
                "properties": {
                    "base64_data": { "type": "string", "description": "The base64-encoded string of the serialized index" }
                },
                "required": ["base64_data"]
            }),
            ToolAnnotations {
                read_only: false,
                destructive: false,
                idempotent: true,
                open_world: false,
            },
            capability::KG_WRITE,
        ),
        deserialize_autocomplete_index
    )
}
