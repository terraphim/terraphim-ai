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
    /// `config.path`, for a host that mounts it beside its own routes.
    /// Cancelling `shutdown` ends every session.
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
        axum::Router::new().nest_service(&config.path, service)
    }

    /// Serve the streamable HTTP endpoint on `listener` until `shutdown`
    /// completes, then end every session and return.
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
