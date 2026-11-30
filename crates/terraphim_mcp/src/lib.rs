//! The MCP edge of Terraphim.
//!
//! The target (terraphim-ai#3633) is that this is the only crate importing
//! `rmcp`. It is not yet: `terraphim_rlm` still depends on rmcp 0.9 for its
//! optional MCP server, and migrating it onto this crate is the next #3633
//! step.
//!
//! - [`server`]: an MCP server over a [`terraphim_tools::ToolRegistry`].
//!   [`server::McpServer`] lists and calls the registry's tools, filtered by a
//!   [`server::ToolProfile`] and checked by an optional [`server::ToolGate`]
//!   (the hook for the terraphim-ai#3589 capability plane). A host extends it
//!   without touching rmcp: a [`server::ResourceProvider`] for
//!   `resources/list` and `resources/read` (the `resources` capability is
//!   declared only with one), per-tool output schemas and structured results
//!   through [`terraphim_tools::ToolSpec::output_schema`] and
//!   [`terraphim_tools::ToolOutput::structured_content`], an
//!   [`server::AnnotationPolicy`] choosing which tools list their hints, and
//!   request cancellation passed to tools through
//!   [`terraphim_tools::ToolContext::cancelled`]. Transports: stdio and, with
//!   the `http-server` feature, streamable HTTP. rmcp 3 no longer has the
//!   legacy SSE transport.
//! - [`client`]: connects to an external MCP server (a spawned process or,
//!   with the `http-client` feature, a streamable HTTP endpoint) and registers
//!   its tools into a [`terraphim_tools::ToolRegistry`] as open-world specs
//!   that need an external capability (see [`client::external_capability`]).
//!   The registry refuses to call them until the caller's
//!   [`terraphim_tools::ToolContext`] grants that capability.
//!
//! Callers see only `terraphim_tools` types and this crate's own types; no
//! rmcp type appears in the public API, so the pinned rmcp version can move
//! without breaking the hosts.
//!
//! # Features
//!
//! - `native` (default): the native built-in tools of `terraphim_tools`, the
//!   startup helpers in `server::startup`, and the
//!   `terraphim_tools_mcp_harness` binary (whose `--resources-dir` mode serves
//!   a directory through the extension points).
//! - `http-server` (default): [`server::McpServer::serve_http`] and
//!   [`server::McpServer::http_router`].
//! - `http-client` (default): [`client::McpClient::connect_http`].

#![forbid(unsafe_code)]

pub mod client;
mod convert;
pub mod server;
