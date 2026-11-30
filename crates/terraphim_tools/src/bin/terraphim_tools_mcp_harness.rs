//! A stdio MCP server over [`ToolRegistry`], for replaying terraphim-clients'
//! `terraphim_mcp_server` integration tests over real stdio.
//!
//! It answers `initialize`, `tools/list` and `tools/call`. Startup follows the
//! server's `main.rs` at terraphim-clients 10765b3: the same `--profile`,
//! `--config-dir` and `--verbose` flags, the same project `.terraphim/`
//! discovery and merge, the same knowledge-graph path scorer and the same
//! default autocomplete index. Tool results map as the server mapped them: a
//! tool-level error is a `CallToolResult` with `isError: true`, and a
//! [`ToolError`] is a JSON-RPC error.
//!
//! Not provided, because the registry does not hold them: `resources/*`, the
//! `agent_*` tools (and so `--agent-data-dir`), and the SSE transport.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rmcp::model::{
    CallToolRequestMethod, CallToolRequestParams, CallToolResponse, CallToolResult, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::{Value, json};
use terraphim_automata::builder::{Logseq, ThesaurusBuilder};
use terraphim_config::{Config, ConfigBuilder, ConfigState};
use terraphim_file_search::kg_scorer::KgPathScorer;
use terraphim_tools::{ToolContext, ToolError, ToolOutput, ToolRegistry};
use terraphim_types::RoleName;

/// The server's `instructions` (lib.rs:3519).
const INSTRUCTIONS: &str = "This server provides Terraphim knowledge graph search capabilities through the Model Context Protocol. You can search for documents using the search tool and access resources that represent Terraphim documents.";

/// The server rejected `agent_*` calls with this when no agent store was
/// configured (lib.rs:2936-2938); the harness never has one.
const AGENT_TOOLS_DISABLED: &str =
    "Agent tools are disabled; start the local stdio server with an explicit --agent-data-dir";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profile {
    Desktop,
    Server,
}

#[derive(Debug)]
struct Args {
    profile: Profile,
    verbose: bool,
    config_dir: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        profile: Profile::Desktop,
        verbose: false,
        config_dir: None,
    };
    let mut argv = std::env::args().skip(1);
    while let Some(arg) = argv.next() {
        match arg.as_str() {
            "-p" | "--profile" => {
                args.profile = match argv.next().as_deref() {
                    Some("desktop") => Profile::Desktop,
                    Some("server") => Profile::Server,
                    other => return Err(format!("invalid --profile value: {other:?}")),
                }
            }
            "-v" | "--verbose" => args.verbose = true,
            "--config-dir" => {
                args.config_dir = Some(argv.next().ok_or("--config-dir needs a directory")?.into());
            }
            other => {
                return Err(format!(
                    "unsupported argument {other:?}: the harness serves tools over stdio only"
                ));
            }
        }
    }
    Ok(args)
}

/// `build_profile_config` (main.rs:101-118).
fn profile_config(profile: Profile) -> Config {
    let builder = ConfigBuilder::new();
    match profile {
        Profile::Desktop => builder.build_default_desktop(),
        Profile::Server => builder.build_default_server(),
    }
    .build()
    .expect("the default profile configuration builds")
}

/// `merge_project_into_base` and `repair_selected_roles` (main.rs:120-159).
fn merge_project(mut config: Config, project: &terraphim_config::project::ProjectConfig) -> Config {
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
/// `--config-dir` or the working directory, merged over the profile.
fn resolve_config(profile: Profile, config_dir: Option<&Path>) -> Result<Config, String> {
    let project_dir = match terraphim_config::project::discover(config_dir) {
        Ok(Some(dir)) => dir,
        Ok(None) | Err(_) => return Ok(profile_config(profile)),
    };
    match terraphim_config::project::ProjectConfig::load_from_dir(&project_dir) {
        Ok(project) if !project.is_empty() => Ok(merge_project(profile_config(profile), &project)),
        Err(e) if config_dir.is_some() => Err(format!(
            "Failed to load project configuration from '{}': {}",
            project_dir.display(),
            e
        )),
        Err(_) | Ok(_) => Ok(profile_config(profile)),
    }
}

/// The selected role's local knowledge graph as a path scorer (main.rs:277-316).
async fn kg_scorer(config_state: &ConfigState) -> Option<Arc<KgPathScorer>> {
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

#[derive(Clone)]
struct Harness {
    registry: Arc<ToolRegistry>,
    ctx: ToolContext,
    tools: Arc<Vec<Tool>>,
}

impl Harness {
    fn new(registry: ToolRegistry, ctx: ToolContext) -> Self {
        // The server listed name, title, description and input schema, with
        // no annotations (lib.rs:2283-2910).
        let tools = registry
            .list()
            .into_iter()
            .map(|spec| {
                serde_json::from_value(json!({
                    "name": spec.name,
                    "title": spec.title,
                    "description": spec.description,
                    "inputSchema": spec.input_schema_json(),
                }))
                .expect("a registry spec is a valid MCP tool")
            })
            .collect();
        Self {
            registry: Arc::new(registry),
            ctx,
            tools: Arc::new(tools),
        }
    }
}

/// A registry result as the server's `call_tool` returned it.
fn to_mcp(result: Result<ToolOutput, ToolError>) -> Result<CallToolResult, ErrorData> {
    match result {
        Ok(output) => Ok(serde_json::from_value(
            serde_json::to_value(output).expect("tool output serialises"),
        )
        .expect("tool output is a valid CallToolResult")),
        Err(ToolError::InvalidParams(message)) => Err(ErrorData::invalid_params(message, None)),
        Err(ToolError::Internal(message)) => Err(ErrorData::internal_error(message, None)),
        // lib.rs:3396-3398.
        Err(ToolError::NotFound(_)) => Err(ErrorData::method_not_found::<CallToolRequestMethod>()),
    }
}

impl ServerHandler for Harness {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        let mut implementation = Implementation::new("terraphim-mcp", env!("CARGO_PKG_VERSION"));
        implementation.title = Some("Terraphim MCP Server".to_owned());
        info.server_info = implementation;
        info.instructions = Some(INSTRUCTIONS.to_owned());
        info
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(serde_json::from_value(json!({ "tools": *self.tools }))
            .expect("tool list is a valid ListToolsResult"))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name.starts_with("agent_") {
            return Err(ErrorData::invalid_params(AGENT_TOOLS_DISABLED, None));
        }
        let args = Value::Object(request.arguments.unwrap_or_default());
        to_mcp(self.registry.call(&request.name, args, &self.ctx).await).map(Into::into)
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args()?;
    // Logs go to stderr so stdout carries only JSON-RPC (main.rs:239-259).
    let level = if args.verbose {
        tracing::Level::DEBUG
    } else {
        tracing::Level::INFO
    };
    tracing_subscriber::fmt()
        .with_max_level(level)
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env().add_directive(level.into()),
        )
        .without_time()
        .with_writer(std::io::stderr)
        .init();

    let mut config = resolve_config(args.profile, args.config_dir.as_deref())?;
    let config_state = Arc::new(ConfigState::new(&mut config).await?);
    let mut ctx = ToolContext::new().with_config_state(Arc::clone(&config_state));
    if let Some(scorer) = kg_scorer(&config_state).await {
        ctx = ctx.with_kg_scorer(scorer);
    }
    let registry = ToolRegistry::with_builtin_tools();
    // `mcp_tool_search` searches this server's own tools by default.
    let ctx = ctx.with_tool_catalogue(registry.catalogue("terraphim_tools_mcp_harness"));

    // `init_autocomplete_default` (lib.rs:553-563): build the selected role's
    // index, ignoring a role that cannot have one.
    let _ = registry
        .call("build_autocomplete_index", json!({}), &ctx)
        .await;

    let service = Harness::new(registry, ctx)
        .serve(rmcp::transport::stdio())
        .await?;
    service.waiting().await?;
    Ok(())
}
