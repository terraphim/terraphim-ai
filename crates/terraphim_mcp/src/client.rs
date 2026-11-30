//! An MCP client that imports an external server's tools into a
//! [`ToolRegistry`].
//!
//! [`McpClient`] connects to one external MCP server. [`McpClient::register_tools`]
//! adds each of the server's tools to a registry as a tool that forwards
//! `tools/call` to the server. Hosts then call external and built-in tools
//! the same way, through the registry.
//!
//! An external tool is untrusted, so its [`ToolSpec`] ignores the hints the
//! server sends and is always marked open-world, not read-only, possibly
//! destructive and not idempotent ([`EXTERNAL_ANNOTATIONS`]). Its
//! [`required_capability`](ToolSpec::required_capability) is
//! [`external_capability`] of the server's label. No [`ToolContext`] grants
//! it by default: [`ToolRegistry::call`] refuses the call with
//! [`ToolError::PermissionDenied`] until the host grants it with
//! [`ToolContext::grant`] (the decision belongs to the capability plane,
//! terraphim-ai#3589). The forwarding tool checks the grant again itself
//! before it sends `tools/call` upstream.
//!
//! The connection stays open while the client or any tool it registered is
//! alive; dropping the last of them closes it (and ends a spawned server).

use std::sync::Arc;

use async_trait::async_trait;
use rmcp::model::CallToolRequestParams;
use rmcp::service::{RunningService, ServiceError};
use rmcp::{ErrorData, RoleClient, ServiceExt};
use schemars::Schema;
use serde_json::Value;
use terraphim_tools::{
    RegistryError, Tool, ToolAnnotations, ToolContext, ToolError, ToolRegistry, ToolResult,
    ToolSpec,
};

use crate::convert;

/// The prefix of every external tool's capability.
pub const EXTERNAL_CAPABILITY_PREFIX: &str = "terraphim.mcp.external.";

/// The hints every external tool carries, whatever its server claims: the
/// MCP specification says clients must not trust annotations from untrusted
/// servers, so the registry assumes the worst.
pub const EXTERNAL_ANNOTATIONS: ToolAnnotations = ToolAnnotations {
    read_only: false,
    destructive: true,
    idempotent: false,
    open_world: true,
};

/// The capability needed to call a tool of the external server `label`.
pub fn external_capability(label: &str) -> String {
    format!("{EXTERNAL_CAPABILITY_PREFIX}{label}")
}

/// A client operation failed.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The server process could not be started.
    #[error("failed to start the MCP server: {0}")]
    Spawn(#[source] std::io::Error),
    /// The `initialize` handshake failed.
    #[error("MCP handshake with `{label}` failed: {message}")]
    Handshake {
        /// The server's label.
        label: String,
        /// Why.
        message: String,
    },
    /// A request to the server failed.
    #[error("MCP request to `{label}` failed: {message}")]
    Request {
        /// The server's label.
        label: String,
        /// Why.
        message: String,
    },
    /// The server listed a tool whose input schema is not a JSON Schema.
    #[error("tool `{tool}` of `{label}` has an invalid input schema: {message}")]
    InvalidSchema {
        /// The server's label.
        label: String,
        /// The tool's name on the server.
        tool: String,
        /// Why.
        message: String,
    },
    /// Registering a tool failed, for example its name is taken.
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

type Connection = RunningService<RoleClient, ()>;

/// A connection to one external MCP server.
pub struct McpClient {
    label: String,
    connection: Arc<Connection>,
}

impl std::fmt::Debug for McpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpClient")
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

impl McpClient {
    /// Spawn `command` and talk MCP over its stdin and stdout. `label` names
    /// the server in errors and in the capability its tools need. The child
    /// is killed when the connection closes.
    pub async fn spawn(
        label: impl Into<String>,
        command: tokio::process::Command,
    ) -> Result<Self, ClientError> {
        let transport =
            rmcp::transport::TokioChildProcess::new(command).map_err(ClientError::Spawn)?;
        Self::connect(label.into(), transport).await
    }

    /// Connect to a streamable HTTP MCP endpoint, such as
    /// `http://127.0.0.1:8080/mcp`.
    #[cfg(feature = "http-client")]
    pub async fn connect_http(
        label: impl Into<String>,
        url: impl Into<String>,
    ) -> Result<Self, ClientError> {
        let url: String = url.into();
        let transport =
            rmcp::transport::StreamableHttpClientTransport::from_uri(Arc::<str>::from(url));
        Self::connect(label.into(), transport).await
    }

    async fn connect<T, E, A>(label: String, transport: T) -> Result<Self, ClientError>
    where
        T: rmcp::transport::IntoTransport<RoleClient, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        let connection =
            ().serve(transport)
                .await
                .map_err(|e| ClientError::Handshake {
                    label: label.clone(),
                    message: e.to_string(),
                })?;
        Ok(Self {
            label,
            connection: Arc::new(connection),
        })
    }

    /// The label this client was created with.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The server's `serverInfo.name` from `initialize`.
    pub fn server_name(&self) -> Option<String> {
        self.connection
            .peer_info()
            .and_then(|info| info.server_info.as_ref().map(|server| server.name.clone()))
    }

    /// Every tool the server lists, as registry specs named `prefix` plus
    /// the server's tool name.
    pub async fn tool_specs(&self, prefix: &str) -> Result<Vec<ToolSpec>, ClientError> {
        Ok(self
            .remote_tools(prefix)
            .await?
            .into_iter()
            .map(|tool| tool.spec)
            .collect())
    }

    /// Register every tool the server lists into `registry`, named `prefix`
    /// plus the server's tool name (an empty prefix keeps the names). Returns
    /// the registered names, in the server's order. Registration is all or
    /// nothing: if any name is already taken (or the server lists a name
    /// twice), nothing is registered and the error names it.
    pub async fn register_tools(
        &self,
        registry: &mut ToolRegistry,
        prefix: &str,
    ) -> Result<Vec<String>, ClientError> {
        let tools = self.remote_tools(prefix).await?;
        let mut names: Vec<String> = Vec::with_capacity(tools.len());
        for tool in &tools {
            let name = &tool.spec.name;
            if registry.contains(name) || names.contains(name) {
                return Err(RegistryError::Duplicate(name.clone()).into());
            }
            names.push(name.clone());
        }
        for tool in tools {
            registry
                .register(tool)
                .expect("names were checked free above");
        }
        Ok(names)
    }

    async fn remote_tools(&self, prefix: &str) -> Result<Vec<RemoteTool>, ClientError> {
        let tools = self
            .connection
            .list_all_tools()
            .await
            .map_err(|e| ClientError::Request {
                label: self.label.clone(),
                message: e.to_string(),
            })?;
        let capability = external_capability(&self.label);
        tools
            .into_iter()
            .map(|tool| {
                let to_schema = |object: &rmcp::model::JsonObject| {
                    Schema::try_from(Value::Object(object.clone())).map_err(|e| {
                        ClientError::InvalidSchema {
                            label: self.label.clone(),
                            tool: tool.name.to_string(),
                            message: e.to_string(),
                        }
                    })
                };
                let schema = to_schema(&tool.input_schema)?;
                let output_schema = tool.output_schema.as_deref().map(to_schema).transpose()?;
                let spec = ToolSpec {
                    name: format!("{prefix}{}", tool.name),
                    title: tool.title.clone(),
                    description: tool.description.as_deref().unwrap_or_default().to_owned(),
                    input_schema: schema,
                    output_schema,
                    annotations: EXTERNAL_ANNOTATIONS,
                    required_capability: capability.clone(),
                };
                Ok(RemoteTool {
                    spec,
                    remote_name: tool.name.to_string(),
                    label: self.label.clone(),
                    connection: Arc::clone(&self.connection),
                })
            })
            .collect()
    }
}

/// A tool of an external MCP server, forwarding calls to it.
struct RemoteTool {
    spec: ToolSpec,
    remote_name: String,
    label: String,
    connection: Arc<Connection>,
}

#[async_trait]
impl Tool for RemoteTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        // The registry has checked already; checked again so nothing reaches
        // the external server without the grant, whatever the call path.
        ctx.authorise(&self.spec)?;
        let mut params = CallToolRequestParams::new(self.remote_name.clone());
        if let Value::Object(arguments) = args {
            params = params.with_arguments(arguments);
        }
        match self.connection.call_tool(params).await {
            Ok(result) => Ok(convert::result_to_output(result)),
            Err(ServiceError::McpError(error)) => Err(remote_error(&self.spec.name, error)),
            Err(error) => Err(ToolError::Internal(format!(
                "MCP server `{}` failed: {error}",
                self.label
            ))),
        }
    }
}

/// A JSON-RPC error from the external server as the registry error with the
/// same meaning.
fn remote_error(name: &str, error: ErrorData) -> ToolError {
    match error.code {
        rmcp::model::ErrorCode::INVALID_PARAMS => ToolError::InvalidParams(error.message.into()),
        rmcp::model::ErrorCode::METHOD_NOT_FOUND => ToolError::NotFound(name.to_owned()),
        _ => ToolError::Internal(error.message.into()),
    }
}
