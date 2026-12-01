//! An MCP server over a [`ToolRegistry`].
//!
//! [`McpServer`] answers `initialize`, `tools/list` and `tools/call`, and,
//! when the host sets a [`ResourceProvider`], `resources/list` and
//! `resources/read`:
//!
//! - `initialize` declares the `tools` capability, plus `resources` exactly
//!   when a provider is set.
//! - `tools/list` lists the registry's tools that the [`ToolProfile`] admits,
//!   in registration order, with each spec's output schema and, as the
//!   [`AnnotationPolicy`] says, its behavioural hints.
//! - `tools/call` runs a tool the profile admits, after the [`ToolGate`] (if
//!   any) allows it. A tool-level failure is a result with `isError: true`;
//!   a [`ToolError`] is a JSON-RPC error. A tool the profile hides answers as
//!   an unknown tool does. The tool runs in a clone of the server's
//!   [`ToolContext`] carrying the request's cancellation signal (see
//!   [`ToolContext::cancelled`]) and its [`RequestMetadata`] (see
//!   [`ToolContext::request`]): [`Transport::Stdio`](terraphim_tools::Transport::Stdio)
//!   with no headers over stdio (or any stream given to
//!   [`McpServer::serve_io`]),
//!   [`Transport::Http`](terraphim_tools::Transport::Http) with the HTTP
//!   request's headers over streamable HTTP.
//! - `resources/list` and `resources/read` forward to the provider; without
//!   one they are unknown methods.
//!
//! Every session shares one [`ToolContext`], so state a tool builds (for
//! example an autocomplete index) is seen by every client of the server.
//! The registry enforces that context's capability grants on every call (a
//! refusal is JSON-RPC error -32600); the server grants nothing itself, so
//! a host serving imported external tools grants their capabilities on the
//! context it passes in.

#[cfg(feature = "http-server")]
mod http;
mod resources;
#[cfg(feature = "native")]
pub mod startup;

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListResourcesRequestMethod,
    ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestMethod,
    ReadResourceRequestParams, ReadResourceResponse, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::Value;
use terraphim_tools::{RequestMetadata, ToolContext, ToolError, ToolRegistry, ToolSpec};

#[cfg(feature = "http-server")]
pub use http::HttpConfig;
pub use resources::{ResourceError, ResourceInfo, ResourcePage, ResourceProvider, ResourceText};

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

/// Which tools `tools/list` lists with their behavioural hints as MCP
/// annotations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AnnotationPolicy {
    /// Every tool.
    #[default]
    All,
    /// No tool.
    Off,
    /// Only the named tools.
    Only(BTreeSet<String>),
}

impl AnnotationPolicy {
    /// A policy annotating exactly the named tools.
    pub fn only<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::Only(names.into_iter().map(Into::into).collect())
    }

    /// Whether `tools/list` annotates this tool.
    pub fn annotates(&self, spec: &ToolSpec) -> bool {
        match self {
            Self::All => true,
            Self::Off => false,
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
    annotations: AnnotationPolicy,
    resources: Option<Arc<dyn ResourceProvider>>,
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
    /// annotations: `true` is [`AnnotationPolicy::All`] (the default) and
    /// `false` is [`AnnotationPolicy::Off`]. `terraphim_mcp_server` listed
    /// none for its built-in tools, so a host reproducing its `tools/list`
    /// byte for byte turns them off.
    pub fn annotations(self, annotations: bool) -> Self {
        self.annotation_policy(if annotations {
            AnnotationPolicy::All
        } else {
            AnnotationPolicy::Off
        })
    }

    /// Which tools `tools/list` annotates, for a host that annotates some of
    /// its tools and not others. Default: [`AnnotationPolicy::All`].
    pub fn annotation_policy(mut self, policy: AnnotationPolicy) -> Self {
        self.annotations = policy;
        self
    }

    /// Serve `resources/list` and `resources/read` from `provider`, and
    /// declare the `resources` capability. Default: no resources, and the
    /// server declares tools only.
    pub fn resources(mut self, provider: impl ResourceProvider + 'static) -> Self {
        self.resources = Some(Arc::new(provider));
        self
    }

    /// The server.
    pub fn build(self) -> McpServer {
        let tools = self
            .registry
            .list()
            .into_iter()
            .filter(|spec| self.profile.admits(spec))
            .map(|spec| convert::spec_to_tool(spec, self.annotations.annotates(spec)))
            .collect();
        McpServer {
            inner: Arc::new(Inner {
                registry: self.registry,
                ctx: self.ctx,
                identity: self.identity,
                profile: self.profile,
                gate: self.gate,
                resources: self.resources,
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
    resources: Option<Arc<dyn ResourceProvider>>,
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
            annotations: AnnotationPolicy::All,
            resources: None,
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

    /// Whether the server serves resources, that is whether the host set a
    /// [`ResourceProvider`].
    pub fn has_resources(&self) -> bool {
        self.inner.resources.is_some()
    }

    /// Run a call as `tools/call` does: profile, gate, then the registry,
    /// in the server's [`ToolContext`] as given: no cancellation signal, and
    /// no [`RequestMetadata`] unless the host attached one.
    pub async fn call(
        &self,
        name: &str,
        args: Value,
    ) -> Result<terraphim_tools::ToolOutput, ToolError> {
        self.call_in(name, args, &self.inner.ctx).await
    }

    async fn call_in(
        &self,
        name: &str,
        args: Value,
        ctx: &ToolContext,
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
        inner.registry.call(name, args, ctx).await
    }

    /// Serve one MCP session over this process's stdin and stdout until the
    /// client disconnects. Logs must go to stderr: stdout carries JSON-RPC.
    ///
    /// This is [`serve_io`](Self::serve_io) over [`tokio::io::stdin`] and
    /// [`tokio::io::stdout`]. A host whose code may print to stdout should
    /// isolate the stream as `serve_io` describes instead.
    pub async fn serve_stdio(self) -> Result<(), ServeError> {
        self.serve_io(tokio::io::stdin(), tokio::io::stdout()).await
    }

    /// Serve one MCP session over a caller-provided byte stream until the
    /// peer disconnects: newline-delimited JSON-RPC is read from `reader`
    /// and written to `writer`. The session's requests carry
    /// [`RequestMetadata::stdio`], as over [`serve_stdio`](Self::serve_stdio).
    ///
    /// # Isolating stdout
    ///
    /// Over stdio, any byte another part of the process writes to stdout
    /// (a stray `println!` in code shared with a CLI, a library's progress
    /// output) lands in the JSON-RPC stream and corrupts it. A host that
    /// cannot rule that out gives the protocol a private duplicate of the
    /// real stdout and points the process's stdout somewhere harmless:
    ///
    /// 1. duplicate file descriptor 1 (for example
    ///    `std::io::stdout().as_fd().try_clone_to_owned()`); the duplicate
    ///    still refers to the pipe the client reads;
    /// 2. point descriptor 1 at stderr (`dup2(2, 1)`, for example
    ///    `rustix::stdio::dup2_stdout(std::io::stderr())`), so that every
    ///    later write to stdout, from Rust or from C, goes to stderr;
    /// 3. serve over stdin and the duplicate:
    ///
    /// ```ignore
    /// let protocol_out = std::io::stdout().as_fd().try_clone_to_owned()?;
    /// rustix::stdio::dup2_stdout(std::io::stderr())?;
    /// let writer = tokio::fs::File::from_std(std::fs::File::from(protocol_out));
    /// server.serve_io(tokio::io::stdin(), writer).await?;
    /// ```
    ///
    /// Do this before anything else can print, and before any thread that
    /// might print is started. The client then sees only JSON-RPC on its
    /// end of the pipe, and the stray output appears among the logs. (The
    /// snippet is not compiled here because `rustix` is not a dependency of
    /// this crate; `tests/stdout_isolation.rs` runs exactly these steps in a
    /// real child process.)
    ///
    /// The same call serves an in-process session over
    /// [`tokio::io::duplex`] halves, or a socket split into its read and
    /// write halves.
    pub async fn serve_io<R, W>(self, reader: R, writer: W) -> Result<(), ServeError>
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let service = self
            .serve((reader, writer))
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
        let capabilities = if self.has_resources() {
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build()
        } else {
            ServerCapabilities::builder().enable_tools().build()
        };
        let mut info = ServerConfig::new(capabilities).with_server_info(implementation);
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
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = Value::Object(request.arguments.unwrap_or_default());
        let ctx = self
            .inner
            .ctx
            .clone()
            .with_request(request_metadata(&context))
            .with_cancellation(context.ct);
        convert::output_to_result(self.call_in(&request.name, args, &ctx).await).map(Into::into)
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let provider = self
            .inner
            .resources
            .as_ref()
            .ok_or_else(ErrorData::method_not_found::<ListResourcesRequestMethod>)?;
        let cursor = request
            .as_ref()
            .and_then(|request| request.cursor.as_deref());
        provider
            .list(cursor)
            .await
            .map(convert::page_to_result)
            .map_err(convert::resource_error_to_mcp)
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let provider = self
            .inner
            .resources
            .as_ref()
            .ok_or_else(ErrorData::method_not_found::<ReadResourceRequestMethod>)?;
        provider
            .read(&request.uri)
            .await
            .map(|contents| convert::contents_to_result(contents).into())
            .map_err(convert::resource_error_to_mcp)
    }
}

/// The metadata of the request `context` belongs to. rmcp's streamable HTTP
/// server puts the HTTP request's head into every request's extensions; a
/// request without one arrived on stdio, the only other transport
/// [`McpServer`] serves.
fn request_metadata(context: &RequestContext<RoleServer>) -> RequestMetadata {
    #[cfg(feature = "http-server")]
    if let Some(parts) = context.extensions.get::<axum::http::request::Parts>() {
        return RequestMetadata::http(
            parts
                .headers
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_bytes()))
                .collect(),
        );
    }
    #[cfg(not(feature = "http-server"))]
    let _ = context;
    RequestMetadata::stdio()
}
