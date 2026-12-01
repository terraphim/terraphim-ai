//! The streamable HTTP transport, served by axum.

use std::future::Future;
use std::sync::Arc;

use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio_util::sync::CancellationToken;

use super::{McpServer, ServeError};

/// Streamable HTTP settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpConfig {
    /// Where the MCP endpoint is mounted. Default: `/mcp`.
    pub path: String,
    /// `Host` values the server accepts (hostnames or `host:port`), which
    /// guards a local server against DNS rebinding. Default: the loopback
    /// names `localhost`, `127.0.0.1` and `::1`. A public deployment lists
    /// its own hostnames.
    pub allowed_hosts: Vec<String>,
    /// Browser `Origin` values the server accepts, with scheme (for example
    /// `http://localhost:*`). Empty, the default, accepts any origin.
    pub allowed_origins: Vec<String>,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            path: "/mcp".to_owned(),
            allowed_hosts: StreamableHttpServerConfig::default().allowed_hosts,
            allowed_origins: Vec::new(),
        }
    }
}

impl McpServer {
    /// An axum router serving this server's streamable HTTP endpoint at
    /// exactly `config.path` (a missing leading `/` is added), for a host
    /// that mounts it beside its own routes. Cancelling `shutdown` ends every
    /// session.
    ///
    /// The endpoint has no authentication: anyone who can reach it can call
    /// every tool the profile exposes, and all clients share one
    /// [`ToolContext`](terraphim_tools::ToolContext). The `Host` check only
    /// stops DNS rebinding. Bind to loopback, restrict the tools with a
    /// [`ToolProfile`](super::ToolProfile) and a [`ToolGate`](super::ToolGate),
    /// or put the router behind an authenticating layer. Tools see each
    /// request's headers through
    /// [`ToolContext::request`](terraphim_tools::ToolContext::request), so a
    /// tool can also check a caller's bearer token itself.
    pub fn http_router(self, config: &HttpConfig, shutdown: CancellationToken) -> axum::Router {
        let rmcp_config = StreamableHttpServerConfig::default()
            .with_allowed_hosts(config.allowed_hosts.clone())
            .with_allowed_origins(config.allowed_origins.clone())
            .with_cancellation_token(shutdown);
        let service = StreamableHttpService::new(
            move || Ok(self.clone()),
            Arc::new(LocalSessionManager::default()),
            rmcp_config,
        );
        let path = if config.path.starts_with('/') {
            config.path.clone()
        } else {
            format!("/{}", config.path)
        };
        axum::Router::new().route_service(&path, service)
    }

    /// Serve the streamable HTTP endpoint on `listener` until `shutdown`
    /// completes, then end every session and return. See
    /// [`McpServer::http_router`] for what the endpoint does not protect.
    pub async fn serve_http(
        self,
        listener: tokio::net::TcpListener,
        config: &HttpConfig,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), ServeError> {
        let token = CancellationToken::new();
        let router = self.http_router(config, token.child_token());
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                shutdown.await;
                token.cancel();
            })
            .await?;
        Ok(())
    }
}
