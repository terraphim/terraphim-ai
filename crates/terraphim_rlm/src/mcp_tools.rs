//! MCP (Model Context Protocol) tools for RLM operations.
//!
//! This module provides 8 specialized MCP tools:
//! - `rlm_code`: Execute Python code in isolated VM
//! - `rlm_bash`: Execute bash commands in isolated VM
//! - `rlm_query`: Query LLM recursively
//! - `rlm_context`: Get/set context variables
//! - `rlm_snapshot`: Create/restore snapshots
//! - `rlm_status`: Get session status
//! - `mcp_search_tools`: Search a caller-supplied corpus of MCP tools by
//!   free-text query (powered by `terraphim_mcp_search::mcp_search_tools`)
//! - `mcp_search_skills`: Search a caller-supplied corpus of skill entries
//!   by free-text query (powered by `terraphim_mcp_search::mcp_search_skills`)
//!
//! ## Tool Search Tool compatibility (SEP-1821)
//!
//! `mcp_search_tools` and `mcp_search_skills` are the canonical
//! implementations of MCP's dynamic-tool-discovery pattern (SEP-1821 in the
//! Model Context Protocol spec). The MCP server SHOULD advertise this
//! capability via `ServerCapabilities.tools.listChanged = true` and accept
//! the `query` parameter on `tools/list` for clients that want native
//! integration. Today the implementation exposes the search via discrete
//! tools (more portable across the current MCP client ecosystem); the
//! capability advertisement is left for a follow-up when the MCP edge
//! (`terraphim_mcp`) supports SEP-1821.
//!
//! ## Protocol
//!
//! The tools are protocol-free [`terraphim_tools::Tool`]s: this module holds
//! no MCP wire types. [`RlmMcpService::registry`] puts them in a
//! [`ToolRegistry`], which `terraphim_mcp::server::McpServer` serves over
//! stdio or streamable HTTP; the `terraphim_rlm mcp` subcommand (feature
//! `mcp-server`) does exactly that. A [`ToolError`] reaches the client as the
//! JSON-RPC error the rmcp 0.9 server returned for the same failure
//! (`InvalidParams` as -32602, `Internal` as -32603); an unknown tool name is
//! [`ToolError::NotFound`] (-32601).

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use terraphim_mcp_search::{SkillEntry, mcp_search_skills, mcp_search_tools};
use terraphim_tools::{
    Content, Tool, ToolAnnotations, ToolContext, ToolError, ToolOutput, ToolRegistry, ToolResult,
    ToolSpec, capability,
};
use terraphim_types::McpToolEntry;
use tokio::sync::RwLock;

use crate::rlm::TerraphimRlm;
use crate::types::SessionId;

// Note: McpError is in crate::error but we use RlmError.to_mcp_error()

/// Response payload for the `mcp_search_tools` MCP tool.
///
/// Returned as pretty-printed JSON inside a `ToolOutput::success`.
/// `query` echoes the input for client-side correlation; `count` is
/// pre-computed so the caller doesn't have to re-walk `tools`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSearchToolsResponse {
    /// The original query string (echoed back).
    pub query: String,
    /// Number of matching tools returned.
    pub count: usize,
    /// The matching tool entries, in original (Aho-Corasick) order.
    pub tools: Vec<McpToolEntry>,
}

/// Response payload for the `mcp_search_skills` MCP tool.
///
/// Parallel to [`McpSearchToolsResponse`] but for Terraphim skills. Same
/// serialisation pattern: pretty-printed JSON inside a single text content
/// block.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSearchSkillsResponse {
    /// The original query string (echoed back).
    pub query: String,
    /// Number of matching skills returned.
    pub count: usize,
    /// The matching skill entries, in original (Aho-Corasick) order.
    pub skills: Vec<SkillEntry>,
}

/// RLM MCP service providing specialized tools for code execution.
#[derive(Clone)]
pub struct RlmMcpService {
    /// Reference to the RLM instance.
    rlm: Arc<RwLock<Option<TerraphimRlm>>>,
    /// Current session ID for tool operations.
    current_session: Arc<RwLock<Option<SessionId>>>,
}

impl RlmMcpService {
    /// Create a new RLM MCP service.
    pub fn new() -> Self {
        Self {
            rlm: Arc::new(RwLock::new(None)),
            current_session: Arc::new(RwLock::new(None)),
        }
    }

    /// Initialize the service with an RLM instance.
    pub async fn initialize(&self, rlm: TerraphimRlm) {
        let mut guard = self.rlm.write().await;
        *guard = Some(rlm);
    }

    /// Set the current session for operations.
    pub async fn set_session(&self, session_id: SessionId) {
        let mut guard = self.current_session.write().await;
        *guard = Some(session_id);
    }

    /// The specs of the RLM tools, in `tools/list` order.
    pub fn get_tools() -> Vec<ToolSpec> {
        RlmToolKind::ALL.iter().map(|kind| kind.spec()).collect()
    }

    /// A registry holding the RLM tools, in `tools/list` order. Every tool
    /// shares this service's RLM instance and current session.
    ///
    /// The `rlm_*` tools need [`capability::RLM_EXECUTE`] and the search
    /// tools [`capability::TOOLS_SEARCH`]; a new [`ToolContext`] grants both.
    pub fn registry(&self) -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        for &kind in RlmToolKind::ALL {
            registry
                .register(RlmTool {
                    spec: kind.spec(),
                    kind,
                    service: self.clone(),
                })
                .expect("RLM tool names are unique");
        }
        registry
    }

    /// Call a tool by name, without a registry and so without capability
    /// checks. `None` arguments are reported as missing, as an MCP call
    /// without `arguments` was by the rmcp 0.9 server.
    pub async fn call_tool(&self, name: &str, arguments: Option<Map<String, Value>>) -> ToolResult {
        let kind =
            RlmToolKind::from_name(name).ok_or_else(|| ToolError::NotFound(name.to_owned()))?;
        self.dispatch(kind, arguments).await
    }

    async fn dispatch(
        &self,
        kind: RlmToolKind,
        arguments: Option<Map<String, Value>>,
    ) -> ToolResult {
        match kind {
            RlmToolKind::Code => self.handle_rlm_code(arguments).await,
            RlmToolKind::Bash => self.handle_rlm_bash(arguments).await,
            RlmToolKind::Query => self.handle_rlm_query(arguments).await,
            RlmToolKind::Context => self.handle_rlm_context(arguments).await,
            RlmToolKind::Snapshot => self.handle_rlm_snapshot(arguments).await,
            RlmToolKind::Status => self.handle_rlm_status(arguments).await,
            RlmToolKind::SearchTools => self.handle_mcp_search_tools(arguments),
            RlmToolKind::SearchSkills => self.handle_mcp_search_skills(arguments),
        }
    }

    // Tool definitions

    fn rlm_code_tool() -> ToolSpec {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": "Python code to execute in the isolated VM"
                },
                "session_id": {
                    "type": "string",
                    "description": "Optional session ID (uses current session if not provided)"
                },
                "timeout_ms": {
                    "type": "integer",
                    "description": "Optional execution timeout in milliseconds"
                }
            },
            "required": ["code"]
        });

        ToolSpec::new(
            "rlm_code",
            "Execute Python Code",
            "Execute Python code in an isolated Firecracker VM. \
                Returns stdout, stderr, and exit status.",
            schema,
            EXECUTES,
            capability::RLM_EXECUTE,
        )
    }

    fn rlm_bash_tool() -> ToolSpec {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "Bash command to execute in the isolated VM"
                },
                "session_id": {
                    "type": "string",
                    "description": "Optional session ID (uses current session if not provided)"
                },
                "timeout_ms": {
                    "type": "integer",
                    "description": "Optional execution timeout in milliseconds"
                },
                "working_dir": {
                    "type": "string",
                    "description": "Optional working directory relative to session root"
                }
            },
            "required": ["command"]
        });

        ToolSpec::new(
            "rlm_bash",
            "Execute Bash Command",
            "Execute a bash command in an isolated Firecracker VM. \
                Commands are validated against the knowledge graph before execution.",
            schema,
            EXECUTES,
            capability::RLM_EXECUTE,
        )
    }

    fn rlm_query_tool() -> ToolSpec {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "prompt": {
                    "type": "string",
                    "description": "The prompt/query to send to the LLM"
                },
                "session_id": {
                    "type": "string",
                    "description": "Optional session ID (uses current session if not provided)"
                },
                "model": {
                    "type": "string",
                    "description": "Optional model override for this query"
                },
                "temperature": {
                    "type": "number",
                    "description": "Optional temperature override (0.0-2.0)"
                },
                "max_tokens": {
                    "type": "integer",
                    "description": "Optional max tokens override"
                }
            },
            "required": ["prompt"]
        });

        ToolSpec::new(
            "rlm_query",
            "Query LLM",
            "Query the LLM recursively from within an RLM session. \
                Consumes from the session's token budget.",
            schema,
            QUERIES,
            capability::RLM_EXECUTE,
        )
    }

    fn rlm_context_tool() -> ToolSpec {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["get", "set", "list", "delete"],
                    "description": "The action to perform on context variables"
                },
                "session_id": {
                    "type": "string",
                    "description": "Optional session ID (uses current session if not provided)"
                },
                "key": {
                    "type": "string",
                    "description": "Variable key (required for get, set, delete)"
                },
                "value": {
                    "type": "string",
                    "description": "Variable value (required for set)"
                }
            },
            "required": ["action"]
        });

        ToolSpec::new(
            "rlm_context",
            "Manage Context Variables",
            "Manage context variables within an RLM session. \
                Variables persist across executions within the same session.",
            schema,
            EXECUTES,
            capability::RLM_EXECUTE,
        )
    }

    fn rlm_snapshot_tool() -> ToolSpec {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["create", "restore", "list", "delete"],
                    "description": "The snapshot action to perform"
                },
                "session_id": {
                    "type": "string",
                    "description": "Optional session ID (uses current session if not provided)"
                },
                "snapshot_name": {
                    "type": "string",
                    "description": "Name for the snapshot (required for create, restore, delete)"
                }
            },
            "required": ["action"]
        });

        ToolSpec::new(
            "rlm_snapshot",
            "Manage VM Snapshots",
            "Manage VM snapshots for rollback support. \
                Create checkpoints and restore to previous states.",
            schema,
            EXECUTES,
            capability::RLM_EXECUTE,
        )
    }

    fn rlm_status_tool() -> ToolSpec {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "Optional session ID (uses current session if not provided)"
                },
                "include_history": {
                    "type": "boolean",
                    "description": "Whether to include command history in the response"
                }
            },
            "required": []
        });

        ToolSpec::new(
            "rlm_status",
            "Get Session Status",
            "Get the status of an RLM session including budget usage, \
                VM state, and optionally command history.",
            schema,
            ToolAnnotations::READ_ONLY_OPEN,
            capability::RLM_EXECUTE,
        )
    }

    /// MCP tool definition for `mcp_search_tools`.
    ///
    /// Takes a free-text query and an inline array of tool entries to search
    /// across. Returns matching entries as JSON. The caller decides which
    /// corpus to feed; this service is stateless about tools.
    fn mcp_search_tools_tool() -> ToolSpec {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Free-text search query (whitespace-split into keywords)"
                },
                "tools": {
                    "type": "array",
                    "description": "Array of MCP tool entries to search across. \
                                    Each entry must have at least 'name' and 'description'; \
                                    'server_name' and 'tags' are optional.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": { "type": "string" },
                            "description": { "type": "string" },
                            "server_name": { "type": "string" },
                            "tags": { "type": "array", "items": { "type": "string" } },
                            "input_schema": { "type": "object" }
                        },
                        "required": ["name", "description"]
                    }
                }
            },
            "required": ["query", "tools"]
        });

        ToolSpec::new(
            "mcp_search_tools",
            "Search MCP Tools",
            "Search a caller-supplied corpus of MCP tool entries for \
                those matching the query. Uses Aho-Corasick pattern matching \
                over name + description + tags. NFR: < 70ms for 100 tools.",
            schema,
            ToolAnnotations::READ_ONLY_CLOSED,
            capability::TOOLS_SEARCH,
        )
    }

    /// MCP tool definition for `mcp_search_skills`.
    ///
    /// Parallel to `mcp_search_tools` but for Terraphim skills. Takes a
    /// free-text query and an inline array of skill entries to search
    /// across. Returns matching entries as JSON. Same stateless contract:
    /// the caller decides which corpus to feed; this service does not
    /// maintain its own skill registry.
    ///
    /// `SkillEntry` is a discovery projection (name + description + version
    /// + author + tags) — `inputs` and `steps` are intentionally NOT part
    ///   of the search index because they're workflow-shape, not
    ///   discoverability-shape.
    fn mcp_search_skills_tool() -> ToolSpec {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Free-text search query (whitespace-split into keywords)"
                },
                "skills": {
                    "type": "array",
                    "description": "Array of skill entries to search across. \
                                    Each entry must have at least 'name' and 'description'; \
                                    'version', 'author', and 'tags' are optional.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": { "type": "string" },
                            "description": { "type": "string" },
                            "version": { "type": "string" },
                            "author": { "type": "string" },
                            "tags": { "type": "array", "items": { "type": "string" } }
                        },
                        "required": ["name", "description"]
                    }
                }
            },
            "required": ["query", "skills"]
        });

        ToolSpec::new(
            "mcp_search_skills",
            "Search Skills",
            "Search a caller-supplied corpus of Terraphim skill entries for \
                those matching the query. Uses Aho-Corasick pattern matching \
                over name + description + tags. NFR: < 70ms for 100 skills.",
            schema,
            ToolAnnotations::READ_ONLY_CLOSED,
            capability::TOOLS_SEARCH,
        )
    }

    // Tool handlers

    async fn handle_rlm_code(
        &self,
        arguments: Option<Map<String, serde_json::Value>>,
    ) -> ToolResult {
        let args = arguments
            .ok_or_else(|| ToolError::InvalidParams("Missing arguments for rlm_code".into()))?;

        let code = args
            .get("code")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'code' parameter".into()))?;

        let session_id = self.resolve_session_id(&args).await?;
        // timeout_ms is available for future use when execution context supports it
        let _timeout_ms = args.get("timeout_ms").and_then(|v| v.as_u64());

        let rlm_guard = self.rlm.read().await;
        let rlm = rlm_guard
            .as_ref()
            .ok_or_else(|| ToolError::Internal("RLM not initialized".into()))?;

        match rlm.execute_code(&session_id, code).await {
            Ok(result) => {
                let response = RlmCodeResponse {
                    stdout: result.stdout.clone(),
                    stderr: result.stderr.clone(),
                    exit_code: result.exit_code,
                    execution_time_ms: result.execution_time_ms,
                    success: result.is_success(),
                };
                Ok(ToolOutput::success(vec![Content::text(
                    serde_json::to_string_pretty(&response).unwrap(),
                )]))
            }
            Err(e) => {
                let mcp_error = e.to_mcp_error();
                Ok(ToolOutput::error(vec![Content::text(
                    serde_json::to_string_pretty(&mcp_error).unwrap(),
                )]))
            }
        }
    }

    async fn handle_rlm_bash(
        &self,
        arguments: Option<Map<String, serde_json::Value>>,
    ) -> ToolResult {
        let args = arguments
            .ok_or_else(|| ToolError::InvalidParams("Missing arguments for rlm_bash".into()))?;

        let command = args
            .get("command")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'command' parameter".into()))?;

        let session_id = self.resolve_session_id(&args).await?;
        // These are available for future use when execution context supports them
        let _timeout_ms = args.get("timeout_ms").and_then(|v| v.as_u64());
        let _working_dir = args.get("working_dir").and_then(|v| v.as_str());

        let rlm_guard = self.rlm.read().await;
        let rlm = rlm_guard
            .as_ref()
            .ok_or_else(|| ToolError::Internal("RLM not initialized".into()))?;

        match rlm.execute_command(&session_id, command).await {
            Ok(result) => {
                let response = RlmBashResponse {
                    stdout: result.stdout.clone(),
                    stderr: result.stderr.clone(),
                    exit_code: result.exit_code,
                    execution_time_ms: result.execution_time_ms,
                    success: result.is_success(),
                };
                Ok(ToolOutput::success(vec![Content::text(
                    serde_json::to_string_pretty(&response).unwrap(),
                )]))
            }
            Err(e) => {
                let mcp_error = e.to_mcp_error();
                Ok(ToolOutput::error(vec![Content::text(
                    serde_json::to_string_pretty(&mcp_error).unwrap(),
                )]))
            }
        }
    }

    async fn handle_rlm_query(
        &self,
        arguments: Option<Map<String, serde_json::Value>>,
    ) -> ToolResult {
        let args = arguments
            .ok_or_else(|| ToolError::InvalidParams("Missing arguments for rlm_query".into()))?;

        let prompt = args
            .get("prompt")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'prompt' parameter".into()))?;

        let session_id = self.resolve_session_id(&args).await?;
        // These are available for future use when query_llm supports overrides
        let _model = args.get("model").and_then(|v| v.as_str());
        let _temperature = args
            .get("temperature")
            .and_then(|v| v.as_f64())
            .map(|t| t as f32);
        let _max_tokens = args
            .get("max_tokens")
            .and_then(|v| v.as_u64())
            .map(|t| t as u32);

        let rlm_guard = self.rlm.read().await;
        let rlm = rlm_guard
            .as_ref()
            .ok_or_else(|| ToolError::Internal("RLM not initialized".into()))?;

        match rlm.query_llm(&session_id, prompt).await {
            Ok(response) => {
                let result = RlmQueryResponse {
                    response: response.response,
                    tokens_used: response.tokens_used,
                    model: response.model,
                };
                Ok(ToolOutput::success(vec![Content::text(
                    serde_json::to_string_pretty(&result).unwrap(),
                )]))
            }
            Err(e) => {
                let mcp_error = e.to_mcp_error();
                Ok(ToolOutput::error(vec![Content::text(
                    serde_json::to_string_pretty(&mcp_error).unwrap(),
                )]))
            }
        }
    }

    async fn handle_rlm_context(
        &self,
        arguments: Option<Map<String, serde_json::Value>>,
    ) -> ToolResult {
        let args = arguments
            .ok_or_else(|| ToolError::InvalidParams("Missing arguments for rlm_context".into()))?;

        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'action' parameter".into()))?;

        let session_id = self.resolve_session_id(&args).await?;

        let rlm_guard = self.rlm.read().await;
        let rlm = rlm_guard
            .as_ref()
            .ok_or_else(|| ToolError::Internal("RLM not initialized".into()))?;

        match action {
            "get" => {
                let key = args
                    .get("key")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'key' for get".into()))?;

                match rlm.get_context_variable(&session_id, key) {
                    Ok(value) => {
                        let response = RlmContextResponse {
                            action: "get".to_string(),
                            key: Some(key.to_string()),
                            value,
                            variables: None,
                        };
                        Ok(ToolOutput::success(vec![Content::text(
                            serde_json::to_string_pretty(&response).unwrap(),
                        )]))
                    }
                    Err(e) => {
                        let mcp_error = e.to_mcp_error();
                        Ok(ToolOutput::error(vec![Content::text(
                            serde_json::to_string_pretty(&mcp_error).unwrap(),
                        )]))
                    }
                }
            }
            "set" => {
                let key = args
                    .get("key")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'key' for set".into()))?;
                let value = args
                    .get("value")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'value' for set".into()))?;

                match rlm.set_context_variable(&session_id, key, value) {
                    Ok(()) => {
                        let response = RlmContextResponse {
                            action: "set".to_string(),
                            key: Some(key.to_string()),
                            value: Some(value.to_string()),
                            variables: None,
                        };
                        Ok(ToolOutput::success(vec![Content::text(
                            serde_json::to_string_pretty(&response).unwrap(),
                        )]))
                    }
                    Err(e) => {
                        let mcp_error = e.to_mcp_error();
                        Ok(ToolOutput::error(vec![Content::text(
                            serde_json::to_string_pretty(&mcp_error).unwrap(),
                        )]))
                    }
                }
            }
            "list" => match rlm.list_context_variables(&session_id).await {
                Ok(variables) => {
                    let response = RlmContextResponse {
                        action: "list".to_string(),
                        key: None,
                        value: None,
                        variables: Some(variables),
                    };
                    Ok(ToolOutput::success(vec![Content::text(
                        serde_json::to_string_pretty(&response).unwrap(),
                    )]))
                }
                Err(e) => {
                    let mcp_error = e.to_mcp_error();
                    Ok(ToolOutput::error(vec![Content::text(
                        serde_json::to_string_pretty(&mcp_error).unwrap(),
                    )]))
                }
            },
            "delete" => {
                let key = args
                    .get("key")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'key' for delete".into()))?;

                match rlm.delete_context_variable(&session_id, key).await {
                    Ok(()) => {
                        let response = RlmContextResponse {
                            action: "delete".to_string(),
                            key: Some(key.to_string()),
                            value: None,
                            variables: None,
                        };
                        Ok(ToolOutput::success(vec![Content::text(
                            serde_json::to_string_pretty(&response).unwrap(),
                        )]))
                    }
                    Err(e) => {
                        let mcp_error = e.to_mcp_error();
                        Ok(ToolOutput::error(vec![Content::text(
                            serde_json::to_string_pretty(&mcp_error).unwrap(),
                        )]))
                    }
                }
            }
            _ => Err(ToolError::InvalidParams(format!(
                "Invalid action: {}",
                action
            ))),
        }
    }

    async fn handle_rlm_snapshot(
        &self,
        arguments: Option<Map<String, serde_json::Value>>,
    ) -> ToolResult {
        let args = arguments
            .ok_or_else(|| ToolError::InvalidParams("Missing arguments for rlm_snapshot".into()))?;

        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'action' parameter".into()))?;

        let session_id = self.resolve_session_id(&args).await?;

        let rlm_guard = self.rlm.read().await;
        let rlm = rlm_guard
            .as_ref()
            .ok_or_else(|| ToolError::Internal("RLM not initialized".into()))?;

        match action {
            "create" => {
                let snapshot_name = args
                    .get("snapshot_name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        ToolError::InvalidParams("Missing 'snapshot_name' for create".into())
                    })?;

                match rlm.create_snapshot(&session_id, snapshot_name).await {
                    Ok(snapshot_id) => {
                        let response = RlmSnapshotResponse {
                            action: "create".to_string(),
                            snapshot_name: Some(snapshot_name.to_string()),
                            snapshot_id: Some(snapshot_id.name),
                            snapshots: None,
                        };
                        Ok(ToolOutput::success(vec![Content::text(
                            serde_json::to_string_pretty(&response).unwrap(),
                        )]))
                    }
                    Err(e) => {
                        let mcp_error = e.to_mcp_error();
                        Ok(ToolOutput::error(vec![Content::text(
                            serde_json::to_string_pretty(&mcp_error).unwrap(),
                        )]))
                    }
                }
            }
            "restore" => {
                let snapshot_name = args
                    .get("snapshot_name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        ToolError::InvalidParams("Missing 'snapshot_name' for restore".into())
                    })?;

                match rlm.restore_snapshot(&session_id, snapshot_name).await {
                    Ok(()) => {
                        let response = RlmSnapshotResponse {
                            action: "restore".to_string(),
                            snapshot_name: Some(snapshot_name.to_string()),
                            snapshot_id: None,
                            snapshots: None,
                        };
                        Ok(ToolOutput::success(vec![Content::text(
                            serde_json::to_string_pretty(&response).unwrap(),
                        )]))
                    }
                    Err(e) => {
                        let mcp_error = e.to_mcp_error();
                        Ok(ToolOutput::error(vec![Content::text(
                            serde_json::to_string_pretty(&mcp_error).unwrap(),
                        )]))
                    }
                }
            }
            "list" => {
                match rlm.list_snapshots(&session_id).await {
                    Ok(snapshots) => {
                        // Convert Vec<SnapshotId> to Vec<String> (names)
                        let snapshot_names: Vec<String> =
                            snapshots.iter().map(|s| s.name.clone()).collect();
                        let response = RlmSnapshotResponse {
                            action: "list".to_string(),
                            snapshot_name: None,
                            snapshot_id: None,
                            snapshots: Some(snapshot_names),
                        };
                        Ok(ToolOutput::success(vec![Content::text(
                            serde_json::to_string_pretty(&response).unwrap(),
                        )]))
                    }
                    Err(e) => {
                        let mcp_error = e.to_mcp_error();
                        Ok(ToolOutput::error(vec![Content::text(
                            serde_json::to_string_pretty(&mcp_error).unwrap(),
                        )]))
                    }
                }
            }
            "delete" => {
                let snapshot_name = args
                    .get("snapshot_name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        ToolError::InvalidParams("Missing 'snapshot_name' for delete".into())
                    })?;

                match rlm.delete_snapshot(&session_id, snapshot_name).await {
                    Ok(()) => {
                        let response = RlmSnapshotResponse {
                            action: "delete".to_string(),
                            snapshot_name: Some(snapshot_name.to_string()),
                            snapshot_id: None,
                            snapshots: None,
                        };
                        Ok(ToolOutput::success(vec![Content::text(
                            serde_json::to_string_pretty(&response).unwrap(),
                        )]))
                    }
                    Err(e) => {
                        let mcp_error = e.to_mcp_error();
                        Ok(ToolOutput::error(vec![Content::text(
                            serde_json::to_string_pretty(&mcp_error).unwrap(),
                        )]))
                    }
                }
            }
            _ => Err(ToolError::InvalidParams(format!(
                "Invalid action: {}",
                action
            ))),
        }
    }

    async fn handle_rlm_status(
        &self,
        arguments: Option<Map<String, serde_json::Value>>,
    ) -> ToolResult {
        let args = arguments.unwrap_or_default();

        let session_id = self.resolve_session_id(&args).await?;
        let include_history = args
            .get("include_history")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let rlm_guard = self.rlm.read().await;
        let rlm = rlm_guard
            .as_ref()
            .ok_or_else(|| ToolError::Internal("RLM not initialized".into()))?;

        match rlm.get_session_status(&session_id, include_history).await {
            Ok(status) => Ok(ToolOutput::success(vec![Content::text(
                serde_json::to_string_pretty(&status).unwrap(),
            )])),
            Err(e) => {
                let mcp_error = e.to_mcp_error();
                Ok(ToolOutput::error(vec![Content::text(
                    serde_json::to_string_pretty(&mcp_error).unwrap(),
                )]))
            }
        }
    }

    /// Handler for the `mcp_search_tools` MCP tool.
    ///
    /// Stateless: takes a query string and an inline `tools` array, runs
    /// `terraphim_mcp_search::mcp_search_tools`, and returns matching entries
    /// as JSON. The caller decides what corpus to feed; this service does not
    /// maintain its own registry.
    ///
    /// # Arguments
    ///
    /// The expected JSON shape is:
    /// ```json
    /// {
    ///   "query": "search",
    ///   "tools": [
    ///     {"name": "search_files", "description": "Search for files",
    ///      "server_name": "filesystem", "tags": ["fs"]}
    ///   ]
    /// }
    /// ```
    ///
    /// `tools` is parsed loosely: extra fields are ignored, missing fields
    /// default sensibly (`tags: []`, `input_schema: None`).
    fn handle_mcp_search_tools(
        &self,
        arguments: Option<Map<String, serde_json::Value>>,
    ) -> ToolResult {
        let args = arguments.ok_or_else(|| ToolError::InvalidParams("Missing arguments".into()))?;

        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'query' parameter".into()))?;

        let tools_value = args
            .get("tools")
            .ok_or_else(|| ToolError::InvalidParams("Missing 'tools' parameter".into()))?;

        let tools_array = tools_value.as_array().ok_or_else(|| {
            ToolError::InvalidParams("'tools' must be an array of tool entries".into())
        })?;

        // Deserialise loosely. We don't require the caller to send every
        // field on McpToolEntry — only name + description are mandatory.
        let tools: Vec<McpToolEntry> = tools_array
            .iter()
            .cloned()
            .map(serde_json::from_value::<McpToolEntry>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| ToolError::InvalidParams(format!("Invalid tool entry: {}", e)))?;

        let hits = mcp_search_tools(query, tools.as_slice());

        let response = McpSearchToolsResponse {
            query: query.to_string(),
            count: hits.len(),
            tools: hits,
        };

        Ok(ToolOutput::success(vec![Content::text(
            serde_json::to_string_pretty(&response).unwrap(),
        )]))
    }

    /// Handler for the `mcp_search_skills` MCP tool.
    ///
    /// Parallel to `handle_mcp_search_tools` but for Terraphim skills.
    /// Stateless: takes a query string and an inline `skills` array, runs
    /// `terraphim_mcp_search::mcp_search_skills`, and returns matching
    /// entries as JSON.
    ///
    /// # Arguments
    ///
    /// Expected JSON shape:
    /// ```json
    /// {
    ///   "query": "review",
    ///   "skills": [
    ///     {"name": "code-review", "description": "Automated review",
    ///      "version": "1.0.0", "author": "Terraphim", "tags": ["quality"]}
    ///   ]
    /// }
    /// ```
    ///
    /// `skills` is parsed loosely: only `name` + `description` are required;
    /// other fields default sensibly.
    fn handle_mcp_search_skills(
        &self,
        arguments: Option<Map<String, serde_json::Value>>,
    ) -> ToolResult {
        let args = arguments.ok_or_else(|| ToolError::InvalidParams("Missing arguments".into()))?;

        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'query' parameter".into()))?;

        let skills_value = args
            .get("skills")
            .ok_or_else(|| ToolError::InvalidParams("Missing 'skills' parameter".into()))?;

        let skills_array = skills_value.as_array().ok_or_else(|| {
            ToolError::InvalidParams("'skills' must be an array of skill entries".into())
        })?;

        let skills: Vec<SkillEntry> = skills_array
            .iter()
            .cloned()
            .map(serde_json::from_value::<SkillEntry>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| ToolError::InvalidParams(format!("Invalid skill entry: {}", e)))?;

        let hits = mcp_search_skills(query, skills.as_slice());

        let response = McpSearchSkillsResponse {
            query: query.to_string(),
            count: hits.len(),
            skills: hits,
        };

        Ok(ToolOutput::success(vec![Content::text(
            serde_json::to_string_pretty(&response).unwrap(),
        )]))
    }

    // Helper methods

    async fn resolve_session_id(
        &self,
        args: &Map<String, serde_json::Value>,
    ) -> Result<SessionId, ToolError> {
        if let Some(session_str) = args.get("session_id").and_then(|v| v.as_str()) {
            SessionId::from_string(session_str)
                .map_err(|e| ToolError::InvalidParams(format!("Invalid session_id: {}", e)))
        } else {
            let guard = self.current_session.read().await;
            guard.ok_or_else(|| {
                ToolError::InvalidParams("No session_id provided and no current session set".into())
            })
        }
    }
}

impl Default for RlmMcpService {
    fn default() -> Self {
        Self::new()
    }
}

/// Runs code or commands with side effects in the session's environment.
const EXECUTES: ToolAnnotations = ToolAnnotations {
    read_only: false,
    destructive: true,
    idempotent: false,
    open_world: true,
};

/// Queries the LLM: no destructive effect, but it spends the session's budget.
const QUERIES: ToolAnnotations = ToolAnnotations {
    read_only: false,
    destructive: false,
    idempotent: false,
    open_world: true,
};

/// The RLM tools, in `tools/list` order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RlmToolKind {
    Code,
    Bash,
    Query,
    Context,
    Snapshot,
    Status,
    SearchTools,
    SearchSkills,
}

impl RlmToolKind {
    const ALL: &'static [Self] = &[
        Self::Code,
        Self::Bash,
        Self::Query,
        Self::Context,
        Self::Snapshot,
        Self::Status,
        Self::SearchTools,
        Self::SearchSkills,
    ];

    fn spec(self) -> ToolSpec {
        match self {
            Self::Code => RlmMcpService::rlm_code_tool(),
            Self::Bash => RlmMcpService::rlm_bash_tool(),
            Self::Query => RlmMcpService::rlm_query_tool(),
            Self::Context => RlmMcpService::rlm_context_tool(),
            Self::Snapshot => RlmMcpService::rlm_snapshot_tool(),
            Self::Status => RlmMcpService::rlm_status_tool(),
            Self::SearchTools => RlmMcpService::mcp_search_tools_tool(),
            Self::SearchSkills => RlmMcpService::mcp_search_skills_tool(),
        }
    }

    /// The tool whose spec has this name.
    fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|kind| kind.spec().name == name)
    }
}

/// One RLM tool in a [`ToolRegistry`], calling into a shared
/// [`RlmMcpService`].
struct RlmTool {
    spec: ToolSpec,
    kind: RlmToolKind,
    service: RlmMcpService,
}

#[async_trait]
impl Tool for RlmTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> ToolResult {
        let arguments = match args {
            Value::Object(map) => Some(map),
            _ => None,
        };
        self.service.dispatch(self.kind, arguments).await
    }
}

// Response types

/// Response from rlm_code tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RlmCodeResponse {
    /// Standard output from the executed code.
    pub stdout: String,
    /// Standard error from the executed code.
    pub stderr: String,
    /// Process exit code (0 = success).
    pub exit_code: i32,
    /// Wall-clock execution time in milliseconds.
    pub execution_time_ms: u64,
    /// Whether the process exited with code 0.
    pub success: bool,
}

/// Response from rlm_bash tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RlmBashResponse {
    /// Standard output from the executed command.
    pub stdout: String,
    /// Standard error from the executed command.
    pub stderr: String,
    /// Process exit code (0 = success).
    pub exit_code: i32,
    /// Wall-clock execution time in milliseconds.
    pub execution_time_ms: u64,
    /// Whether the process exited with code 0.
    pub success: bool,
}

/// Response from rlm_query tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RlmQueryResponse {
    /// LLM-generated response text.
    pub response: String,
    /// Number of tokens consumed by this query.
    pub tokens_used: u64,
    /// Model identifier used for this query.
    pub model: String,
}

/// Response from rlm_context tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RlmContextResponse {
    /// Action that was performed (`"get"`, `"set"`, `"delete"`, `"list"`).
    pub action: String,
    /// Context variable key (present for `get`/`set`/`delete`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Context variable value (present for `get`/`set`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// All context variables (present for `list`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variables: Option<std::collections::HashMap<String, String>>,
}

/// Response from rlm_snapshot tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RlmSnapshotResponse {
    /// Action that was performed (`"create"`, `"restore"`, `"list"`, `"delete"`).
    pub action: String,
    /// Snapshot name (present for `create`/`restore`/`delete`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_name: Option<String>,
    /// Snapshot identifier assigned by the backend (present for `create`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    /// All snapshot names in the session (present for `list`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshots: Option<Vec<String>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MCP server capability advertisement health check (WIG-3 / issue #3087).
    ///
    /// The `tools/list` half of the acceptance criteria:
    /// [`RlmMcpService::get_tools`] returns exactly the specs an MCP server
    /// lists, and [`RlmMcpService::registry`], which a server is built from,
    /// must list the same. The protocol-version half needs a real handshake,
    /// so it lives in `tests/mcp_stdio.rs`, which runs `terraphim_rlm mcp`
    /// over real stdio and asserts the negotiated `protocolVersion`.
    ///
    /// The check fails fast on *any* drift: silent loss of a tool or a rename
    /// would break multi-agent workflows without another signal, so zero
    /// deviation is enforced.
    #[test]
    fn test_mcp_capability_advertisement_health_check() {
        // --- AC 1 & 2: tools/list is non-empty and advertises the *exact* expected tool set. ---
        let tools = RlmMcpService::get_tools();
        assert!(
            !tools.is_empty(),
            "tools/list must advertise a non-empty tool set"
        );

        let actual: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        let expected = [
            "rlm_code",
            "rlm_bash",
            "rlm_query",
            "rlm_context",
            "rlm_snapshot",
            "rlm_status",
            "mcp_search_tools",
            "mcp_search_skills",
        ];
        assert_eq!(
            actual.as_slice(),
            expected,
            "tool advertisement drift — the MCP tools/list surface must be byte-for-byte stable"
        );

        // No tool may silently go unnamed (would surface as an empty string on the wire).
        assert!(
            tools.iter().all(|t| !t.name.is_empty()),
            "advertised tools must have non-empty names"
        );

        // Tool names must be unique — a duplicate would shadow one of the handlers,
        // silently dropping a capability.
        let mut sorted = actual.clone();
        sorted.sort_unstable();
        let deduped = sorted.clone();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            deduped.len(),
            "tool names must be unique — duplicates shadow handlers"
        );

        // Every advertised tool must carry a valid JSON Schema for its input, or a
        // client cannot build a compliant call.
        for tool in &tools {
            assert_eq!(
                tool.input_schema_json()
                    .get("type")
                    .and_then(|v| v.as_str()),
                Some("object"),
                "tool `{}` input schema must declare type=object",
                tool.name
            );
            assert!(
                tool.input_schema_json()
                    .get("properties")
                    .is_some_and(Value::is_object),
                "tool `{}` input schema must declare a properties map",
                tool.name
            );
        }

        // The registry a server is built from lists the same specs, in order.
        let registry = RlmMcpService::new().registry();
        let listed = registry.list();
        let listed_names: Vec<&str> = listed.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            listed_names, actual,
            "the registry must list exactly get_tools()"
        );
        for (spec, listed) in tools.iter().zip(listed) {
            assert_eq!(spec.title, listed.title);
            assert_eq!(spec.description, listed.description);
            assert_eq!(spec.input_schema_json(), listed.input_schema_json());
            assert_eq!(spec.required_capability, listed.required_capability);
        }
    }

    /// Each tool keeps the title, description and required arguments the
    /// rmcp 0.9 `tools/list` advertised.
    #[test]
    fn test_tool_specs_match_the_rmcp_server() {
        let expected = [
            (
                "rlm_code",
                "Execute Python Code",
                "Execute Python code in an isolated Firecracker VM. Returns stdout, stderr, and exit status.",
                &["code"][..],
            ),
            (
                "rlm_bash",
                "Execute Bash Command",
                "Execute a bash command in an isolated Firecracker VM. Commands are validated against the knowledge graph before execution.",
                &["command"][..],
            ),
            (
                "rlm_query",
                "Query LLM",
                "Query the LLM recursively from within an RLM session. Consumes from the session's token budget.",
                &["prompt"][..],
            ),
            (
                "rlm_context",
                "Manage Context Variables",
                "Manage context variables within an RLM session. Variables persist across executions within the same session.",
                &["action"][..],
            ),
            (
                "rlm_snapshot",
                "Manage VM Snapshots",
                "Manage VM snapshots for rollback support. Create checkpoints and restore to previous states.",
                &["action"][..],
            ),
            (
                "rlm_status",
                "Get Session Status",
                "Get the status of an RLM session including budget usage, VM state, and optionally command history.",
                &[][..],
            ),
            (
                "mcp_search_tools",
                "Search MCP Tools",
                "Search a caller-supplied corpus of MCP tool entries for those matching the query. Uses Aho-Corasick pattern matching over name + description + tags. NFR: < 70ms for 100 tools.",
                &["query", "tools"][..],
            ),
            (
                "mcp_search_skills",
                "Search Skills",
                "Search a caller-supplied corpus of Terraphim skill entries for those matching the query. Uses Aho-Corasick pattern matching over name + description + tags. NFR: < 70ms for 100 skills.",
                &["query", "skills"][..],
            ),
        ];
        let tools = RlmMcpService::get_tools();
        assert_eq!(tools.len(), expected.len());
        for (spec, (name, title, description, required)) in tools.iter().zip(expected) {
            assert_eq!(spec.name, name);
            assert_eq!(spec.title.as_deref(), Some(title), "{name}");
            assert_eq!(spec.description, description, "{name}");
            assert_eq!(
                spec.input_schema_json().get("required"),
                Some(&serde_json::json!(required)),
                "{name}"
            );
            assert!(spec.output_schema.is_none(), "{name} has no output schema");
        }
    }

    /// The registry runs a tool under a default context, refuses it when the
    /// context lacks the tool's capability, and reports unknown names.
    #[tokio::test]
    async fn test_registry_calls_and_capabilities() {
        let registry = RlmMcpService::new().registry();
        let args = serde_json::json!({
            "query": "review",
            "skills": [{"name": "code-review", "description": "Automated code review"}],
        });

        let output = registry
            .call("mcp_search_skills", args.clone(), &ToolContext::new())
            .await
            .expect("a default context grants terraphim.tools.search");
        let response: McpSearchSkillsResponse =
            serde_json::from_str(output.texts()[0]).expect("JSON response");
        assert_eq!(response.count, 1);

        let refused = registry
            .call(
                "mcp_search_skills",
                args,
                &ToolContext::new().with_grants([capability::RLM_EXECUTE]),
            )
            .await;
        assert_eq!(
            refused,
            Err(ToolError::PermissionDenied {
                tool: "mcp_search_skills".to_owned(),
                capability: capability::TOOLS_SEARCH.to_owned(),
            })
        );

        // An rlm tool without an RLM instance is an internal error, as before.
        let uninitialised = registry
            .call(
                "rlm_status",
                serde_json::json!({"session_id": SessionId::new().to_string()}),
                &ToolContext::new(),
            )
            .await;
        assert_eq!(
            uninitialised,
            Err(ToolError::Internal("RLM not initialized".to_owned()))
        );

        let unknown = RlmMcpService::new().call_tool("rlm_nope", None).await;
        assert_eq!(unknown, Err(ToolError::NotFound("rlm_nope".to_owned())));
    }

    /// A call without arguments reports them missing, and a non-object
    /// `arguments` value through the registry counts as none.
    #[tokio::test]
    async fn test_missing_arguments() {
        let service = RlmMcpService::new();
        assert_eq!(
            service.call_tool("rlm_code", None).await,
            Err(ToolError::InvalidParams(
                "Missing arguments for rlm_code".to_owned()
            ))
        );
        assert_eq!(
            service
                .registry()
                .call("mcp_search_tools", Value::Null, &ToolContext::new())
                .await,
            Err(ToolError::InvalidParams("Missing arguments".to_owned()))
        );
    }

    #[test]
    fn test_get_tools() {
        let tools = RlmMcpService::get_tools();
        assert_eq!(tools.len(), 8);

        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"rlm_code"));
        assert!(names.contains(&"rlm_bash"));
        assert!(names.contains(&"rlm_query"));
        assert!(names.contains(&"rlm_context"));
        assert!(names.contains(&"rlm_snapshot"));
        assert!(names.contains(&"rlm_status"));
        assert!(names.contains(&"mcp_search_tools"));
        assert!(names.contains(&"mcp_search_skills"));
    }

    /// End-to-end test for the new MCP search tools. Builds a small corpus,
    /// calls each tool's handler, and asserts the deserialised response shape.
    #[tokio::test]
    async fn test_mcp_search_tools_e2e() {
        let service = RlmMcpService::new();

        let tools = vec![
            McpToolEntry::new("search_files", "Search for files", "filesystem"),
            McpToolEntry::new("read_file", "Read file contents", "filesystem"),
            McpToolEntry::new("grep_text", "Grep text with regex", "search"),
        ];

        // Invoke via the public dispatch path
        let args: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({
                "query": "file",
                "tools": tools,
            }))
            .unwrap();

        let result = service
            .call_tool("mcp_search_tools", Some(args))
            .await
            .expect("call_tool mcp_search_tools");

        // Extract the JSON body from the first text content block.
        assert!(!result.is_error(), "a search is a successful result");
        let body = result
            .content
            .first()
            .and_then(Content::as_text)
            .expect("expected text content");
        let response: McpSearchToolsResponse = serde_json::from_str(body).unwrap();
        assert_eq!(response.query, "file");
        assert_eq!(response.count, 2);
        let names: Vec<&str> = response.tools.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"search_files"));
        assert!(names.contains(&"read_file"));
    }

    #[tokio::test]
    async fn test_mcp_search_skills_e2e() {
        let service = RlmMcpService::new();

        let skills = vec![
            SkillEntry::new("code-review", "Automated code review")
                .with_tags(vec!["quality".into()]),
            SkillEntry::new("deploy", "Deploy to staging"),
        ];

        let args: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({
                "query": "review",
                "skills": skills,
            }))
            .unwrap();

        let result = service
            .call_tool("mcp_search_skills", Some(args))
            .await
            .expect("call_tool mcp_search_skills");

        assert!(!result.is_error(), "a search is a successful result");
        let body = result
            .content
            .first()
            .and_then(Content::as_text)
            .expect("expected text content");
        let response: McpSearchSkillsResponse = serde_json::from_str(body).unwrap();
        assert_eq!(response.query, "review");
        assert_eq!(response.count, 1);
        assert_eq!(response.skills[0].name, "code-review");
    }

    #[tokio::test]
    async fn test_mcp_search_tools_invalid_args() {
        let service = RlmMcpService::new();

        // Missing 'tools' parameter.
        let args: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({"query": "anything"})).unwrap();
        let result = service.call_tool("mcp_search_tools", Some(args)).await;
        assert!(
            matches!(&result, Err(ToolError::InvalidParams(m)) if m == "Missing 'tools' parameter"),
            "expected invalid params for missing 'tools' param, got {result:?}"
        );

        // 'tools' is not an array.
        let args = serde_json::from_value::<serde_json::Map<String, serde_json::Value>>(
            serde_json::json!({"query": "x", "tools": "not-an-array"}),
        )
        .unwrap();
        let result = service.call_tool("mcp_search_tools", Some(args)).await;
        assert!(
            matches!(&result, Err(ToolError::InvalidParams(m)) if m == "'tools' must be an array of tool entries"),
            "expected invalid params for non-array 'tools', got {result:?}"
        );
    }

    #[test]
    fn test_tool_schemas() {
        let tools = RlmMcpService::get_tools();

        for tool in &tools {
            // Each tool should have a valid JSON schema
            assert!(tool.input_schema_json().get("type").is_some());
            assert!(
                tool.input_schema_json()
                    .get("properties")
                    .is_some_and(Value::is_object)
            );
        }
    }
}
