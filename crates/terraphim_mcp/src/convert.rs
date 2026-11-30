//! Projections between `terraphim_tools` types and rmcp's wire types.

use std::sync::Arc;

use rmcp::ErrorData;
use rmcp::model::{
    CallToolRequestMethod, CallToolResult, ContentBlock, EmbeddedResource, JsonObject,
    ResourceContents, Tool,
};
use serde_json::Value;
use terraphim_tools::{Content, ResourceText, ToolError, ToolOutput, ToolSpec};

/// A registry spec as an MCP tool: name, title, description and input
/// schema, plus the behavioural hints when `with_annotations` is set.
pub(crate) fn spec_to_tool(spec: &ToolSpec, with_annotations: bool) -> Tool {
    let schema: JsonObject = match spec.input_schema_json() {
        Value::Object(map) => map.clone(),
        // A boolean schema (`true` accepts anything) has no object form; MCP
        // needs an object, and the empty object accepts anything too.
        _ => JsonObject::new(),
    };
    let mut tool = Tool::new(
        spec.name.clone(),
        spec.description.clone(),
        Arc::new(schema),
    );
    tool.title = spec.title.clone();
    if with_annotations {
        let hints = spec.annotations;
        let mut annotations = rmcp::model::ToolAnnotations::new()
            .read_only(hints.read_only)
            .destructive(hints.destructive)
            .idempotent(hints.idempotent)
            .open_world(hints.open_world);
        annotations.title = spec.title.clone();
        tool.annotations = Some(annotations);
    }
    tool
}

/// A registry result as an MCP `CallToolResult`, or a JSON-RPC error.
///
/// A tool-level failure stays a result with `isError: true`. A [`ToolError`]
/// becomes the JSON-RPC error `terraphim_mcp_server` returned: invalid params
/// (-32602), method not found (-32601) or internal error (-32603).
pub(crate) fn output_to_result(
    result: Result<ToolOutput, ToolError>,
) -> Result<CallToolResult, ErrorData> {
    let output = result.map_err(tool_error_to_mcp)?;
    let content = output.content.into_iter().map(content_to_block).collect();
    let mut result = match output.is_error {
        Some(true) => CallToolResult::error(content),
        _ => CallToolResult::success(content),
    };
    result.is_error = output.is_error;
    Ok(result)
}

pub(crate) fn tool_error_to_mcp(error: ToolError) -> ErrorData {
    match error {
        ToolError::InvalidParams(message) => ErrorData::invalid_params(message, None),
        ToolError::Internal(message) => ErrorData::internal_error(message, None),
        ToolError::NotFound(_) => ErrorData::method_not_found::<CallToolRequestMethod>(),
        ToolError::PermissionDenied { tool, capability } => ErrorData::invalid_request(
            format!("permission denied: tool `{tool}` needs capability `{capability}`"),
            Some(serde_json::json!({"tool": tool, "capability": capability})),
        ),
    }
}

fn content_to_block(content: Content) -> ContentBlock {
    match content {
        Content::Text { text } => ContentBlock::text(text),
        Content::Resource { resource } => ContentBlock::Resource(EmbeddedResource::new(
            ResourceContents::TextResourceContents {
                uri: resource.uri,
                mime_type: resource.mime_type,
                text: resource.text,
                meta: None,
            },
        )),
    }
}

/// An MCP `CallToolResult` from an external server as a registry result.
///
/// Text items and embedded text resources map one to one. Every other block
/// (image, audio, binary resource, resource link) has no registry form and
/// is carried as a text item holding the block's JSON, so nothing the
/// server returned is dropped. Structured content is likewise appended as a
/// JSON text item when the server sent no content blocks.
pub(crate) fn result_to_output(result: CallToolResult) -> ToolOutput {
    let mut content: Vec<Content> = result.content.into_iter().map(block_to_content).collect();
    if content.is_empty()
        && let Some(structured) = result.structured_content
    {
        content.push(Content::text(structured.to_string()));
    }
    ToolOutput {
        content,
        is_error: result.is_error,
    }
}

fn block_to_content(block: ContentBlock) -> Content {
    match block {
        ContentBlock::Text(text) => Content::text(text.text),
        ContentBlock::Resource(EmbeddedResource {
            resource:
                ResourceContents::TextResourceContents {
                    uri,
                    mime_type,
                    text,
                    ..
                },
            ..
        }) => Content::Resource {
            resource: ResourceText {
                uri,
                mime_type,
                text,
            },
        },
        other => Content::text(
            serde_json::to_string(&other).expect("an rmcp content block serialises to JSON"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use terraphim_tools::{ToolAnnotations, capability};

    fn spec() -> ToolSpec {
        ToolSpec::new(
            "echo",
            "Echo",
            "Echo the text back",
            json!({"type": "object", "properties": {"text": {"type": "string"}}}),
            ToolAnnotations::READ_ONLY_CLOSED,
            capability::KG_READ,
        )
    }

    #[test]
    fn spec_projects_to_the_tool_terraphim_mcp_server_listed() {
        let tool = serde_json::to_value(spec_to_tool(&spec(), false)).unwrap();
        assert_eq!(
            tool,
            json!({
                "name": "echo",
                "title": "Echo",
                "description": "Echo the text back",
                "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}
            })
        );
    }

    #[test]
    fn annotations_carry_every_hint() {
        let tool = serde_json::to_value(spec_to_tool(&spec(), true)).unwrap();
        assert_eq!(
            tool["annotations"],
            json!({
                "title": "Echo",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            })
        );
    }

    #[test]
    fn output_serialises_as_the_registry_output_does() {
        let output = ToolOutput::success(vec![
            Content::text("hello"),
            Content::resource("terraphim://doc", "body"),
        ]);
        let expected = serde_json::to_value(&output).unwrap();
        let result = output_to_result(Ok(output)).unwrap();
        let mut actual = serde_json::to_value(&result).unwrap();
        // rmcp tags results for protocol 2026-07-28; the handler strips the
        // tag for peers that negotiated an older version.
        actual.as_object_mut().unwrap().remove("resultType");
        assert_eq!(actual, expected);
    }

    #[test]
    fn tool_errors_map_to_json_rpc_codes() {
        let code = |e| output_to_result(Err(e)).unwrap_err().code.0;
        assert_eq!(code(ToolError::InvalidParams("x".into())), -32602);
        assert_eq!(code(ToolError::NotFound("x".into())), -32601);
        assert_eq!(code(ToolError::Internal("x".into())), -32603);
        let denied = ToolError::PermissionDenied {
            tool: "t".into(),
            capability: "c".into(),
        };
        assert_eq!(code(denied), -32600);
    }

    #[test]
    fn external_results_keep_every_block() {
        let result: CallToolResult = serde_json::from_value(json!({
            "content": [
                {"type": "text", "text": "a"},
                {"type": "resource", "resource": {"uri": "u", "mimeType": "text/plain", "text": "t"}},
                {"type": "image", "data": "aGk=", "mimeType": "image/png"}
            ],
            "isError": false
        }))
        .unwrap();
        let output = result_to_output(result);
        assert_eq!(output.is_error, Some(false));
        assert_eq!(output.content[0], Content::text("a"));
        assert_eq!(
            output.content[1]
                .as_resource()
                .unwrap()
                .mime_type
                .as_deref(),
            Some("text/plain")
        );
        let image: Value = serde_json::from_str(output.content[2].as_text().unwrap()).unwrap();
        assert_eq!(image["type"], "image");
        assert_eq!(image["data"], "aGk=");
    }

    #[test]
    fn structured_only_results_become_text() {
        let result: CallToolResult =
            serde_json::from_value(json!({"content": [], "structuredContent": {"n": 1}})).unwrap();
        let output = result_to_output(result);
        assert_eq!(output.texts(), [r#"{"n":1}"#]);
        assert_eq!(output.is_error, None);
    }
}
