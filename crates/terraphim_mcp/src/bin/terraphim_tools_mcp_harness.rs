//! A stdio MCP server over the built-in `terraphim_tools` registry, standing
//! in for terraphim-clients' `terraphim_mcp_server` (10765b3): the same
//! `--profile`, `--config-dir` and `--verbose` flags over
//! [`terraphim_mcp::server::startup::builtin_server`].
//!
//! Not provided, because the registry does not hold them: `resources/*` and
//! the `agent_*` tools (and so `--agent-data-dir`). The SSE transport no
//! longer exists in rmcp 3.

use std::path::PathBuf;

use terraphim_mcp::server::startup::{self, ConfigProfile};

#[derive(Debug)]
struct Args {
    profile: ConfigProfile,
    verbose: bool,
    config_dir: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        profile: ConfigProfile::Desktop,
        verbose: false,
        config_dir: None,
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

    let config = startup::resolve_config(args.profile, args.config_dir.as_deref())?;
    let server = startup::builtin_server(
        config,
        "terraphim_tools_mcp_harness",
        env!("CARGO_PKG_VERSION"),
    )
    .await?;
    server.serve_stdio().await?;
    Ok(())
}
