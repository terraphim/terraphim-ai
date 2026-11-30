//! Resources a host serves beside the registry's tools.
//!
//! A host that has documents to expose implements [`ResourceProvider`] and
//! passes it to [`McpServerBuilder::resources`](super::McpServerBuilder::resources).
//! The server then advertises the `resources` capability and answers
//! `resources/list` and `resources/read` from the provider. The types here
//! are this crate's own, so a host never sees rmcp's resource model.

use async_trait::async_trait;
pub use terraphim_tools::ResourceText;

/// One entry of `resources/list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceInfo {
    /// The URI a client passes to `resources/read`.
    pub uri: String,
    /// `name`, the resource's identifier for display when there is no title.
    pub name: String,
    /// `title`, a human-readable name.
    pub title: Option<String>,
    /// `description`.
    pub description: Option<String>,
    /// `mimeType`.
    pub mime_type: Option<String>,
}

impl ResourceInfo {
    /// A resource with a URI and a name, nothing else.
    pub fn new(uri: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            uri: uri.into(),
            name: name.into(),
            title: None,
            description: None,
            mime_type: None,
        }
    }

    /// Set the title.
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Set the description.
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Set the MIME type.
    pub fn with_mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.mime_type = Some(mime_type.into());
        self
    }
}

/// One page of `resources/list`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourcePage {
    /// The resources on this page, in order.
    pub resources: Vec<ResourceInfo>,
    /// `nextCursor`: the opaque cursor of the next page, `None` on the last.
    pub next_cursor: Option<String>,
}

impl ResourcePage {
    /// The last (or only) page.
    pub fn new(resources: Vec<ResourceInfo>) -> Self {
        Self {
            resources,
            next_cursor: None,
        }
    }

    /// Set the cursor of the next page.
    pub fn with_next_cursor(mut self, cursor: impl Into<String>) -> Self {
        self.next_cursor = Some(cursor.into());
        self
    }
}

/// A resource request failed. The server returns it as a JSON-RPC error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResourceError {
    /// No resource has this URI: MCP's resource-not-found error (-32002, or
    /// -32602 for peers on protocol 2026-07-28 or later).
    #[error("{0}")]
    NotFound(String),
    /// The URI or cursor was malformed: invalid params (-32602).
    #[error("{0}")]
    InvalidParams(String),
    /// The provider failed: internal error (-32603).
    #[error("{0}")]
    Internal(String),
}

/// Lists and reads a host's resources.
///
/// Every session of the server shares the one provider, so it is `Send +
/// Sync` and keeps any per-listing state (for example documents it has
/// advertised) behind its own lock.
#[async_trait]
pub trait ResourceProvider: Send + Sync {
    /// One page of resources. `cursor` is the `cursor` the client sent: `None`
    /// for the first page, otherwise a [`ResourcePage::next_cursor`] this
    /// provider returned earlier.
    async fn list(&self, cursor: Option<&str>) -> Result<ResourcePage, ResourceError>;

    /// The contents of the resource at `uri`, usually one item.
    async fn read(&self, uri: &str) -> Result<Vec<ResourceText>, ResourceError>;
}
