//! The 0.2.0 extension points over real transports: a resource provider,
//! capabilities derived from it, per-tool output schemas and annotations,
//! structured results and request cancellation.
//!
//! Over stdio the server is `terraphim_tools_mcp_harness --resources-dir`,
//! a child process serving a temporary directory of real files; over
//! streamable HTTP it is the same provider and tools in process behind a real
//! loopback listener, reached by rmcp's HTTP client. Nothing is mocked.
#![cfg(all(feature = "native", feature = "http-server", feature = "http-client"))]

#[path = "mcp_stdio_replay/support.rs"]
#[allow(dead_code)]
mod support;

#[path = "../src/bin/terraphim_tools_mcp_harness/resources.rs"]
mod harness_resources;

use std::path::Path;
use std::time::Duration;

use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, PaginatedRequestParams, ReadResourceRequestParams};
use serde_json::{Value, json};
use support::{HermeticRoot, Server};
use terraphim_mcp::server::{AnnotationPolicy, HttpConfig, McpServer};
use terraphim_tools::{ToolContext, ToolRegistry};

/// Three real files: two Markdown notes and a plain-text one.
fn write_documents(dir: &Path) {
    std::fs::write(dir.join("alpha.md"), "# Alpha\n\nThe first note.\n").unwrap();
    std::fs::write(dir.join("beta.txt"), "beta\n").unwrap();
    std::fs::write(dir.join("gamma.md"), "# Gamma\n\nOne.\nTwo.\n").unwrap();
}

/// The harness serving `docs` with two resources per page.
fn harness_with_resources(root: &HermeticRoot, docs: &Path) -> Server {
    let docs = docs.to_str().unwrap();
    Server::start(
        root,
        root.path(),
        &["--resources-dir", docs, "--resources-page-size", "2"],
    )
}

fn result(response: &Value) -> &Value {
    response
        .get("result")
        .unwrap_or_else(|| panic!("expected a result: {response}"))
}

fn error_code(response: &Value) -> i64 {
    response["error"]["code"]
        .as_i64()
        .unwrap_or_else(|| panic!("expected an error: {response}"))
}

fn validate(schema: &Value, instance: &Value) {
    let validator = jsonschema::validator_for(schema).expect("a valid JSON Schema");
    let errors: Vec<String> = validator
        .iter_errors(instance)
        .map(|e| e.to_string())
        .collect();
    assert!(
        errors.is_empty(),
        "{instance} does not match {schema}: {errors:?}"
    );
}

fn tool<'a>(tools: &'a [Value], name: &str) -> &'a Value {
    tools
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap_or_else(|| panic!("{name} is not listed"))
}

#[test]
fn stdio_with_a_provider_declares_and_serves_resources() {
    let root = HermeticRoot::new();
    let docs = tempfile::tempdir().unwrap();
    write_documents(docs.path());
    let mut server = harness_with_resources(&root, docs.path());

    assert_eq!(
        server.initialize_result["capabilities"],
        json!({"tools": {}, "resources": {}})
    );

    // resources/list, paged by the provider's cursor.
    let first = server.request("resources/list", json!({}));
    assert_eq!(
        result(&first),
        &json!({
            "resources": [
                {"uri": "harness://alpha.md", "name": "alpha.md", "mimeType": "text/markdown"},
                {"uri": "harness://beta.txt", "name": "beta.txt", "mimeType": "text/plain"}
            ],
            "nextCursor": "2"
        })
    );
    let second = server.request("resources/list", json!({"cursor": "2"}));
    assert_eq!(
        result(&second),
        &json!({
            "resources": [
                {"uri": "harness://gamma.md", "name": "gamma.md", "mimeType": "text/markdown"}
            ]
        })
    );
    // A cursor the provider never issued is invalid params.
    let bad_cursor = server.request("resources/list", json!({"cursor": "later"}));
    assert_eq!(error_code(&bad_cursor), -32602);

    // resources/read returns the file's text.
    let read = server.request("resources/read", json!({"uri": "harness://gamma.md"}));
    assert_eq!(
        result(&read),
        &json!({
            "contents": [{
                "uri": "harness://gamma.md",
                "mimeType": "text/markdown",
                "text": "# Gamma\n\nOne.\nTwo.\n"
            }]
        })
    );
    // A missing resource is MCP's resource-not-found for this protocol
    // version; a URI outside the scheme is invalid params.
    let missing = server.request("resources/read", json!({"uri": "harness://delta.md"}));
    assert_eq!(error_code(&missing), -32002);
    let outside = server.request("resources/read", json!({"uri": "harness://../secret"}));
    assert_eq!(error_code(&outside), -32602);
}

#[test]
fn stdio_lists_output_schemas_and_annotations_per_tool() {
    let root = HermeticRoot::new();
    let docs = tempfile::tempdir().unwrap();
    write_documents(docs.path());
    let mut server = harness_with_resources(&root, docs.path());
    let tools = server.list_tools();

    // The host's tools carry their output schema and annotations; with no
    // title the annotations carry none either.
    let stat = tool(&tools, "resource_stat");
    assert!(stat.get("title").is_none(), "{stat}");
    assert_eq!(
        stat["annotations"],
        json!({
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        })
    );
    assert_eq!(
        stat["outputSchema"]["required"],
        json!(["uri", "bytes", "lines"])
    );
    let wait = tool(&tools, "resource_wait");
    assert_eq!(wait["annotations"]["title"], "Wait for a resource");

    // The built-in tools stay as terraphim_mcp_server listed them: no
    // annotations and no output schema.
    let search = tool(&tools, "search");
    assert!(search.get("annotations").is_none(), "{search}");
    assert!(search.get("outputSchema").is_none(), "{search}");

    // The structured result validates against the listed output schema, and
    // its text item is the same JSON.
    let call = server.call("resource_stat", json!({"uri": "harness://gamma.md"}));
    assert_eq!(call.is_error(), Some(false));
    let structured = &call.0["structuredContent"];
    assert_eq!(
        structured,
        &json!({"uri": "harness://gamma.md", "bytes": 19, "lines": 4})
    );
    validate(&stat["outputSchema"], structured);
    let text: Value = serde_json::from_str(call.text(0).unwrap()).unwrap();
    assert_eq!(&text, structured);
}

#[test]
fn stdio_cancellation_reaches_the_tool() {
    let root = HermeticRoot::new();
    let docs = tempfile::tempdir().unwrap();
    write_documents(docs.path());
    let mut server = harness_with_resources(&root, docs.path());

    // The file never appears, so only the cancellation ends the call.
    let id = 500;
    server.send(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {"name": "resource_wait", "arguments": {"uri": "harness://late.md"}}
    }));
    // A request answered after the call was sent proves the server has
    // dispatched it.
    let listed = server.request("resources/list", json!({}));
    assert!(listed.get("result").is_some(), "{listed}");
    let marker = docs.path().join("late.md.cancelled");
    assert!(!marker.exists());
    server.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {"requestId": id, "reason": "test"}
    }));
    // rmcp answers a cancelled request with nothing; the tool saw the
    // cancellation when it leaves its marker.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !marker.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the tool never saw the cancellation"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap(),
        "harness://late.md"
    );

    // Uncancelled, the same tool completes once the file exists.
    std::fs::write(docs.path().join("late.md"), "late\n").unwrap();
    let done = server.call("resource_wait", json!({"uri": "harness://late.md"}));
    assert_eq!(
        done.0["structuredContent"],
        json!({"uri": "harness://late.md", "exists": true})
    );
}

#[test]
fn stdio_without_a_provider_stays_tools_only() {
    let root = HermeticRoot::new();
    let mut server = Server::start(&root, root.path(), &[]);
    assert_eq!(
        server.initialize_result["capabilities"],
        json!({"tools": {}})
    );
    let listed = server.request("resources/list", json!({}));
    assert_eq!(error_code(&listed), -32601);
    let read = server.request("resources/read", json!({"uri": "harness://alpha.md"}));
    assert_eq!(error_code(&read), -32601);
    let tools = server.list_tools();
    assert!(tools.iter().all(|tool| tool.get("outputSchema").is_none()));
    assert!(tools.iter().all(|tool| tool.get("annotations").is_none()));
    assert!(tools.iter().all(|tool| tool["name"] != "resource_stat"));
}

/// The harness's provider and tools in process, as a host builds them.
fn http_server(docs: &Path, with_resources: bool) -> McpServer {
    let directory = harness_resources::Directory::new(docs.to_path_buf(), 2);
    let mut registry = ToolRegistry::new();
    for tool in harness_resources::tools(&directory) {
        registry.register_arc(tool).unwrap();
    }
    let ctx = ToolContext::new().grant(harness_resources::CAPABILITY);
    // Annotate only the first of the harness's tools, to show the policy
    // choosing per tool.
    let builder = McpServer::builder(registry, ctx)
        .annotation_policy(AnnotationPolicy::only([harness_resources::TOOL_NAMES[0]]));
    if with_resources {
        builder
            .resources(harness_resources::DirectoryResources(directory))
            .build()
    } else {
        builder.build()
    }
}

async fn serve(server: McpServer) -> (String, tokio::sync::oneshot::Sender<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        server
            .serve_http(listener, &HttpConfig::default(), async {
                let _ = stopped.await;
            })
            .await
            .expect("serve");
    });
    (url, stop)
}

async fn http_client(url: &str) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    let transport = rmcp::transport::StreamableHttpClientTransport::from_uri(url.to_owned());
    tokio::time::timeout(Duration::from_secs(10), ().serve(transport))
        .await
        .expect("the server answers")
        .expect("initialize over HTTP")
}

#[tokio::test]
async fn http_with_a_provider_declares_and_serves_resources() {
    let docs = tempfile::tempdir().unwrap();
    write_documents(docs.path());
    let (url, stop) = serve(http_server(docs.path(), true)).await;
    let client = http_client(&url).await;

    let info = serde_json::to_value(client.peer_info().unwrap().as_ref()).unwrap();
    assert_eq!(info["capabilities"], json!({"tools": {}, "resources": {}}));

    let first = client.list_resources(None).await.unwrap();
    let first = serde_json::to_value(&first).unwrap();
    assert_eq!(first["resources"][0]["uri"], "harness://alpha.md");
    assert_eq!(first["resources"].as_array().unwrap().len(), 2);
    assert_eq!(first["nextCursor"], "2");
    let second = client
        .list_resources(Some(
            PaginatedRequestParams::default().with_cursor(Some("2".to_owned())),
        ))
        .await
        .unwrap();
    assert_eq!(second.resources.len(), 1);
    assert_eq!(second.resources[0].name, "gamma.md");
    assert_eq!(second.next_cursor, None);

    let read = client
        .read_resource(ReadResourceRequestParams::new("harness://alpha.md"))
        .await
        .unwrap();
    let read = serde_json::to_value(&read).unwrap();
    assert_eq!(
        read["contents"],
        json!([{
            "uri": "harness://alpha.md",
            "mimeType": "text/markdown",
            "text": "# Alpha\n\nThe first note.\n"
        }])
    );
    assert!(
        client
            .read_resource(ReadResourceRequestParams::new("harness://none.md"))
            .await
            .is_err()
    );

    // Output schema and annotations as the policy says, over HTTP too.
    let tools = serde_json::to_value(client.list_all_tools().await.unwrap()).unwrap();
    let tools = tools.as_array().unwrap();
    let stat = tool(tools, "resource_stat");
    assert_eq!(stat["annotations"]["readOnlyHint"], true);
    let wait = tool(tools, "resource_wait");
    assert!(wait.get("annotations").is_none(), "{wait}");
    assert_eq!(wait["outputSchema"]["required"], json!(["uri", "exists"]));

    let mut call = CallToolRequestParams::new("resource_stat");
    call.arguments = json!({"uri": "harness://beta.txt"}).as_object().cloned();
    let called = client.call_tool(call).await.unwrap();
    let structured = called.structured_content.clone().unwrap();
    assert_eq!(
        structured,
        json!({"uri": "harness://beta.txt", "bytes": 5, "lines": 1})
    );
    validate(&stat["outputSchema"], &structured);

    client.cancel().await.unwrap();
    stop.send(()).unwrap();
}

#[tokio::test]
async fn http_without_a_provider_stays_tools_only() {
    let docs = tempfile::tempdir().unwrap();
    let (url, stop) = serve(http_server(docs.path(), false)).await;
    let client = http_client(&url).await;
    let info = serde_json::to_value(client.peer_info().unwrap().as_ref()).unwrap();
    assert_eq!(info["capabilities"], json!({"tools": {}}));
    assert!(client.list_resources(None).await.is_err());
    client.cancel().await.unwrap();
    stop.send(()).unwrap();
}

#[tokio::test]
async fn the_client_imports_output_schemas_and_structured_results() {
    let docs = tempfile::tempdir().unwrap();
    write_documents(docs.path());
    let (url, stop) = serve(http_server(docs.path(), true)).await;
    let client = terraphim_mcp::client::McpClient::connect_http("docs", &url)
        .await
        .expect("connect over HTTP");

    let mut registry = ToolRegistry::new();
    client
        .register_tools(&mut registry, "docs__")
        .await
        .unwrap();
    let spec = registry.spec("docs__resource_stat").unwrap();
    let schema = spec
        .output_schema_json()
        .expect("the output schema is imported");
    assert_eq!(schema["required"], json!(["uri", "bytes", "lines"]));

    let ctx = ToolContext::new().grant(terraphim_mcp::client::external_capability("docs"));
    let output = registry
        .call(
            "docs__resource_stat",
            json!({"uri": "harness://alpha.md"}),
            &ctx,
        )
        .await
        .unwrap();
    let structured = output.structured_content.clone().unwrap();
    assert_eq!(
        structured,
        json!({"uri": "harness://alpha.md", "bytes": 25, "lines": 3})
    );
    validate(schema, &structured);
    stop.send(()).unwrap();
}
