//! What a tool call returns.
//!
//! [`ToolOutput`] serialises to the same JSON as an MCP `CallToolResult`
//! (`{"content":[...],"isError":bool,"structuredContent":{...}}`, the last
//! only for structured results), so the MCP edge can forward it
//! without reshaping and existing clients see identical results. The types
//! themselves are protocol-free.

use serde::Serialize;
use serde_json::Value;

/// A resource rendered as text: the body of an embedded resource in tool
/// output (for the built-in tools, a Terraphim document) and the contents a
/// host's resource provider returns for `resources/read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceText {
    /// The resource's URI; `terraphim://<document id>` for the built-in tools.
    pub uri: String,
    /// The MIME type. The built-in tools use `"text"`, matching the MCP
    /// server's resource contents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// The text.
    pub text: String,
}

/// One item of tool output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Content {
    /// Plain text.
    Text {
        /// The text.
        text: String,
    },
    /// A document embedded as a resource.
    Resource {
        /// The document.
        resource: ResourceText,
    },
}

impl Content {
    /// A text item.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    /// A text resource, with the `"text"` MIME type the MCP server used.
    pub fn resource(uri: impl Into<String>, text: impl Into<String>) -> Self {
        Self::Resource {
            resource: ResourceText {
                uri: uri.into(),
                mime_type: Some("text".to_owned()),
                text: text.into(),
            },
        }
    }

    /// The text of a [`Content::Text`] item.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text } => Some(text),
            Self::Resource { .. } => None,
        }
    }

    /// The resource of a [`Content::Resource`] item.
    pub fn as_resource(&self) -> Option<&ResourceText> {
        match self {
            Self::Resource { resource } => Some(resource),
            Self::Text { .. } => None,
        }
    }
}

/// A completed tool call. `is_error` marks a tool-level failure the model
/// should see, as opposed to a [`ToolError`], which is a protocol-level failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolOutput {
    /// Output items, in order.
    pub content: Vec<Content>,
    /// `Some(false)` on success and `Some(true)` on a tool-level error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// A JSON result for the caller to parse, valid against the tool's
    /// [`output_schema`](crate::ToolSpec::output_schema). Serialised as
    /// `structuredContent`; absent for the built-in tools.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
}

impl ToolOutput {
    /// A successful result.
    pub fn success(content: Vec<Content>) -> Self {
        Self {
            content,
            is_error: Some(false),
            structured_content: None,
        }
    }

    /// A successful structured result: `value` as the structured content and,
    /// for callers that read only `content`, its JSON text as the one text
    /// item (the shape MCP recommends for backwards compatibility).
    pub fn structured(value: Value) -> Self {
        Self {
            content: vec![Content::text(value.to_string())],
            is_error: Some(false),
            structured_content: Some(value),
        }
    }

    /// A tool-level error result.
    pub fn error(content: Vec<Content>) -> Self {
        Self {
            content,
            is_error: Some(true),
            structured_content: None,
        }
    }

    /// A tool-level error result with one text item.
    pub fn error_text(text: impl Into<String>) -> Self {
        Self::error(vec![Content::text(text)])
    }

    /// Whether this is a tool-level error.
    pub fn is_error(&self) -> bool {
        self.is_error == Some(true)
    }

    /// Every text item, in order.
    pub fn texts(&self) -> Vec<&str> {
        self.content.iter().filter_map(Content::as_text).collect()
    }
}

/// A protocol-level failure: the call could not be made at all.
///
/// The MCP edge maps these to JSON-RPC errors: `InvalidParams` to -32602,
/// `NotFound` to -32601, `PermissionDenied` to -32600 and `Internal` to -32603.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToolError {
    /// The arguments were missing or malformed.
    #[error("{0}")]
    InvalidParams(String),
    /// No tool with this name is registered.
    #[error("tool not found: {0}")]
    NotFound(String),
    /// The tool could not run, for example its service failed to start.
    #[error("{0}")]
    Internal(String),
    /// The caller's [`crate::ToolContext`] does not grant the capability the
    /// tool needs, so the tool did not run.
    #[error("permission denied: tool `{tool}` needs capability `{capability}`")]
    PermissionDenied {
        /// The tool's registry name.
        tool: String,
        /// The capability it needs.
        capability: String,
    },
}

/// The result of [`crate::Tool::call`].
pub type ToolResult = Result<ToolOutput, ToolError>;
