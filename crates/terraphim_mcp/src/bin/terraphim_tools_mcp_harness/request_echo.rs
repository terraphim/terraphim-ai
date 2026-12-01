//! The harness's `--request-echo` mode: one tool, `request_echo`, that
//! answers with the [`RequestMetadata`](terraphim_tools::RequestMetadata) of
//! its own call, so a test sees what a tool sees over a real transport.
//! `tests/request_metadata.rs` serves the same tool over streamable HTTP.

use async_trait::async_trait;
use serde_json::{Value, json};
use terraphim_tools::{
    Tool, ToolAnnotations, ToolContext, ToolOutput, ToolResult, ToolSpec, Transport,
};

/// The tool's name.
pub const NAME: &str = "request_echo";

/// The capability the tool needs; whoever serves it grants it.
pub const CAPABILITY: &str = "terraphim.harness.request.read";

/// Answers with its call's request metadata as structured content:
/// `transport` (`"stdio"`, `"http"` or `null` without metadata), `headers`
/// (an object of lower-case name to its values as text, `null` without HTTP
/// headers) and `bearer` (the bearer token, or `null`).
pub struct RequestEcho(ToolSpec);

impl RequestEcho {
    pub fn new() -> Self {
        Self(ToolSpec::new(
            NAME,
            "Request echo",
            "The transport and HTTP headers of this call",
            json!({"type": "object", "properties": {}}),
            ToolAnnotations::READ_ONLY_CLOSED,
            CAPABILITY,
        ))
    }
}

#[async_trait]
impl Tool for RequestEcho {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    async fn call(&self, _args: Value, ctx: &ToolContext) -> ToolResult {
        let request = ctx.request();
        let transport = request.map(|request| match request.transport() {
            Transport::Stdio => "stdio",
            Transport::Http => "http",
            _ => "other",
        });
        let headers = request
            .and_then(|request| request.http_headers())
            .map(|headers| {
                let mut object = serde_json::Map::new();
                for (name, value) in headers.iter() {
                    let values = object
                        .entry(name.to_owned())
                        .or_insert_with(|| Value::Array(Vec::new()));
                    if let Value::Array(values) = values {
                        values.push(Value::String(String::from_utf8_lossy(value).into_owned()));
                    }
                }
                Value::Object(object)
            });
        Ok(ToolOutput::structured(json!({
            "transport": transport,
            "headers": headers,
            "bearer": request.and_then(|request| request.bearer_token()),
        })))
    }
}
