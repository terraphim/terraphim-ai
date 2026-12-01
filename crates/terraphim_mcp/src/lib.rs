//! The MCP edge of Terraphim.
//!
//! This is the only crate in the workspace importing `rmcp`
//! (terraphim-ai#3633); `terraphim_rlm` serves its MCP tools through it.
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
//!   [`terraphim_tools::ToolContext::cancelled`]. Every `tools/call` carries
//!   its [`terraphim_tools::RequestMetadata`] (the transport and, over HTTP,
//!   the request's headers), read through
//!   [`terraphim_tools::ToolContext::request`]. Transports: stdio
//!   ([`server::McpServer::serve_stdio`]), any caller-provided byte stream
//!   ([`server::McpServer::serve_io`], which also documents how to keep
//!   stray stdout output out of the JSON-RPC stream) and, with the
//!   `http-server` feature, streamable HTTP. rmcp 3 no longer has the legacy
//!   SSE transport.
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
//! - `http-client` (default): [`client::McpClient::connect_http`] and
//!   [`client::McpClient::connect_http_with`], configured by
//!   [`client::HttpClientConfig`] (bearer token, extra headers and the
//!   response size limit).

#![forbid(unsafe_code)]

pub mod client;
mod convert;
pub mod server;
