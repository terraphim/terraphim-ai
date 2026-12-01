//! A stdio MCP server over the built-in `terraphim_tools` registry, standing
//! in for terraphim-clients' `terraphim_mcp_server` (10765b3): the same
//! `--profile`, `--config-dir` and `--verbose` flags over
//! [`terraphim_mcp::server::startup::builtin_server`].
//!
//! Not provided, because the registry does not hold them: Terraphim
//! documents as `resources/*` and the `agent_*` tools (and so
//! `--agent-data-dir`). The SSE transport no longer exists in rmcp 3.
//!
//! `--resources-dir DIR` (with `--resources-page-size N`, default 50) adds
//! what a host builds on the protocol-free extension points instead: the
//! directory's files as resources and two tools with output schemas and
//! annotations (see [`resources`]). Without it the harness serves tools only.
//!
//! `--request-echo` serves only the `request_echo` tool (see
//! [`request_echo`]), which answers with the request metadata its call sees.

mod request_echo;
mod resources;

use std::path::PathBuf;

use terraphim_mcp::server::startup::{self, AgentToolsDisabled, ConfigProfile};
use terraphim_mcp::server::{AnnotationPolicy, McpServer, ServerIdentity};
use terraphim_tools::{ToolContext, ToolRegistry};

#[derive(Debug)]
struct Args {
    profile: ConfigProfile,
    verbose: bool,
    config_dir: Option<PathBuf>,
    resources_dir: Option<PathBuf>,
    resources_page_size: usize,
    request_echo: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        profile: ConfigProfile::Desktop,
        verbose: false,
        config_dir: None,
        resources_dir: None,
        resources_page_size: 50,
        request_echo: false,
    };
    let mut argv = std::env::args().skip(1);
    while let Some(arg) = argv.next() {
        match arg.as_str() {
            "-p" | "--profile" => {
                args.profile = match argv.next().as_deref() {
                    Some("desktop") => ConfigProfile::Desktop,
                    Some("server") => ConfigProfile::Server,
                    other => return Err(format!("invalid --profile value: {other:?}")),
                }
            }
            "-v" | "--verbose" => args.verbose = true,
            "--request-echo" => args.request_echo = true,
            "--config-dir" => {
                args.config_dir = Some(argv.next().ok_or("--config-dir needs a directory")?.into());
            }
            "--resources-dir" => {
                args.resources_dir = Some(
                    argv.next()
                        .ok_or("--resources-dir needs a directory")?
                        .into(),
                );
            }
            "--resources-page-size" => {
                args.resources_page_size = argv
                    .next()
                    .and_then(|n| n.parse().ok())
                    .ok_or("--resources-page-size needs a positive integer")?;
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

    if args.request_echo {
        let mut registry = ToolRegistry::new();
        registry.register(request_echo::RequestEcho::new())?;
        let ctx = ToolContext::new().with_grants([request_echo::CAPABILITY]);
        McpServer::builder(registry, ctx)
            .identity(ServerIdentity::new(
                "terraphim_tools_mcp_harness",
                env!("CARGO_PKG_VERSION"),
            ))
            .build()
            .serve_stdio()
            .await?;
        return Ok(());
    }

    let config = startup::resolve_config(args.profile, args.config_dir.as_deref())?;
    const NAME: &str = "terraphim_tools_mcp_harness";
    let version = env!("CARGO_PKG_VERSION");
    let server = match args.resources_dir {
        None => startup::builtin_server(config, NAME, version).await?,
        Some(dir) => {
            let directory = resources::Directory::new(dir, args.resources_page_size);
            let (mut registry, ctx) = startup::builtin_tools(config, NAME).await?;
            for tool in resources::tools(&directory) {
                registry.register_arc(tool)?;
            }
            McpServer::builder(registry, ctx.grant(resources::CAPABILITY))
                .identity(startup::mcp_server_identity(version))
                // The built-in tools stay as terraphim_mcp_server listed them.
                .annotation_policy(AnnotationPolicy::only(resources::TOOL_NAMES))
                .gate(AgentToolsDisabled)
                .resources(resources::DirectoryResources(directory))
                .build()
        }
    };
    server.serve_stdio().await?;
    Ok(())
}
