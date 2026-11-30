//! The 0.3.0 additions: output schemas, structured results and cooperative
//! cancellation, exercised through the registry with a host-defined tool.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use terraphim_tools::{
    Content, Tool, ToolAnnotations, ToolContext, ToolError, ToolOutput, ToolRegistry, ToolResult,
    ToolSpec, capability,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

fn counter_spec() -> ToolSpec {
    ToolSpec::new(
        "counter_increment",
        "Increment",
        "Increment a shared counter and return its new value",
        json!({"type": "object", "properties": {}}),
        ToolAnnotations {
            read_only: false,
            destructive: false,
            idempotent: false,
            open_world: false,
        },
        capability::KG_WRITE,
    )
    .without_title()
    .with_output_schema(json!({
        "type": "object",
        "properties": {"value": {"type": "integer"}},
        "required": ["value"]
    }))
}

/// Increments a counter behind a lock, giving up if the call is cancelled
/// while it waits for the lock, as terraphim_mcp_server's agent tools do.
struct CounterTool {
    spec: ToolSpec,
    counter: Arc<Mutex<i64>>,
}

#[async_trait]
impl Tool for CounterTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _args: Value, ctx: &ToolContext) -> ToolResult {
        let mut guard = tokio::select! {
            biased;
            _ = ctx.cancelled() => {
                return Err(ToolError::Internal("cancelled before the update".into()));
            }
            guard = self.counter.lock() => guard,
        };
        *guard += 1;
        Ok(ToolOutput::structured(json!({"value": *guard})))
    }
}

fn registry(counter: &Arc<Mutex<i64>>) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry
        .register(CounterTool {
            spec: counter_spec(),
            counter: Arc::clone(counter),
        })
        .unwrap();
    registry
}

#[test]
fn output_schema_is_optional_and_serialised_only_when_set() {
    let spec = counter_spec();
    assert_eq!(spec.title, None);
    assert_eq!(
        spec.output_schema_json().unwrap()["required"],
        json!(["value"])
    );
    let listed = serde_json::to_value(&spec).unwrap();
    assert_eq!(listed["output_schema"]["type"], "object");

    let plain = ToolSpec::new(
        "plain",
        "Plain",
        "No output schema",
        json!({"type": "object"}),
        ToolAnnotations::READ_ONLY_CLOSED,
        capability::KG_READ,
    );
    assert!(plain.output_schema_json().is_none());
    let listed = serde_json::to_value(&plain).unwrap();
    assert!(listed.get("output_schema").is_none());
}

#[test]
#[should_panic(expected = "invalid output schema")]
fn a_non_object_output_schema_is_a_programming_error() {
    let _ = counter_spec().with_output_schema(json!("not a schema"));
}

#[test]
fn structured_output_serialises_as_an_mcp_structured_result() {
    let output = ToolOutput::structured(json!({"value": 3}));
    assert_eq!(output.texts(), [r#"{"value":3}"#]);
    assert_eq!(
        serde_json::to_value(&output).unwrap(),
        json!({
            "content": [{"type": "text", "text": "{\"value\":3}"}],
            "isError": false,
            "structuredContent": {"value": 3}
        })
    );
    // Unstructured results keep their 0.2.0 JSON exactly.
    assert_eq!(
        serde_json::to_value(ToolOutput::success(vec![Content::text("a")])).unwrap(),
        json!({"content": [{"type": "text", "text": "a"}], "isError": false})
    );
    assert_eq!(ToolOutput::error_text("e").structured_content, None);
}

#[test]
fn a_context_without_a_token_is_never_cancelled() {
    assert!(!ToolContext::new().is_cancelled());
}

#[tokio::test]
async fn a_call_runs_to_completion_when_not_cancelled() {
    let counter = Arc::new(Mutex::new(0));
    let registry = registry(&counter);
    let ctx = ToolContext::new().with_cancellation(CancellationToken::new());
    let output = registry
        .call("counter_increment", json!({}), &ctx)
        .await
        .unwrap();
    assert_eq!(output.structured_content, Some(json!({"value": 1})));
    assert_eq!(*counter.lock().await, 1);
}

#[tokio::test]
async fn cancelling_a_queued_call_leaves_the_state_untouched() {
    let counter = Arc::new(Mutex::new(0));
    let registry = registry(&counter);
    let token = CancellationToken::new();
    let ctx = ToolContext::new().with_cancellation(token.clone());

    let held = counter.lock().await;
    let call = registry.call("counter_increment", json!({}), &ctx);
    tokio::pin!(call);
    tokio::select! {
        biased;
        result = &mut call => panic!("the call finished while the lock was held: {result:?}"),
        _ = tokio::task::yield_now() => {}
    }
    token.cancel();
    assert!(ctx.is_cancelled());
    let error = call.await.unwrap_err();
    assert_eq!(
        error,
        ToolError::Internal("cancelled before the update".into())
    );
    assert_eq!(*held, 0);
    drop(held);

    // Clones without the token are unaffected by it.
    let fresh = ToolContext::new();
    let output = registry
        .call("counter_increment", json!({}), &fresh)
        .await
        .unwrap();
    assert_eq!(output.structured_content, Some(json!({"value": 1})));
}
