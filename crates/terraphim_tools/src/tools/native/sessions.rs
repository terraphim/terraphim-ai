//! `sessions_search` over `terraphim_sessions` (`native`).
//!
//! Imports AI coding sessions with `terraphim_sessions`' connectors and
//! ranks them against a query with its BM25 session search.

use std::path::PathBuf;

use serde_json::{Value, json};
use terraphim_sessions::{ConnectorRegistry, ImportOptions, Session, SessionConnector};

use crate::args::Args;
use crate::registry::{BuiltinTool, ToolContext, builtin};
use crate::result::{Content, ToolOutput, ToolResult};
use crate::spec::{ToolAnnotations, ToolSpec, capability};

/// Name of the session search tool.
pub(crate) const SESSIONS_SEARCH: &str = "sessions_search";

/// Results returned when a call gives no `limit`.
const DEFAULT_LIMIT: usize = 10;

impl ToolContext {
    /// Read sessions for `sessions_search` from this directory instead of
    /// each connector's default location (for Claude Code,
    /// `~/.claude/projects`).
    pub fn with_sessions_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.native.sessions_path = Some(path.into());
        self
    }
}

/// Import the sessions of one connector, or `None` when it has nothing to
/// read (no override path and its default location is absent).
async fn import(
    connector: &dyn SessionConnector,
    path: Option<&PathBuf>,
) -> Option<Result<Vec<Session>, String>> {
    let options = match path {
        Some(path) => ImportOptions::new().with_path(path.clone()),
        None if connector.detect().is_available() => ImportOptions::new(),
        None => return None,
    };
    Some(
        connector
            .import(&options)
            .await
            .map_err(|e| format!("{e:#}")),
    )
}

async fn sessions_search(args: Value, ctx: &ToolContext) -> ToolResult {
    let args = Args::new(args);
    let query = args.required_str("query")?;
    let source = args.opt_str("source");
    let limit = args.opt_usize("limit").unwrap_or(DEFAULT_LIMIT);
    let path = ctx.native.sessions_path.as_ref();

    let registry = ConnectorRegistry::new();
    let mut sessions = Vec::new();
    match &source {
        Some(source) => {
            let Some(connector) = registry.get(source) else {
                let known: Vec<&str> = registry
                    .connectors()
                    .iter()
                    .map(|c| c.source_id())
                    .collect();
                return Ok(ToolOutput::error_text(format!(
                    "Unknown session source '{source}'. Known sources: {}",
                    known.join(", ")
                )));
            };
            match import(connector, path).await {
                Some(Ok(found)) => sessions = found,
                Some(Err(e)) => {
                    return Ok(ToolOutput::error_text(format!(
                        "Failed to import sessions from '{source}': {e}"
                    )));
                }
                None => {}
            }
        }
        None => {
            for connector in registry.connectors() {
                match import(connector.as_ref(), path).await {
                    Some(Ok(found)) => sessions.extend(found),
                    Some(Err(e)) => tracing::warn!(
                        source = connector.source_id(),
                        "sessions_search skipped a source: {e}"
                    ),
                    None => {}
                }
            }
        }
    }

    // With terraphim_sessions' default features two connectors
    // (`claude-code-native` and `claude-code`) read Claude Code's JSONL files. They
    // record different paths but the same external id (Claude's session
    // UUID), so a session imported twice is kept once, from the first
    // connector, the native one.
    let mut seen = std::collections::HashSet::new();
    sessions.retain(|session| {
        let key = if session.external_id.is_empty() {
            session.source_path.to_string_lossy().into_owned()
        } else {
            session.external_id.clone()
        };
        seen.insert(key)
    });

    // `search_sessions` keeps every session when none scores above zero;
    // a session with no BM25 relevance is not a match, so it is dropped.
    let mut ranked = terraphim_sessions::search_sessions(&sessions, &query);
    ranked.retain(|scored| scored.score() > 0.0);
    ranked.truncate(limit);
    let summary = format!(
        "Found {} sessions matching '{}' among {} sessions",
        ranked.len(),
        query,
        sessions.len()
    );
    let listing: Vec<Value> = ranked
        .iter()
        .enumerate()
        .map(|(index, scored)| {
            let session = scored.value();
            json!({
                "rank": index + 1,
                "score": scored.score(),
                "id": session.id,
                "source": session.source,
                "title": session.title,
                "path": session.source_path.to_string_lossy(),
                "started_at": session.started_at.map(|t| t.to_string()),
                "message_count": session.message_count(),
                "summary": session.summary(),
            })
        })
        .collect();
    Ok(ToolOutput::success(vec![
        Content::text(summary),
        Content::text(Value::Array(listing).to_string()),
    ]))
}

pub(crate) fn sessions_search_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            SESSIONS_SEARCH,
            "Sessions Search",
            "Search AI coding session history (Claude Code and the other terraphim_sessions \
             connectors) and rank sessions by BM25 relevance to the query; sessions with \
             no relevance are left out. The second content item lists the ranked \
             sessions as JSON.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words to search session titles and messages for" },
                    "source": { "type": "string", "description": "Only search this connector's sessions (for example 'claude-code-native')" },
                    "limit": { "type": "integer", "description": "Maximum number of sessions to return (default: 10)" }
                },
                "required": ["query"]
            }),
            ToolAnnotations::READ_ONLY_OPEN,
            capability::SESSIONS_READ,
        ),
        sessions_search
    )
}
