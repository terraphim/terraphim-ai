//! The [`Tool`] trait, the [`ToolContext`] tools run in, and the [`ToolRegistry`].

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::RwLock;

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

/// Shared state the tools run against.
///
/// Clones share state: an autocomplete index built through one clone is seen
/// by every other. A host creates one context per session (or per process)
/// and passes it to every call.
#[derive(Clone, Default)]
pub struct ToolContext {
    pub(crate) autocomplete: Arc<RwLock<AutocompleteState>>,
    pub(crate) catalogue: Arc<Vec<terraphim_types::McpToolEntry>>,
    #[cfg(feature = "native")]
    pub(crate) native: crate::tools::native::NativeContext,
}

impl ToolContext {
    /// A context with no configuration attached. Enough for the `pure` tools.
    pub fn new() -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolContext").finish_non_exhaustive()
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
/// `tools/list` is stable.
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

    /// The tool with this name.
    pub fn get(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.by_name.get(name).map(|&index| &self.tools[index])
    }

    /// Number of registered tools.
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Whether no tool is registered.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Call a tool by name. [`ToolError::NotFound`] if it is not registered.
    pub async fn call(&self, name: &str, args: Value, ctx: &ToolContext) -> ToolResult {
        match self.get(name) {
            Some(tool) => tool.call(args, ctx).await,
            None => Err(ToolError::NotFound(name.to_owned())),
        }
    }
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.tools.iter().map(|tool| &tool.spec().name))
            .finish()
    }
}
