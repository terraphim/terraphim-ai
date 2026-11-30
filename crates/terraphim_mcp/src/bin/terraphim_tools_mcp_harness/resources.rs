//! The harness's `--resources-dir` mode: the files of one directory served
//! through the protocol-free extension points, the way a host such as
//! terraphim-clients' `terraphim_mcp_server` serves its documents and its
//! `agent_*` tools without importing rmcp.
//!
//! - [`DirectoryResources`]: a [`ResourceProvider`] over the directory's
//!   regular files, sorted by name, as `harness://<file name>`, paged by an
//!   offset cursor.
//! - `resource_stat`: a tool with an output schema and structured results.
//! - `resource_wait`: a tool that waits for a file to appear and stops when
//!   the client cancels the call. rmcp sends no response to a cancelled
//!   request, so the tool leaves `<file name>.cancelled` beside the file it
//!   waited for, which makes the cancellation observable.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use terraphim_mcp::server::{
    ResourceError, ResourceInfo, ResourcePage, ResourceProvider, ResourceText,
};
use terraphim_tools::{Tool, ToolAnnotations, ToolContext, ToolError, ToolOutput, ToolSpec};

/// The URI scheme of the directory's files.
const SCHEME: &str = "harness://";

/// The capability the two tools need; the harness grants it.
pub const CAPABILITY: &str = "terraphim.harness.resources.read";

/// The names of the tools [`tools`] returns, which `tools/list` annotates.
pub const TOOL_NAMES: [&str; 2] = ["resource_stat", "resource_wait"];

/// The directory and how to page it, shared by the provider and the tools.
#[derive(Debug, Clone)]
pub struct Directory {
    root: Arc<PathBuf>,
    page_size: usize,
}

impl Directory {
    pub fn new(root: PathBuf, page_size: usize) -> Self {
        Self {
            root: Arc::new(root),
            page_size: page_size.max(1),
        }
    }

    /// The file a `harness://` URI names. Only plain file names are
    /// accepted, so a URI cannot reach outside the directory.
    fn resolve(&self, uri: &str) -> Result<(String, PathBuf), ResourceError> {
        let name = uri
            .strip_prefix(SCHEME)
            .ok_or_else(|| ResourceError::InvalidParams(format!("not a {SCHEME} URI: {uri}")))?;
        let plain = Path::new(name)
            .file_name()
            .is_some_and(|file_name| file_name == name);
        if !plain || name.starts_with('.') {
            return Err(ResourceError::InvalidParams(format!(
                "not a file name: {name}"
            )));
        }
        Ok((name.to_owned(), self.root.join(name)))
    }

    async fn names(&self) -> Result<Vec<String>, ResourceError> {
        let mut entries = tokio::fs::read_dir(self.root.as_path())
            .await
            .map_err(|e| ResourceError::Internal(e.to_string()))?;
        let mut names = Vec::new();
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|e| ResourceError::Internal(e.to_string()))?
        {
            let is_file = entry.file_type().await.is_ok_and(|kind| kind.is_file());
            if let (true, Some(name)) = (is_file, entry.file_name().to_str())
                && !name.starts_with('.')
            {
                names.push(name.to_owned());
            }
        }
        names.sort();
        Ok(names)
    }
}

fn mime_type(name: &str) -> &'static str {
    if name.ends_with(".md") {
        "text/markdown"
    } else {
        "text/plain"
    }
}

/// The directory's files as MCP resources.
pub struct DirectoryResources(pub Directory);

#[async_trait]
impl ResourceProvider for DirectoryResources {
    async fn list(&self, cursor: Option<&str>) -> Result<ResourcePage, ResourceError> {
        let offset = match cursor {
            None => 0,
            Some(cursor) => cursor
                .parse::<usize>()
                .map_err(|_| ResourceError::InvalidParams(format!("bad cursor: {cursor}")))?,
        };
        let names = self.0.names().await?;
        let end = names.len().min(offset.saturating_add(self.0.page_size));
        let resources = names
            .get(offset..end)
            .unwrap_or_default()
            .iter()
            .map(|name| {
                ResourceInfo::new(format!("{SCHEME}{name}"), name.clone())
                    .with_mime_type(mime_type(name))
            })
            .collect();
        let page = ResourcePage::new(resources);
        Ok(if end < names.len() {
            page.with_next_cursor(end.to_string())
        } else {
            page
        })
    }

    async fn read(&self, uri: &str) -> Result<Vec<ResourceText>, ResourceError> {
        let (name, path) = self.0.resolve(uri)?;
        let text = match tokio::fs::read_to_string(&path).await {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(ResourceError::NotFound(format!("no such resource: {uri}")));
            }
            Err(e) => return Err(ResourceError::Internal(e.to_string())),
        };
        Ok(vec![ResourceText {
            uri: uri.to_owned(),
            mime_type: Some(mime_type(&name).to_owned()),
            text,
        }])
    }
}

fn uri_argument(args: &Value) -> Result<&str, ToolError> {
    args.get("uri")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidParams("missing string argument `uri`".to_owned()))
}

fn uri_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"uri": {"type": "string", "description": "A harness:// URI"}},
        "required": ["uri"],
        "additionalProperties": false
    })
}

fn resource_error(error: ResourceError) -> ToolError {
    match error {
        ResourceError::InvalidParams(message) => ToolError::InvalidParams(message),
        ResourceError::NotFound(message) | ResourceError::Internal(message) => {
            ToolError::Internal(message)
        }
    }
}

/// `resource_stat`: the size of one file, as structured content.
struct ResourceStat {
    spec: ToolSpec,
    directory: Directory,
}

#[async_trait]
impl Tool for ResourceStat {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let uri = uri_argument(&args)?;
        let (_, path) = self.directory.resolve(uri).map_err(resource_error)?;
        match tokio::fs::read_to_string(&path).await {
            Ok(text) => Ok(ToolOutput::structured(json!({
                "uri": uri,
                "bytes": text.len(),
                "lines": text.lines().count(),
            }))),
            Err(e) => Ok(ToolOutput::error_text(format!("cannot read {uri}: {e}"))),
        }
    }
}

/// `resource_wait`: waits until a file exists. When the client cancels the
/// call it writes `<file name>.cancelled` and stops with a tool-level error.
struct ResourceWait {
    spec: ToolSpec,
    directory: Directory,
}

#[async_trait]
impl Tool for ResourceWait {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let uri = uri_argument(&args)?;
        let (_, path) = self.directory.resolve(uri).map_err(resource_error)?;
        let appeared = async {
            while !tokio::fs::try_exists(&path).await.unwrap_or(false) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::select! {
            biased;
            _ = ctx.cancelled() => {
                let mut marker = path.into_os_string();
                marker.push(".cancelled");
                tokio::fs::write(&marker, uri)
                    .await
                    .map_err(|e| ToolError::Internal(e.to_string()))?;
                Ok(ToolOutput::error_text(format!("cancelled while waiting for {uri}")))
            }
            _ = appeared => Ok(ToolOutput::structured(json!({"uri": uri, "exists": true}))),
        }
    }
}

/// The two tools over `directory`.
pub fn tools(directory: &Directory) -> Vec<Arc<dyn Tool>> {
    let stat = ToolSpec::new(
        "resource_stat",
        "Resource size",
        "Size in bytes and lines of one harness:// resource",
        uri_input_schema(),
        ToolAnnotations::READ_ONLY_CLOSED,
        CAPABILITY,
    )
    .without_title()
    .with_output_schema(json!({
        "type": "object",
        "properties": {
            "uri": {"type": "string"},
            "bytes": {"type": "integer", "minimum": 0},
            "lines": {"type": "integer", "minimum": 0}
        },
        "required": ["uri", "bytes", "lines"],
        "additionalProperties": false
    }));
    let wait = ToolSpec::new(
        "resource_wait",
        "Wait for a resource",
        "Wait until a harness:// resource exists; stops when the call is cancelled",
        uri_input_schema(),
        ToolAnnotations::READ_ONLY_CLOSED,
        CAPABILITY,
    )
    .with_output_schema(json!({
        "type": "object",
        "properties": {"uri": {"type": "string"}, "exists": {"type": "boolean"}},
        "required": ["uri", "exists"]
    }));
    vec![
        Arc::new(ResourceStat {
            spec: stat,
            directory: directory.clone(),
        }),
        Arc::new(ResourceWait {
            spec: wait,
            directory: directory.clone(),
        }),
    ]
}
