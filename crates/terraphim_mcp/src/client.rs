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
    /// The server's streamable HTTP response to `initialize` was larger than
    /// the client's limit (`HttpClientConfig::max_json_response_size`), so
    /// the client stopped reading it and did not connect.
    #[error("MCP handshake with `{label}` failed: the response exceeded {max_size} bytes")]
    ResponseTooLarge {
        /// The server's label.
        label: String,
        /// The limit it exceeded, in bytes.
        max_size: usize,
    },
    /// A header of the client's `HttpClientConfig` is not a valid HTTP header.
    #[error("invalid HTTP header `{name}` for `{label}`: {message}")]
    InvalidHeader {
        /// The server's label.
        label: String,
        /// The header's name.
        name: String,
        /// Why.
        message: String,
    },
    /// Registering a tool failed, for example its name is taken.
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

type Connection = RunningService<RoleClient, ()>;

/// Settings of a streamable HTTP client connection
/// ([`McpClient::connect_http_with`]).
///
/// The default keeps every rmcp default. Read
/// [`HttpClientConfig::max_json_response_size`] of
/// `HttpClientConfig::default()` (or
/// [`HttpClientConfig::DEFAULT_MAX_JSON_RESPONSE_SIZE`]) for the response
/// size limit a client gets without configuring one. `Debug` shows the
/// names of the extra headers but neither their values nor the bearer token.
#[cfg(feature = "http-client")]
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HttpClientConfig {
    /// The most bytes one complete JSON response body may have, checked
    /// before decoding (the `initialize` response included). A larger
    /// response fails the request, and the client stops reading it. Default:
    /// [`HttpClientConfig::DEFAULT_MAX_JSON_RESPONSE_SIZE`].
    pub max_json_response_size: usize,
    /// Sent as `Authorization: Bearer <token>` with every request (the token
    /// without the `Bearer ` prefix). Default: none.
    pub bearer_token: Option<String>,
    /// Extra headers sent with every request, as `(name, value)`; a later
    /// header of the same name (without regard to case) replaces an earlier
    /// one. Headers the transport sets itself (such as `Mcp-Session-Id` or
    /// `Accept`) are refused when a request is sent. Default: none.
    pub headers: Vec<(String, String)>,
}

#[cfg(feature = "http-client")]
impl HttpClientConfig {
    /// rmcp's default limit on a JSON response body: 16 MiB. A test in this
    /// crate checks it still equals rmcp's own default.
    pub const DEFAULT_MAX_JSON_RESPONSE_SIZE: usize = 16 * 1024 * 1024;

    /// The default configuration.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set [`HttpClientConfig::max_json_response_size`].
    pub fn with_max_json_response_size(mut self, bytes: usize) -> Self {
        self.max_json_response_size = bytes;
        self
    }

    /// Set [`HttpClientConfig::bearer_token`].
    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer_token = Some(token.into());
        self
    }

    /// Add one of [`HttpClientConfig::headers`].
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    fn into_rmcp(
        self,
        label: &str,
        url: String,
    ) -> Result<
        rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig,
        ClientError,
    > {
        let invalid = |name: &str, message: String| ClientError::InvalidHeader {
            label: label.to_owned(),
            name: name.to_owned(),
            message,
        };
        let mut headers = std::collections::HashMap::with_capacity(self.headers.len());
        for (name, value) in &self.headers {
            let header_name = http::HeaderName::try_from(name.as_str())
                .map_err(|e| invalid(name, e.to_string()))?;
            let header_value = http::HeaderValue::try_from(value.as_str())
                .map_err(|e| invalid(name, e.to_string()))?;
            headers.insert(header_name, header_value);
        }
        let mut config =
            rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig::with_uri(
                url,
            )
            .custom_headers(headers)
            .max_json_response_size(self.max_json_response_size);
        if let Some(token) = self.bearer_token {
            config = config.auth_header(token);
        }
        Ok(config)
    }
}

#[cfg(feature = "http-client")]
impl Default for HttpClientConfig {
    fn default() -> Self {
        Self {
            max_json_response_size: Self::DEFAULT_MAX_JSON_RESPONSE_SIZE,
            bearer_token: None,
            headers: Vec::new(),
        }
    }
}

#[cfg(feature = "http-client")]
impl std::fmt::Debug for HttpClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpClientConfig")
            .field("max_json_response_size", &self.max_json_response_size)
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// The response size limit `error` reports exceeding, if that is why the
/// streamable HTTP handshake failed.
#[cfg(feature = "http-client")]
fn response_limit(error: &rmcp::service::ClientInitializeError) -> Option<usize> {
    use rmcp::service::ClientInitializeError;
    use rmcp::transport::streamable_http_client::StreamableHttpError;
    match error {
        ClientInitializeError::TransportError { error, .. } => {
            let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error.error.as_ref());
            while let Some(current) = source {
                if let Some(StreamableHttpError::<reqwest::Error>::ResponseBodyTooLarge {
                    max_size,
                }) = current.downcast_ref()
                {
                    return Some(*max_size);
                }
                source = current.source();
            }
            None
        }
        ClientInitializeError::LegacyFallbackFailed { discover, fallback } => {
            response_limit(discover).or_else(|| response_limit(fallback))
        }
        _ => None,
    }
}

#[cfg(all(test, feature = "http-client"))]
mod tests {
    use super::*;

    #[test]
    fn the_default_limit_is_rmcps() {
        let rmcp_default =
            rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig::default();
        assert_eq!(
            HttpClientConfig::DEFAULT_MAX_JSON_RESPONSE_SIZE,
            rmcp_default.max_json_response_size
        );
        assert_eq!(
            HttpClientConfig::default().max_json_response_size,
            rmcp_default.max_json_response_size
        );
    }

    #[test]
    fn the_config_reaches_rmcp() {
        let config = HttpClientConfig::new()
            .with_max_json_response_size(1024)
            .with_bearer_token("tok")
            .with_header("X-Tenant", "acme");
        let shown = format!("{config:?}");
        assert!(!shown.contains("\"tok\""), "{shown}");
        assert!(!shown.contains("acme"), "{shown}");
        assert!(shown.contains("X-Tenant"), "{shown}");
        let rmcp = config
            .into_rmcp("t", "http://127.0.0.1:1/mcp".into())
            .unwrap();
        assert_eq!(rmcp.max_json_response_size, 1024);
        assert_eq!(rmcp.auth_header.as_deref(), Some("tok"));
        assert_eq!(
            rmcp.custom_headers
                .get(&http::HeaderName::from_static("x-tenant"))
                .unwrap(),
            "acme"
        );
        assert_eq!(&*rmcp.uri, "http://127.0.0.1:1/mcp");
    }

    #[test]
    fn an_invalid_header_is_refused() {
        let error = HttpClientConfig::new()
            .with_header("bad name", "v")
            .into_rmcp("t", "http://127.0.0.1:1/mcp".into())
            .unwrap_err();
        assert!(
            matches!(&error, ClientError::InvalidHeader { name, .. } if name == "bad name"),
            "{error}"
        );
        let error = HttpClientConfig::new()
            .with_header("x-ok", "line\nbreak")
            .into_rmcp("t", "http://127.0.0.1:1/mcp".into())
            .unwrap_err();
        assert!(
            matches!(error, ClientError::InvalidHeader { .. }),
            "{error}"
        );
    }
}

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
    /// `http://127.0.0.1:8080/mcp`, with the default [`HttpClientConfig`].
    #[cfg(feature = "http-client")]
    pub async fn connect_http(
        label: impl Into<String>,
        url: impl Into<String>,
    ) -> Result<Self, ClientError> {
        Self::connect_http_with(label, url, HttpClientConfig::default()).await
    }

    /// Connect to a streamable HTTP MCP endpoint with `config`: its bearer
    /// token, extra headers and response size limit apply to every request
    /// of the session, the `initialize` handshake included.
    #[cfg(feature = "http-client")]
    pub async fn connect_http_with(
        label: impl Into<String>,
        url: impl Into<String>,
        config: HttpClientConfig,
    ) -> Result<Self, ClientError> {
        let label = label.into();
        let url: String = url.into();
        let rmcp_config = config.into_rmcp(&label, url)?;
        let transport = rmcp::transport::StreamableHttpClientTransport::from_config(rmcp_config);
        Self::connect(label, transport).await
    }

    async fn connect<T, E, A>(label: String, transport: T) -> Result<Self, ClientError>
    where
        T: rmcp::transport::IntoTransport<RoleClient, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        let connection = ().serve(transport).await.map_err(|e| {
            #[cfg(feature = "http-client")]
            if let Some(max_size) = response_limit(&e) {
                return ClientError::ResponseTooLarge {
                    label: label.clone(),
                    max_size,
                };
            }
            ClientError::Handshake {
                label: label.clone(),
                message: e.to_string(),
            }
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
