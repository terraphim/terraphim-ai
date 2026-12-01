//! One tool registry for Terraphim's MCP, ACP and TACP hosts.
//!
//! - [`ToolSpec`]: a tool's name, description, JSON Schema input, behavioural
//!   [`ToolAnnotations`] and the capability (terraphim-ai#3589) it needs.
//! - [`Tool`]: `async fn call(&self, args, ctx) -> ToolResult`.
//! - [`ToolRegistry`]: register, list, get and call.
//!
//! The built-in tools are the 26 hand-written tools of terraphim-clients'
//! `terraphim_mcp_server`, ported with their names, input schemas and result
//! shapes unchanged, followed by three tools over newer crates:
//! `kg_analyse` (`terraphim_lsp_core::KgEngine`), `sessions_search`
//! (`terraphim_sessions`) and `mcp_tool_search` (`terraphim_mcp_search`).
//! [`ToolOutput`] serialises to the same JSON as an MCP `CallToolResult`.
//! This crate holds no MCP or ACP types: the protocol edge crates project
//! these types onto their wire formats.
//!
//! # Features
//!
//! - `pure`: autocomplete over a supplied index, thesaurus parsing from JSON,
//!   Logseq JSON decoding, `kg_analyse` over a thesaurus passed as JSON and
//!   `mcp_tool_search`. Builds for `wasm32-unknown-unknown`.
//! - `native` (default): adds the role and configuration tools over
//!   `terraphim_service` (and `kg_analyse` over a role's thesaurus), file
//!   search over `fff-search`, the `rlm_*` tools and `sessions_search`.
//!
//! ```
//! # tokio_test_block_on(async {
//! use terraphim_tools::{ToolContext, ToolRegistry};
//!
//! let registry = ToolRegistry::with_builtin_tools();
//! let ctx = ToolContext::new();
//! let output = registry
//!     .call(
//!         "load_thesaurus_from_json",
//!         serde_json::json!({"json_str": r#"{"name":"t","data":{"foo":{"id":1,"nterm":"foo"}}}"#}),
//!         &ctx,
//!     )
//!     .await
//!     .unwrap();
//! assert_eq!(output.texts()[0], "Successfully loaded thesaurus from JSON with 1 terms");
//! # });
//! # fn tokio_test_block_on<F: std::future::Future>(f: F) -> F::Output {
//! #     tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(f)
//! # }
//! ```

#![forbid(unsafe_code)]

#[cfg(not(any(feature = "pure", feature = "native")))]
compile_error!("enable the `pure` or `native` feature of terraphim_tools");

mod args;
mod registry;
mod request;
mod result;
mod spec;
mod tools;

pub use registry::{RegistryError, Tool, ToolContext, ToolRegistry};
pub use request::{HttpHeaders, RequestMetadata, Transport};
pub use result::{Content, ResourceText, ToolError, ToolOutput, ToolResult};
pub use spec::{ToolAnnotations, ToolSpec, capability};
