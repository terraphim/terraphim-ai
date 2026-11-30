//! `rlm_*` tools: run the `terraphim_rlm` CLI and relay its JSON (`native`).
//!
//! Ported from terraphim-clients `crates/terraphim_mcp_server/src/lib.rs`
//! (`spawn_rlm_cli`, `find_terraphim_rlm_binary`). The tools spawn the binary
//! rather than linking `terraphim_rlm`, as the server did: the CLI owns the
//! execution environment and its sessions, and stays out of this crate's
//! dependency graph.

use std::path::PathBuf;
use std::process::Stdio;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::args::Args;
use crate::registry::{BuiltinTool, ToolContext, builtin};
use crate::result::{Content, ToolError, ToolOutput, ToolResult};
use crate::spec::{ToolAnnotations, ToolSpec, capability};

/// The first existing candidate, or the bare name so a spawn error names
/// the command the user expects.
///
/// Resolution is in-process rather than by running `which`, which is absent
/// from minimal images.
fn find_terraphim_rlm_binary() -> PathBuf {
    rlm_binary_candidates_from(
        std::env::var("TERRAPHIM_RLM_BIN").ok(),
        std::env::var("HOME").ok(),
        std::env::var("PATH").ok(),
    )
    .into_iter()
    .find(|candidate| candidate.is_file())
    .unwrap_or_else(|| PathBuf::from("terraphim_rlm"))
}

/// Candidate locations in priority order, given the environment explicitly so
/// tests need not mutate process state.
fn rlm_binary_candidates_from(
    explicit: Option<String>,
    home: Option<String>,
    path: Option<String>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(explicit) = explicit.filter(|e| !e.is_empty()) {
        candidates.push(PathBuf::from(explicit));
    }
    if let Some(home) = home.filter(|h| !h.is_empty()) {
        candidates.push(PathBuf::from(&home).join(".cargo/bin/terraphim_rlm"));
        candidates.push(PathBuf::from(&home).join(".local/bin/terraphim_rlm"));
    }
    if let Some(path) = path {
        candidates.extend(
            path.split(':')
                .filter(|d| !d.is_empty())
                .map(|dir| PathBuf::from(dir).join("terraphim_rlm")),
        );
    }
    candidates
}

/// Run `terraphim_rlm <command> --session-id <id>` with the other arguments
/// as JSON on stdin, and turn its `{"success", "data" | "error"}` reply into
/// a tool result.
async fn spawn_rlm_cli(command: &str, args: Value, ctx: &ToolContext) -> ToolResult {
    let mut stdin_args = Args::new(args).into_map();
    let session_id = stdin_args
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .to_owned();
    stdin_args.remove("session_id");
    let stdin_json = serde_json::to_string(&stdin_args)
        .map_err(|e| ToolError::Internal(format!("Failed to serialize args: {e}")))?;

    let binary = ctx
        .rlm_binary()
        .cloned()
        .unwrap_or_else(find_terraphim_rlm_binary);
    tracing::info!("Spawning terraphim_rlm {command} --session-id {session_id}");

    let mut child = tokio::process::Command::new(&binary)
        .arg(command)
        .arg("--session-id")
        .arg(&session_id)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| ToolError::Internal(format!("Failed to spawn terraphim_rlm: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        // A process that exits before reading its arguments closes the pipe.
        // Its exit status and stderr say why, so fall through to them rather
        // than reporting the broken pipe (the MCP server reported the pipe).
        let written = match stdin.write_all(stdin_json.as_bytes()).await {
            Ok(()) => stdin.shutdown().await,
            Err(e) => Err(e),
        };
        match written {
            Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => {
                return Err(ToolError::Internal(format!(
                    "Failed to write to terraphim_rlm stdin: {e}"
                )));
            }
            _ => {}
        }
    }

    let output = child
        .wait_with_output()
        .await
        .map_err(|e| ToolError::Internal(format!("terraphim_rlm process failed: {e}")))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        tracing::error!(
            "terraphim_rlm exited with code {:?}: stderr={}",
            output.status.code(),
            stderr
        );
        return Ok(ToolOutput::error_text(format!(
            "RLM execution failed (exit code {:?}):\nstdout: {}\nstderr: {}",
            output.status.code(),
            stdout,
            stderr
        )));
    }

    match serde_json::from_str::<Value>(&stdout) {
        Ok(response) if response.get("success").and_then(Value::as_bool) == Some(true) => {
            let data = response.get("data").cloned().unwrap_or(Value::Null);
            Ok(ToolOutput::success(vec![Content::text(
                serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string()),
            )]))
        }
        Ok(response) => {
            let error = response
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("Unknown RLM error");
            Ok(ToolOutput::error_text(error))
        }
        Err(e) => {
            tracing::error!("Failed to parse terraphim_rlm output: {e}. stdout: {stdout}");
            Ok(ToolOutput::error_text(format!(
                "Failed to parse RLM output: {e}\nRaw output: {stdout}"
            )))
        }
    }
}

async fn rlm_code(args: Value, ctx: &ToolContext) -> ToolResult {
    spawn_rlm_cli("code", args, ctx).await
}
async fn rlm_bash(args: Value, ctx: &ToolContext) -> ToolResult {
    spawn_rlm_cli("bash", args, ctx).await
}
async fn rlm_query(args: Value, ctx: &ToolContext) -> ToolResult {
    spawn_rlm_cli("query", args, ctx).await
}
async fn rlm_context(args: Value, ctx: &ToolContext) -> ToolResult {
    spawn_rlm_cli("context", args, ctx).await
}
async fn rlm_snapshot(args: Value, ctx: &ToolContext) -> ToolResult {
    spawn_rlm_cli("snapshot", args, ctx).await
}
async fn rlm_status(args: Value, ctx: &ToolContext) -> ToolResult {
    spawn_rlm_cli("status", args, ctx).await
}

fn session_id_schema() -> Value {
    json!({
        "type": "string",
        "description": "Optional session ID (auto-created if not provided)"
    })
}

/// Runs code or commands with side effects in the RLM environment.
const EXECUTES: ToolAnnotations = ToolAnnotations {
    read_only: false,
    destructive: true,
    idempotent: false,
    open_world: true,
};

pub(crate) fn rlm_code_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "rlm_code",
            "Execute Python Code",
            "Execute Python code in an isolated execution environment. Returns stdout, stderr, and exit status.",
            json!({
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "description": "Python code to execute"
                    },
                    "session_id": session_id_schema(),
                    "timeout_ms": {
                        "type": "integer",
                        "description": "Optional execution timeout in milliseconds"
                    }
                },
                "required": ["code"]
            }),
            EXECUTES,
            capability::RLM_EXECUTE,
        ),
        rlm_code
    )
}

pub(crate) fn rlm_bash_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "rlm_bash",
            "Execute Bash Command",
            "Execute a bash command in an isolated execution environment.",
            json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Bash command to execute"
                    },
                    "session_id": session_id_schema(),
                    "timeout_ms": {
                        "type": "integer",
                        "description": "Optional execution timeout in milliseconds"
                    }
                },
                "required": ["command"]
            }),
            EXECUTES,
            capability::RLM_EXECUTE,
        ),
        rlm_bash
    )
}

pub(crate) fn rlm_query_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "rlm_query",
            "Query LLM",
            "Query the LLM from within an RLM session.",
            json!({
                "type": "object",
                "properties": {
                    "prompt": {
                        "type": "string",
                        "description": "The prompt/query to send to the LLM"
                    },
                    "session_id": session_id_schema()
                },
                "required": ["prompt"]
            }),
            ToolAnnotations {
                read_only: false,
                destructive: false,
                idempotent: false,
                open_world: true,
            },
            capability::RLM_EXECUTE,
        ),
        rlm_query
    )
}

pub(crate) fn rlm_context_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "rlm_context",
            "Manage Context Variables",
            "Manage context variables within an RLM session.",
            json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["get", "set", "list", "delete"],
                        "description": "The action to perform"
                    },
                    "session_id": session_id_schema(),
                    "key": {
                        "type": "string",
                        "description": "Variable key"
                    },
                    "value": {
                        "type": "string",
                        "description": "Variable value (for set)"
                    }
                },
                "required": ["action"]
            }),
            EXECUTES,
            capability::RLM_EXECUTE,
        ),
        rlm_context
    )
}

pub(crate) fn rlm_snapshot_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "rlm_snapshot",
            "Manage VM Snapshots",
            "Manage execution environment snapshots for rollback support.",
            json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["create", "restore", "list", "delete"],
                        "description": "The snapshot action"
                    },
                    "session_id": session_id_schema(),
                    "snapshot_name": {
                        "type": "string",
                        "description": "Name for the snapshot"
                    }
                },
                "required": ["action"]
            }),
            EXECUTES,
            capability::RLM_EXECUTE,
        ),
        rlm_snapshot
    )
}

pub(crate) fn rlm_status_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "rlm_status",
            "Get Session Status",
            "Get the status of an RLM session.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": session_id_schema(),
                    "include_history": {
                        "type": "boolean",
                        "description": "Whether to include command history"
                    }
                },
                "required": []
            }),
            ToolAnnotations {
                read_only: true,
                destructive: false,
                idempotent: true,
                open_world: true,
            },
            capability::RLM_EXECUTE,
        ),
        rlm_status
    )
}

#[cfg(test)]
mod tests {
    use super::rlm_binary_candidates_from;

    #[test]
    fn candidates_cover_cargo_local_and_path() {
        let names: Vec<String> = rlm_binary_candidates_from(
            None,
            Some("/home/user".to_owned()),
            Some("/usr/bin:/opt/bin".to_owned()),
        )
        .iter()
        .map(|c| c.display().to_string())
        .collect();
        for expected in [
            "/home/user/.cargo/bin/terraphim_rlm",
            "/home/user/.local/bin/terraphim_rlm",
            "/opt/bin/terraphim_rlm",
        ] {
            assert!(names.iter().any(|n| n == expected), "{expected}: {names:?}");
        }
    }

    #[test]
    fn explicit_override_is_searched_first() {
        let candidates = rlm_binary_candidates_from(
            Some("/opt/custom/terraphim_rlm".to_owned()),
            Some("/home/user".to_owned()),
            Some("/usr/bin".to_owned()),
        );
        assert_eq!(
            candidates
                .first()
                .map(|p| p.display().to_string())
                .as_deref(),
            Some("/opt/custom/terraphim_rlm")
        );
    }

    #[test]
    fn empty_environment_yields_no_candidates() {
        assert!(rlm_binary_candidates_from(None, None, None).is_empty());
    }
}
