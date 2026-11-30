//! An MCP server over a [`ToolRegistry`].
//!
//! [`McpServer`] answers `initialize`, `tools/list` and `tools/call`:
//!
//! - `tools/list` lists the registry's tools that the [`ToolProfile`] admits,
//!   in registration order.
//! - `tools/call` runs a tool the profile admits, after the [`ToolGate`] (if
//!   any) allows it. A tool-level failure is a result with `isError: true`;
//!   a [`ToolError`] is a JSON-RPC error. A tool the profile hides answers as
//!   an unknown tool does.
//!
//! Every session shares one [`ToolContext`], so state a tool builds (for
//! example an autocomplete index) is seen by every client of the server.
//! The registry enforces that context's capability grants on every call (a
//! refusal is JSON-RPC error -32600); the server grants nothing itself, so
//! a host serving imported external tools grants their capabilities on the
//! context it passes in.

#[cfg(feature = "http-server")]
mod http;
#[cfg(feature = "native")]
pub mod startup;

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::Value;
use terraphim_tools::{ToolContext, ToolError, ToolRegistry, ToolSpec};

#[cfg(feature = "http-server")]
pub use http::HttpConfig;

use crate::convert;

/// Which of the registry's tools a server exposes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ToolProfile {
    /// Every tool.
    #[default]
    All,
    /// Only tools annotated read-only.
    ReadOnly,
    /// Only the named tools.
    Only(BTreeSet<String>),
}

impl ToolProfile {
    /// A profile exposing exactly the named tools.
    pub fn only<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::Only(names.into_iter().map(Into::into).collect())
    }

    /// Whether the profile exposes this tool.
    pub fn admits(&self, spec: &ToolSpec) -> bool {
        match self {
            Self::All => true,
            Self::ReadOnly => spec.annotations.read_only,
            Self::Only(names) => names.contains(&spec.name),
        }
    }
}

/// Decides whether a `tools/call` may run, per call.
///
/// The registry already refuses a tool whose
/// [`required_capability`](ToolSpec::required_capability) the server's
/// [`ToolContext`] does not grant; a gate adds per-call policy on top (it can
/// only refuse more). It runs before the registry is consulted, so it also
/// sees calls to tools the server does not expose: `spec` is `None` for those.
#[async_trait]
pub trait ToolGate: Send + Sync {
    /// `Ok(())` to run the call. An error is returned to the client as the
    /// matching JSON-RPC error and the tool does not run.
    async fn authorise(&self, name: &str, spec: Option<&ToolSpec>) -> Result<(), ToolError>;
}

/// How the server introduces itself in `initialize`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerIdentity {
    /// `serverInfo.name`.
    pub name: String,
    /// `serverInfo.version`.
    pub version: String,
    /// `serverInfo.title`.
    pub title: Option<String>,
    /// `instructions`.
    pub instructions: Option<String>,
}

impl ServerIdentity {
    /// An identity with a name and version, no title and no instructions.
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            title: None,
            instructions: None,
        }
    }

    /// Set the title.
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Set the instructions.
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }
}

impl Default for ServerIdentity {
    fn default() -> Self {
        Self::new("terraphim-mcp", env!("CARGO_PKG_VERSION"))
    }
}

/// Serving failed.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The MCP handshake or the session failed.
    #[error("MCP session failed: {0}")]
    Session(String),
    /// The transport failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Builds an [`McpServer`].
pub struct McpServerBuilder {
    registry: ToolRegistry,
    ctx: ToolContext,
    identity: ServerIdentity,
    profile: ToolProfile,
    gate: Option<Arc<dyn ToolGate>>,
    annotations: bool,
}

impl McpServerBuilder {
    /// Set the `initialize` identity. Default: [`ServerIdentity::default`].
    pub fn identity(mut self, identity: ServerIdentity) -> Self {
        self.identity = identity;
        self
    }

    /// Set the tool profile. Default: [`ToolProfile::All`].
    pub fn profile(mut self, profile: ToolProfile) -> Self {
        self.profile = profile;
        self
    }

    /// Check every call with `gate`. Default: every call runs.
    pub fn gate(mut self, gate: impl ToolGate + 'static) -> Self {
        self.gate = Some(Arc::new(gate));
        self
    }

    /// Whether `tools/list` carries each tool's behavioural hints as MCP
    /// annotations. Default: `true`. `terraphim_mcp_server` listed none, so a
    /// host reproducing its `tools/list` byte for byte turns them off.
    pub fn annotations(mut self, annotations: bool) -> Self {
        self.annotations = annotations;
        self
    }

    /// The server.
    pub fn build(self) -> McpServer {
        let tools = self
            .registry
            .list()
            .into_iter()
            .filter(|spec| self.profile.admits(spec))
            .map(|spec| convert::spec_to_tool(spec, self.annotations))
            .collect();
        McpServer {
            inner: Arc::new(Inner {
                registry: self.registry,
                ctx: self.ctx,
                identity: self.identity,
                profile: self.profile,
                gate: self.gate,
                tools,
            }),
        }
    }
}

struct Inner {
    registry: ToolRegistry,
    ctx: ToolContext,
    identity: ServerIdentity,
    profile: ToolProfile,
    gate: Option<Arc<dyn ToolGate>>,
    tools: Vec<Tool>,
}

/// An MCP server over a [`ToolRegistry`]. Cheap to clone: clones share the
/// registry and the [`ToolContext`].
#[derive(Clone)]
pub struct McpServer {
    inner: Arc<Inner>,
}

impl McpServer {
    /// Start building a server over `registry`, whose tools run in `ctx`.
    pub fn builder(registry: ToolRegistry, ctx: ToolContext) -> McpServerBuilder {
        McpServerBuilder {
            registry,
            ctx,
            identity: ServerIdentity::default(),
            profile: ToolProfile::All,
            gate: None,
            annotations: true,
        }
    }

    /// The names `tools/list` returns, in order.
    pub fn tool_names(&self) -> Vec<&str> {
        self.inner
            .tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect()
    }

    /// Run a call as `tools/call` does: profile, gate, then the registry.
    pub async fn call(
        &self,
        name: &str,
        args: Value,
    ) -> Result<terraphim_tools::ToolOutput, ToolError> {
        let inner = &self.inner;
        let spec = inner
            .registry
            .spec(name)
            .filter(|spec| inner.profile.admits(spec));
        if let Some(gate) = &inner.gate {
            gate.authorise(name, spec).await?;
        }
        if spec.is_none() {
            return Err(ToolError::NotFound(name.to_owned()));
        }
        inner.registry.call(name, args, &inner.ctx).await
    }

    /// Serve one MCP session over this process's stdin and stdout until the
    /// client disconnects. Logs must go to stderr: stdout carries JSON-RPC.
    pub async fn serve_stdio(self) -> Result<(), ServeError> {
        let service = self
            .serve(rmcp::transport::stdio())
            .await
            .map_err(|e| ServeError::Session(e.to_string()))?;
        service
            .waiting()
            .await
            .map_err(|e| ServeError::Session(e.to_string()))?;
        Ok(())
    }
}

impl ServerHandler for McpServer {
    fn get_info(&self) -> ServerConfig {
        let identity = &self.inner.identity;
        let mut implementation =
            Implementation::new(identity.name.clone(), identity.version.clone());
        implementation.title = identity.title.clone();
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(implementation);
        info.instructions = identity.instructions.clone();
        info
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.inner.tools.clone()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = Value::Object(request.arguments.unwrap_or_default());
        convert::output_to_result(self.call(&request.name, args).await).map(Into::into)
    }
}
