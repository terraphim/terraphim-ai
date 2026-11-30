//! Startup as terraphim-clients' `terraphim_mcp_server` does it (`main.rs` at
//! 10765b3): the profile configuration, the project `.terraphim/` discovery
//! and merge, the knowledge-graph path scorer, the default autocomplete index
//! and the server's `initialize` identity.
//!
//! [`builtin_server`] puts these together. The harness binary is that call
//! plus argument parsing and logging, and a `terraphim_mcp_server` switched
//! to this crate needs no more.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use terraphim_automata::builder::{Logseq, ThesaurusBuilder};
use terraphim_config::project::ProjectConfig;
use terraphim_config::{Config, ConfigBuilder, ConfigState};
use terraphim_file_search::kg_scorer::KgPathScorer;
use terraphim_tools::{ToolContext, ToolError, ToolRegistry, ToolSpec};
use terraphim_types::RoleName;

use super::{McpServer, ServerIdentity, ToolGate};

/// The server's `instructions` (lib.rs:3519).
pub const INSTRUCTIONS: &str = "This server provides Terraphim knowledge graph search capabilities through the Model Context Protocol. You can search for documents using the search tool and access resources that represent Terraphim documents.";

/// The error `terraphim_mcp_server` gave an `agent_*` call when no agent
/// store was configured (lib.rs:2936-2938).
pub const AGENT_TOOLS_DISABLED: &str =
    "Agent tools are disabled; start the local stdio server with an explicit --agent-data-dir";

/// The base configuration (`--profile`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConfigProfile {
    /// `build_default_desktop`.
    #[default]
    Desktop,
    /// `build_default_server`.
    Server,
}

/// Startup failed.
#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    /// The project configuration named by `--config-dir` did not load.
    #[error("Failed to load project configuration from '{dir}': {message}")]
    ProjectConfig {
        /// The project directory.
        dir: String,
        /// Why it did not load.
        message: String,
    },
    /// The configuration state could not be built.
    #[error("failed to initialise the configuration state: {0}")]
    ConfigState(String),
}

/// `terraphim_mcp_server`'s `initialize` identity: name `terraphim-mcp`,
/// title "Terraphim MCP Server", its instructions and `version`.
pub fn mcp_server_identity(version: &str) -> ServerIdentity {
    ServerIdentity::new("terraphim-mcp", version)
        .with_title("Terraphim MCP Server")
        .with_instructions(INSTRUCTIONS)
}

/// `build_profile_config` (main.rs:101-118).
pub fn profile_config(profile: ConfigProfile) -> Config {
    let builder = ConfigBuilder::new();
    match profile {
        ConfigProfile::Desktop => builder.build_default_desktop(),
        ConfigProfile::Server => builder.build_default_server(),
    }
    .build()
    .expect("the default profile configuration builds")
}

/// `merge_project_into_base` and `repair_selected_roles` (main.rs:120-159).
fn merge_project(mut config: Config, project: &ProjectConfig) -> Config {
    if let Some(shortcut) = &project.global_shortcut {
        config.global_shortcut = Some(shortcut.clone());
    }
    for (name, role) in &project.roles {
        config.roles.insert(RoleName::new(name), role.clone());
    }
    if let Ok(Some(role_name)) = project.resolve_role_name(None) {
        let role_name = RoleName::new(&role_name);
        if config.roles.contains_key(&role_name) {
            config.selected_role = role_name.clone();
            config.default_role = role_name;
        }
    }
    if let Some(first) = config.roles.keys().next().cloned() {
        if !config.roles.contains_key(&config.selected_role) {
            config.selected_role = first.clone();
        }
        if !config.roles.contains_key(&config.default_role) {
            config.default_role = first;
        }
    }
    config
}

/// `resolve_config` (main.rs:166-231): a project `.terraphim/` found from
/// `config_dir` or the working directory, merged over the profile. A project
/// that fails to load is an error only when `config_dir` named it.
pub fn resolve_config(
    profile: ConfigProfile,
    config_dir: Option<&Path>,
) -> Result<Config, StartupError> {
    let project_dir = match terraphim_config::project::discover(config_dir) {
        Ok(Some(dir)) => dir,
        Ok(None) | Err(_) => return Ok(profile_config(profile)),
    };
    match ProjectConfig::load_from_dir(&project_dir) {
        Ok(project) if !project.is_empty() => Ok(merge_project(profile_config(profile), &project)),
        Err(e) if config_dir.is_some() => Err(StartupError::ProjectConfig {
            dir: project_dir.display().to_string(),
            message: e.to_string(),
        }),
        Err(_) | Ok(_) => Ok(profile_config(profile)),
    }
}

/// The selected role's local knowledge graph as a path scorer
/// (main.rs:277-316), or `None` when the role has none or it fails to build.
pub async fn kg_scorer(config_state: &ConfigState) -> Option<Arc<KgPathScorer>> {
    let (selected, kg_path) = {
        let config = config_state.config.lock().await;
        let selected = config.selected_role.clone();
        let path = config
            .roles
            .get(&selected)
            .and_then(|role| role.kg.as_ref())
            .and_then(|kg| kg.knowledge_graph_local.as_ref())
            .map(|local| local.path.clone());
        (selected, path)
    };
    let thesaurus = Logseq::default()
        .build(selected.as_lowercase().to_string(), kg_path?)
        .await
        .map_err(|e| tracing::warn!("Failed to build thesaurus for KgPathScorer: {e}"))
        .ok()?;
    Some(Arc::new(KgPathScorer::new(thesaurus)))
}

/// Rejects every `agent_*` call with [`AGENT_TOOLS_DISABLED`], as
/// `terraphim_mcp_server` did without an agent store. Other calls run.
#[derive(Debug, Clone, Copy, Default)]
pub struct AgentToolsDisabled;

#[async_trait]
impl ToolGate for AgentToolsDisabled {
    async fn authorise(&self, name: &str, _spec: Option<&ToolSpec>) -> Result<(), ToolError> {
        if name.starts_with("agent_") {
            return Err(ToolError::InvalidParams(AGENT_TOOLS_DISABLED.to_owned()));
        }
        Ok(())
    }
}

/// The built-in registry and a context over `config`, as
/// `terraphim_mcp_server` starts: the configuration state, the selected
/// role's path scorer, the server's own tools as the `mcp_tool_search`
/// catalogue (under `server_name`), and the selected role's autocomplete
/// index built up front (a role that cannot have one is skipped). The
/// context grants exactly the capabilities of the registry's tools.
pub async fn builtin_tools(
    mut config: Config,
    server_name: &str,
) -> Result<(ToolRegistry, ToolContext), StartupError> {
    let config_state = Arc::new(
        ConfigState::new(&mut config)
            .await
            .map_err(|e| StartupError::ConfigState(e.to_string()))?,
    );
    let mut ctx = ToolContext::new().with_config_state(Arc::clone(&config_state));
    if let Some(scorer) = kg_scorer(&config_state).await {
        ctx = ctx.with_kg_scorer(scorer);
    }
    let registry = ToolRegistry::with_builtin_tools();
    // Grant exactly the capabilities of the tools served, rather than
    // relying on the context's built-in default.
    let served = registry
        .list()
        .into_iter()
        .map(|spec| spec.required_capability.clone());
    let ctx = ctx
        .with_grants(served)
        .with_tool_catalogue(registry.catalogue(server_name));
    // `init_autocomplete_default` (lib.rs:553-563).
    let _ = registry
        .call("build_autocomplete_index", json!({}), &ctx)
        .await;
    Ok((registry, ctx))
}

/// [`builtin_tools`] served with `terraphim_mcp_server`'s identity, without
/// annotations in `tools/list` (it listed none), and with `agent_*` calls
/// rejected ([`AgentToolsDisabled`]).
pub async fn builtin_server(
    config: Config,
    server_name: &str,
    version: &str,
) -> Result<McpServer, StartupError> {
    let (registry, ctx) = builtin_tools(config, server_name).await?;
    Ok(McpServer::builder(registry, ctx)
        .identity(mcp_server_identity(version))
        .annotations(false)
        .gate(AgentToolsDisabled)
        .build())
}
