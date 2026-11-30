//! Knowledge-graph analysis over `terraphim_lsp_core::KgEngine` (`pure`).
//!
//! `kg_analyse` finds the KG terms in a text with the same engine the LSP
//! server and terraphim-editor use, so a host's tool call and an editor's
//! diagnostics agree on every match and range.

use serde_json::{Value, json};
use terraphim_lsp_core::KgEngine;

use crate::args::Args;
use crate::registry::{BuiltinTool, ToolContext, builtin};
use crate::result::{Content, ToolError, ToolOutput, ToolResult};
use crate::spec::{ToolAnnotations, ToolSpec, capability};

/// Name of the KG analysis tool.
pub(crate) const KG_ANALYSE: &str = "kg_analyse";

/// A native build may load a role's thesaurus from a file or URL.
#[cfg(feature = "native")]
const ANNOTATIONS: ToolAnnotations = ToolAnnotations::READ_ONLY_OPEN;
/// A pure build reads only the thesaurus passed in.
#[cfg(not(feature = "native"))]
const ANNOTATIONS: ToolAnnotations = ToolAnnotations::READ_ONLY_CLOSED;

/// Build the engine from `thesaurus_json`, or from a role's thesaurus when
/// the build has the `native` feature.
async fn engine_for(
    args: &Args,
    ctx: &ToolContext,
) -> Result<Result<KgEngine, ToolOutput>, ToolError> {
    let thesaurus_json = args.opt_str("thesaurus_json");
    let role = args.opt_str("role");
    if thesaurus_json.is_some() && role.is_some() {
        return Err(ToolError::InvalidParams(
            "Pass either 'thesaurus_json' or 'role', not both".to_owned(),
        ));
    }
    if let Some(json) = thesaurus_json {
        return Ok(KgEngine::from_json(&json)
            .map_err(|e| ToolOutput::error_text(format!("KG analysis failed: {e}"))));
    }
    role_engine(role, ctx).await
}

#[cfg(feature = "native")]
async fn role_engine(
    role: Option<String>,
    ctx: &ToolContext,
) -> Result<Result<KgEngine, ToolOutput>, ToolError> {
    let role_name = ctx.role_or_selected(role).await?;
    let mut service = ctx.terraphim_service().await?;
    Ok(match service.ensure_thesaurus_loaded(&role_name).await {
        Ok(thesaurus) if thesaurus.is_empty() => Err(ToolOutput::error_text(format!(
            "No thesaurus data available for role '{role_name}'"
        ))),
        Ok(thesaurus) => KgEngine::new(&thesaurus)
            .map_err(|e| ToolOutput::error_text(format!("KG analysis failed: {e}"))),
        Err(e) => Err(ToolOutput::error_text(format!(
            "Failed to load thesaurus for role '{role_name}': {e}"
        ))),
    })
}

#[cfg(not(feature = "native"))]
async fn role_engine(
    _role: Option<String>,
    _ctx: &ToolContext,
) -> Result<Result<KgEngine, ToolOutput>, ToolError> {
    Err(ToolError::InvalidParams(
        "Missing 'thesaurus_json' parameter (role thesauri need the native feature)".to_owned(),
    ))
}

async fn kg_analyse(args: Value, ctx: &ToolContext) -> ToolResult {
    let args = Args::new(args);
    let text = args.required_str("text")?;
    let engine = match engine_for(&args, ctx).await? {
        Ok(engine) => engine,
        Err(output) => return Ok(output),
    };
    let analysis = engine.analyse(&text);
    let summary = format!("Found {} KG terms in text", analysis.matches.len());
    let body = serde_json::to_string(&analysis)
        .map_err(|e| ToolError::Internal(format!("KG analysis could not be serialised: {e}")))?;
    Ok(ToolOutput::success(vec![
        Content::text(summary),
        Content::text(body),
    ]))
}

pub(crate) fn kg_analyse_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            KG_ANALYSE,
            "KG Analyse",
            "Find the knowledge-graph terms in a text with terraphim_lsp_core's KgEngine. \
             The second content item is the analysis as JSON: each match has the concept id, \
             nterm, matched text and a range with byte and UTF-16 offsets. A trailing \
             terraphim-alternatives block is excluded. The thesaurus is the JSON in \
             'thesaurus_json', or else the thesaurus of 'role' (default: the selected role; \
             native builds only).",
            json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "The text to analyse" },
                    "thesaurus_json": { "type": "string", "description": "A serialised thesaurus ({\"name\": ..., \"data\": {...}})" },
                    "role": { "type": "string", "description": "Role whose thesaurus to use when 'thesaurus_json' is absent (native builds)" }
                },
                "required": ["text"]
            }),
            ANNOTATIONS,
            capability::KG_READ,
        ),
        kg_analyse
    )
}
