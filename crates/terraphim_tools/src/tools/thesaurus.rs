//! Thesaurus and Logseq JSON tools that need no file system (`pure`).
//!
//! Ported from terraphim-clients `crates/terraphim_mcp_server/src/lib.rs`
//! (`json_decode`, `load_thesaurus_from_json`).

use serde_json::{Value, json};
use terraphim_types::Thesaurus;

use crate::args::Args;
use crate::registry::{BuiltinTool, ToolContext, builtin};
use crate::result::{Content, ToolOutput, ToolResult};
use crate::spec::{ToolAnnotations, ToolSpec, capability};

/// The summary-free part of a thesaurus listing: up to ten `term -> concept`
/// lines and a remainder count. Shared with `load_thesaurus` (native).
pub(crate) fn thesaurus_preview(thesaurus: &Thesaurus) -> Vec<Content> {
    let mut contents = Vec::new();
    let preview_terms: Vec<_> = thesaurus.keys().take(10).collect();
    if preview_terms.is_empty() {
        return contents;
    }
    contents.push(Content::text("Preview of terms:"));
    for term in preview_terms {
        if let Some(normalized) = thesaurus.get(term) {
            contents.push(Content::text(format!("• {} -> {}", term, normalized.value)));
        }
    }
    if thesaurus.len() > 10 {
        contents.push(Content::text(format!(
            "... and {} more terms",
            thesaurus.len() - 10
        )));
    }
    contents
}

async fn json_decode(args: Value, _ctx: &ToolContext) -> ToolResult {
    let jsonlines = Args::new(args).required_str("jsonlines")?;
    match terraphim_automata::builder::json_decode(&jsonlines) {
        Ok(messages) => {
            let mut contents = vec![Content::text(format!(
                "Successfully parsed {} Logseq messages",
                messages.len()
            ))];
            contents.extend(messages.iter().enumerate().map(|(idx, message)| {
                Content::text(format!("Message {}: {:?}", idx + 1, message))
            }));
            Ok(ToolOutput::success(contents))
        }
        Err(e) => Ok(ToolOutput::error_text(format!("JSON decode failed: {e}"))),
    }
}

async fn load_thesaurus_from_json(args: Value, _ctx: &ToolContext) -> ToolResult {
    let json_str = Args::new(args).required_str("json_str")?;
    match terraphim_automata::load_thesaurus_from_json(&json_str) {
        Ok(thesaurus) => {
            let mut contents = vec![Content::text(format!(
                "Successfully loaded thesaurus from JSON with {} terms",
                thesaurus.len()
            ))];
            contents.extend(thesaurus_preview(&thesaurus));
            Ok(ToolOutput::success(contents))
        }
        Err(e) => Ok(ToolOutput::error_text(format!(
            "Load thesaurus from JSON failed: {e}"
        ))),
    }
}

pub(crate) fn json_decode_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "json_decode",
            "JSON Decode",
            "Parse Logseq JSON output using terraphim_automata",
            json!({
                "type": "object",
                "properties": {
                    "jsonlines": { "type": "string", "description": "The JSON lines string to decode" }
                },
                "required": ["jsonlines"]
            }),
            ToolAnnotations::READ_ONLY_CLOSED,
            capability::KG_READ,
        ),
        json_decode
    )
}

pub(crate) fn load_thesaurus_from_json_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "load_thesaurus_from_json",
            "Load Thesaurus from JSON",
            "Load thesaurus from a JSON string",
            json!({
                "type": "object",
                "properties": {
                    "json_str": { "type": "string", "description": "The JSON string to load thesaurus from" }
                },
                "required": ["json_str"]
            }),
            ToolAnnotations::READ_ONLY_CLOSED,
            capability::KG_READ,
        ),
        load_thesaurus_from_json
    )
}
