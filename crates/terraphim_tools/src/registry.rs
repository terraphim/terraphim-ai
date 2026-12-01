//! The [`Tool`] trait, the [`ToolContext`] tools run in, and the [`ToolRegistry`].

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use crate::request::RequestMetadata;
use crate::result::{ToolError, ToolResult};
use crate::spec::ToolSpec;
use crate::tools::autocomplete::AutocompleteState;

/// A callable tool.
#[async_trait]
pub trait Tool: Send + Sync {
    /// The tool's description.
    fn spec(&self) -> &ToolSpec;

    /// Run the tool. `args` is the JSON `arguments` object of the call
    /// (anything other than an object is treated as no arguments).
    async fn call(&self, args: Value, ctx: &ToolContext) -> ToolResult;
}

/// Shared state the tools run against, and the capabilities its caller holds.
///
/// Clones share state: an autocomplete index built through one clone is seen
/// by every other. A host creates one context per session (or per process)
/// and passes it to every call.
///
/// # Capability grants
///
/// [`ToolRegistry::call`] runs a tool only if the context grants the tool's
/// [`required_capability`](ToolSpec::required_capability), and otherwise
/// returns [`ToolError::PermissionDenied`]. The rule:
///
/// - A new context grants the built-in capabilities
///   ([`capability::BUILTIN`](crate::capability::BUILTIN)), so the built-in
///   tools run as they always have. A host narrows that with
///   [`ToolContext::with_grants`].
/// - Every other capability, in particular the one each imported external
///   MCP tool needs, is granted only explicitly, with
///   [`ToolContext::grant`] or [`ToolContext::with_grants`].
///
/// Grants are a value of the context, not shared state: granting on a clone
/// leaves the original unchanged. The context only records grants; deciding
/// them (terraphim-ai#3589) is the host's job.
///
/// # Cancellation
///
/// A host that can cancel a call (an MCP client's `notifications/cancelled`,
/// for example) runs it in a clone carrying the call's token
/// ([`ToolContext::with_cancellation`]). Cancellation is cooperative: the
/// call is not dropped, and a tool that cares checks
/// [`ToolContext::is_cancelled`] or awaits [`ToolContext::cancelled`] at the
/// points where stopping is safe. A context without a token is never
/// cancelled.
///
/// # Request metadata
///
/// A protocol edge attaches the [`RequestMetadata`] of each call it runs
/// ([`ToolContext::with_request`]): the transport the call arrived on and,
/// for HTTP, the request's headers. A tool reads it with
/// [`ToolContext::request`], for example to forward the caller's bearer
/// token or to refuse an anonymous remote write. A context made in-process,
/// not by a protocol edge, has none.
#[derive(Clone)]
pub struct ToolContext {
    pub(crate) autocomplete: Arc<RwLock<AutocompleteState>>,
    pub(crate) catalogue: Arc<Vec<terraphim_types::McpToolEntry>>,
    grants: Arc<BTreeSet<String>>,
    cancellation: Option<CancellationToken>,
    request: Option<RequestMetadata>,
    #[cfg(feature = "native")]
    pub(crate) native: crate::tools::native::NativeContext,
}

impl Default for ToolContext {
    fn default() -> Self {
        Self {
            autocomplete: Arc::default(),
            catalogue: Arc::default(),
            grants: Arc::new(
                crate::spec::capability::BUILTIN
                    .iter()
                    .map(|&capability| capability.to_owned())
                    .collect(),
            ),
            cancellation: None,
            request: None,
            #[cfg(feature = "native")]
            native: Default::default(),
        }
    }
}

impl ToolContext {
    /// A context with no configuration attached, granting the built-in
    /// capabilities. Enough for the `pure` tools.
    pub fn new() -> Self {
        Self::default()
    }

    /// Grant `capability` as well as those already granted.
    pub fn grant(mut self, capability: impl Into<String>) -> Self {
        Arc::make_mut(&mut self.grants).insert(capability.into());
        self
    }

    /// Grant exactly `capabilities`, replacing every earlier grant
    /// (including the built-in default). An empty set refuses every call.
    pub fn with_grants<I, S>(mut self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.grants = Arc::new(capabilities.into_iter().map(Into::into).collect());
        self
    }

    /// Whether `capability` is granted.
    pub fn is_granted(&self, capability: &str) -> bool {
        self.grants.contains(capability)
    }

    /// The granted capabilities, sorted.
    pub fn grants(&self) -> impl Iterator<Item = &str> {
        self.grants.iter().map(String::as_str)
    }

    /// This context, with `token` as the cancellation signal of the calls run
    /// in it. Replaces any earlier token.
    pub fn with_cancellation(mut self, token: CancellationToken) -> Self {
        self.cancellation = Some(token);
        self
    }

    /// Whether the caller has cancelled the call. Always `false` without a
    /// cancellation token.
    pub fn is_cancelled(&self) -> bool {
        self.cancellation
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
    }

    /// Completes when the caller cancels the call; never completes without a
    /// cancellation token. For `tokio::select!` against the tool's own work.
    pub async fn cancelled(&self) {
        match &self.cancellation {
            Some(token) => token.cancelled().await,
            None => std::future::pending().await,
        }
    }

    /// This context, with `request` as the metadata of the calls run in it.
    /// Replaces any earlier metadata.
    pub fn with_request(mut self, request: RequestMetadata) -> Self {
        self.request = Some(request);
        self
    }

    /// The metadata of the call: its transport and, for HTTP, its headers.
    /// `None` when the call did not come through a protocol edge.
    pub fn request(&self) -> Option<&RequestMetadata> {
        self.request.as_ref()
    }

    /// `Ok(())` if the context grants the capability `spec` needs, else
    /// [`ToolError::PermissionDenied`]. [`ToolRegistry::call`] checks this
    /// before every call; a [`Tool`] that forwards calls outside this process
    /// checks it again inside [`Tool::call`].
    pub fn authorise(&self, spec: &ToolSpec) -> Result<(), ToolError> {
        if self.is_granted(&spec.required_capability) {
            Ok(())
        } else {
            Err(ToolError::PermissionDenied {
                tool: spec.name.clone(),
                capability: spec.required_capability.clone(),
            })
        }
    }
}

impl std::fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolContext")
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}

/// A boxed, sendable future, the return type of a [`BuiltinTool`] function.
pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The call function of a built-in tool.
pub(crate) type CallFn = for<'a> fn(Value, &'a ToolContext) -> BoxFuture<'a, ToolResult>;

/// A tool defined by a spec and a plain async function.
pub(crate) struct BuiltinTool {
    spec: ToolSpec,
    call: CallFn,
}

impl BuiltinTool {
    pub(crate) fn new(spec: ToolSpec, call: CallFn) -> Self {
        Self { spec, call }
    }
}

#[async_trait]
impl Tool for BuiltinTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        (self.call)(args, ctx).await
    }
}

/// Wrap `async fn f(Value, &ToolContext) -> ToolResult` as a [`BuiltinTool`].
macro_rules! builtin {
    ($spec:expr, $f:path) => {{
        fn call<'a>(
            args: serde_json::Value,
            ctx: &'a $crate::registry::ToolContext,
        ) -> $crate::registry::BoxFuture<'a, $crate::result::ToolResult> {
            Box::pin($f(args, ctx))
        }
        $crate::registry::BuiltinTool::new($spec, call)
    }};
}
pub(crate) use builtin;

/// Registration failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// A tool with this name is already registered.
    #[error("a tool named `{0}` is already registered")]
    Duplicate(String),
}

/// An ordered set of tools, keyed by name.
///
/// [`ToolRegistry::list`] returns tools in registration order, so a host's
/// `tools/list` is stable. [`ToolRegistry::call`] is the only way to run a
/// registered tool, and it enforces the context's capability grants (see
/// [`ToolContext`]); the registry hands out specs, never the tools.
#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: Vec<Arc<dyn Tool>>,
    by_name: HashMap<String, usize>,
}

impl ToolRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// A registry holding every built-in tool this build supports, in the
    /// order terraphim-clients' `terraphim_mcp_server` listed them. With only
    /// the `pure` feature, the subset that builds for wasm32.
    pub fn with_builtin_tools() -> Self {
        let mut registry = Self::new();
        for tool in crate::tools::builtin_tools() {
            registry
                .register_arc(tool)
                .expect("built-in tool names are unique");
        }
        registry
    }

    /// Add a tool. Fails if its name is taken.
    pub fn register(&mut self, tool: impl Tool + 'static) -> Result<(), RegistryError> {
        self.register_arc(Arc::new(tool))
    }

    /// Add a shared tool. Fails if its name is taken.
    pub fn register_arc(&mut self, tool: Arc<dyn Tool>) -> Result<(), RegistryError> {
        let name = tool.spec().name.clone();
        if self.by_name.contains_key(&name) {
            return Err(RegistryError::Duplicate(name));
        }
        self.by_name.insert(name, self.tools.len());
        self.tools.push(tool);
        Ok(())
    }

    /// Every tool's spec, in registration order.
    pub fn list(&self) -> Vec<&ToolSpec> {
        self.tools.iter().map(|tool| tool.spec()).collect()
    }

    fn get(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.by_name.get(name).map(|&index| &self.tools[index])
    }

    /// The spec of the tool with this name.
    pub fn spec(&self, name: &str) -> Option<&ToolSpec> {
        self.get(name).map(|tool| tool.spec())
    }

    /// Whether a tool with this name is registered.
    pub fn contains(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    /// Number of registered tools.
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Whether no tool is registered.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Call a tool by name. [`ToolError::NotFound`] if it is not registered;
    /// [`ToolError::PermissionDenied`] (and the tool does not run) if `ctx`
    /// does not grant its [`required_capability`](ToolSpec::required_capability).
    pub async fn call(&self, name: &str, args: Value, ctx: &ToolContext) -> ToolResult {
        let tool = self
            .get(name)
            .ok_or_else(|| ToolError::NotFound(name.to_owned()))?;
        ctx.authorise(tool.spec())?;
        tool.call(args, ctx).await
    }
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.tools.iter().map(|tool| &tool.spec().name))
            .finish()
    }
}
