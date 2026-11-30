//! MCP tool-catalogue search over `terraphim_mcp_search` (`pure`).
//!
//! `mcp_tool_search` finds the tools of a catalogue whose name, description
//! or tags contain a query keyword, with `terraphim_mcp_search`'s
//! Aho-Corasick matcher. The catalogue is the `tools` argument, or else the
//! one the host attached with [`ToolContext::with_tool_catalogue`].

use serde::Deserialize;
use serde_json::{Value, json};
use terraphim_types::McpToolEntry;

use crate::args::Args;
use crate::registry::{BuiltinTool, ToolContext, ToolRegistry, builtin};
use crate::result::{Content, ToolError, ToolOutput, ToolResult};
use crate::spec::{ToolAnnotations, ToolSpec, capability};

/// Name of the catalogue search tool.
pub(crate) const MCP_TOOL_SEARCH: &str = "mcp_tool_search";

/// One catalogue entry as a caller passes it in `tools`.
#[derive(Deserialize)]
struct EntryArg {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    server_name: String,
    #[serde(default)]
    tags: Vec<String>,
}

impl From<EntryArg> for McpToolEntry {
    fn from(entry: EntryArg) -> Self {
        catalogue_entry(entry.name, entry.description, entry.server_name, entry.tags)
    }
}

/// An entry without a discovery time. `McpToolEntry::new` stamps the current
/// time, which panics on wasm32-unknown-unknown, so entries are built here.
fn catalogue_entry(
    name: String,
    description: String,
    server_name: String,
    tags: Vec<String>,
) -> McpToolEntry {
    McpToolEntry {
        name,
        description,
        server_name,
        input_schema: None,
        tags,
        discovered_at: String::new(),
    }
}

impl ToolContext {
    /// Attach the tool catalogue `mcp_tool_search` searches when a call
    /// passes no `tools` (for example [`ToolRegistry::catalogue`], or the
    /// tools an MCP aggregator discovered on its servers).
    pub fn with_tool_catalogue(
        mut self,
        catalogue: impl IntoIterator<Item = McpToolEntry>,
    ) -> Self {
        self.catalogue = std::sync::Arc::new(catalogue.into_iter().collect());
        self
    }

    /// The attached tool catalogue; empty when none is attached.
    pub fn tool_catalogue(&self) -> &[McpToolEntry] {
        &self.catalogue
    }
}

impl ToolRegistry {
    /// This registry's tools as catalogue entries for `mcp_tool_search`,
    /// served by `server_name`. Each entry is tagged with the tool's
    /// required capability and carries its input schema.
    pub fn catalogue(&self, server_name: &str) -> Vec<McpToolEntry> {
        self.list()
            .into_iter()
            .map(|spec| {
                let mut entry = catalogue_entry(
                    spec.name.clone(),
                    spec.description.clone(),
                    server_name.to_owned(),
                    vec![spec.required_capability.clone()],
                );
                entry.input_schema = Some(spec.input_schema_json().clone());
                entry
            })
            .collect()
    }
}

async fn mcp_tool_search(args: Value, ctx: &ToolContext) -> ToolResult {
    let args = Args::new(args);
    let query = args.required_str("query")?;
    let supplied: Option<Vec<McpToolEntry>> = match args.get("tools") {
        None | Some(Value::Null) => None,
        Some(tools) => Some(
            Vec::<EntryArg>::deserialize(tools)
                .map_err(|e| ToolError::InvalidParams(format!("Invalid 'tools' parameter: {e}")))?
                .into_iter()
                .map(McpToolEntry::from)
                .collect(),
        ),
    };
    let catalogue = match &supplied {
        Some(tools) => tools.as_slice(),
        None => ctx.tool_catalogue(),
    };
    if catalogue.is_empty() {
        return Ok(ToolOutput::error_text(
            "No tool catalogue: pass 'tools' or attach one with ToolContext::with_tool_catalogue",
        ));
    }
    let mut hits = terraphim_mcp_search::mcp_search_tools(&query, catalogue);
    if let Some(limit) = args.opt_usize("limit") {
        hits.truncate(limit);
    }
    let summary = format!(
        "Found {} of {} catalogue tools matching '{}'",
        hits.len(),
        catalogue.len(),
        query
    );
    let listing: Vec<Value> = hits
        .iter()
        .map(|hit| {
            json!({
                "name": hit.name,
                "server_name": hit.server_name,
                "description": hit.description,
                "tags": hit.tags,
            })
        })
        .collect();
    Ok(ToolOutput::success(vec![
        Content::text(summary),
        Content::text(Value::Array(listing).to_string()),
    ]))
}

pub(crate) fn mcp_tool_search_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            MCP_TOOL_SEARCH,
            "MCP Tool Search",
            "Search an MCP tool catalogue with terraphim_mcp_search: a tool matches when its \
             name, description or tags contain a query keyword (keywords shorter than two \
             characters are ignored). Matches keep catalogue order. The second content item \
             lists them as JSON. The catalogue is 'tools', or else the host's catalogue.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Keywords to look for" },
                    "tools": {
                        "type": "array",
                        "description": "Catalogue to search instead of the host's",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string" },
                                "description": { "type": "string" },
                                "server_name": { "type": "string" },
                                "tags": { "type": "array", "items": { "type": "string" } }
                            },
                            "required": ["name"]
                        }
                    },
                    "limit": { "type": "integer", "description": "Maximum number of matches to return" }
                },
                "required": ["query"]
            }),
            ToolAnnotations::READ_ONLY_CLOSED,
            capability::TOOLS_SEARCH,
        ),
        mcp_tool_search
    )
}
