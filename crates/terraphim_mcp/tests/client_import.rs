//! `terraphim_mcp::client` against a real external MCP server: the
//! `terraphim_tools_mcp_harness` binary, spawned as a child process and
//! spoken to over its real stdio. Nothing is mocked.
#![cfg(feature = "native")]

use std::path::Path;

use serde_json::json;
use terraphim_mcp::client::{EXTERNAL_ANNOTATIONS, McpClient, external_capability};
use terraphim_tools::{
    Tool, ToolContext, ToolError, ToolOutput, ToolRegistry, ToolResult, ToolSpec, capability,
};

/// The harness in a hermetic root: its own `HOME` and an in-memory
/// persistence profile, so it never reads the developer's configuration.
fn harness_command(root: &Path) -> tokio::process::Command {
    let home = root.join("home");
    std::fs::create_dir_all(home.join(".config")).unwrap();
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::create_dir_all(root.join("settings")).unwrap();
    std::fs::write(
        root.join("settings/settings.toml"),
        format!(
            "server_hostname = \"127.0.0.1:8000\"\napi_endpoint = \"http://localhost:8000/api\"\ninitialized = true\ndefault_data_path = \"{}\"\n\n[profiles.memory]\ntype = \"memory\"\n",
            root.join("data").display()
        ),
    )
    .unwrap();
    let mut command =
        tokio::process::Command::new(env!("CARGO_BIN_EXE_terraphim_tools_mcp_harness"));
    command
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("TERRAPHIM_SETTINGS_PATH", root.join("settings"))
        .env("TERRAPHIM_DATA_PATH", root.join("data"))
        .env("RUST_LOG", "warn")
        .stderr(std::process::Stdio::null());
    command
}

/// A host-defined tool that only occupies a name.
struct LocalTool(ToolSpec);

#[async_trait::async_trait]
impl Tool for LocalTool {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    async fn call(&self, _args: serde_json::Value, _ctx: &ToolContext) -> ToolResult {
        Ok(ToolOutput::success(Vec::new()))
    }
}

const THESAURUS: &str =
    r#"{"name":"t","data":{"foo":{"id":1,"nterm":"foo"},"bar":{"id":2,"nterm":"bar"}}}"#;

#[tokio::test]
async fn imports_every_tool_of_a_spawned_server_and_calls_through_the_registry() {
    let root = tempfile::tempdir().unwrap();
    let client = McpClient::spawn("harness", harness_command(root.path()))
        .await
        .expect("connect to the harness");
    assert_eq!(client.server_name().as_deref(), Some("terraphim-mcp"));

    // A registry that already holds the built-in tools: the external ones
    // sit beside them under a prefix.
    let mut registry = ToolRegistry::with_builtin_tools();
    let builtin = registry.len();
    let names = client
        .register_tools(&mut registry, "harness__")
        .await
        .expect("register the harness tools");

    // The harness lists every built-in tool, in the registry's order.
    let expected: Vec<String> = ToolRegistry::with_builtin_tools()
        .list()
        .iter()
        .map(|spec| format!("harness__{}", spec.name))
        .collect();
    assert_eq!(names, expected);
    assert_eq!(registry.len(), builtin * 2);

    // Each imported spec keeps the server's description and schema, and is
    // open-world behind the external capability whatever the server claims.
    let local = ToolRegistry::with_builtin_tools();
    for spec in local.list() {
        let imported = registry.spec(&format!("harness__{}", spec.name)).unwrap();
        assert_eq!(imported.description, spec.description);
        assert_eq!(imported.title, spec.title);
        assert_eq!(imported.input_schema_json(), spec.input_schema_json());
        assert_eq!(imported.annotations, EXTERNAL_ANNOTATIONS);
        assert!(imported.annotations.open_world);
        assert_eq!(imported.required_capability, external_capability("harness"));
    }

    // A call through the registry runs on the server once the host grants
    // the server's external capability.
    let ctx = ToolContext::new().grant(external_capability("harness"));
    let output = registry
        .call(
            "harness__load_thesaurus_from_json",
            json!({"json_str": THESAURUS}),
            &ctx,
        )
        .await
        .expect("the imported tool runs");
    assert_eq!(output.is_error, Some(false));
    assert_eq!(
        output.texts()[0],
        "Successfully loaded thesaurus from JSON with 2 terms"
    );

    // Matches the local tool's output exactly (one term, so the preview
    // order, which follows a hash map, cannot differ between processes).
    let one_term = r#"{"name":"t","data":{"foo":{"id":1,"nterm":"foo"}}}"#;
    let args = json!({"json_str": one_term});
    let remote_output = registry
        .call("harness__load_thesaurus_from_json", args.clone(), &ctx)
        .await
        .unwrap();
    let local_output = local
        .call("load_thesaurus_from_json", args, &ctx)
        .await
        .unwrap();
    assert_eq!(remote_output, local_output);

    // A tool-level error stays a result with isError.
    let output = registry
        .call(
            "harness__load_thesaurus_from_json",
            json!({"json_str": "not json"}),
            &ctx,
        )
        .await
        .expect("a tool-level error is a result");
    assert!(output.is_error());

    // A protocol-level error keeps its meaning: missing arguments are
    // invalid params on the server and so here.
    let error = registry
        .call("harness__load_thesaurus_from_json", json!({}), &ctx)
        .await
        .unwrap_err();
    assert!(matches!(error, ToolError::InvalidParams(_)), "{error:?}");
}

#[tokio::test]
async fn an_imported_tool_is_refused_without_its_grant_and_runs_with_it() {
    let root = tempfile::tempdir().unwrap();
    let client = McpClient::spawn("harness", harness_command(root.path()))
        .await
        .unwrap();
    let mut registry = ToolRegistry::new();
    client.register_tools(&mut registry, "ext__").await.unwrap();
    let args = json!({"json_str": THESAURUS});
    let denied = ToolError::PermissionDenied {
        tool: "ext__load_thesaurus_from_json".to_owned(),
        capability: external_capability("harness"),
    };

    // The default context grants only the built-in capabilities, so the
    // external tool does not run.
    assert_eq!(
        registry
            .call(
                "ext__load_thesaurus_from_json",
                args.clone(),
                &ToolContext::new()
            )
            .await,
        Err(denied.clone())
    );
    // Neither does a grant of every built-in capability, nor one for a
    // different external server.
    let builtins = ToolContext::new().with_grants(capability::BUILTIN.iter().copied());
    let other_server = ToolContext::new().grant(external_capability("other"));
    for ctx in [&builtins, &other_server] {
        assert_eq!(
            registry
                .call("ext__load_thesaurus_from_json", args.clone(), ctx)
                .await,
            Err(denied.clone())
        );
    }

    // Granted, the call reaches the real upstream server: the answer counts
    // the terms of this thesaurus, which only the server parsed.
    let granted = ToolContext::new().grant(external_capability("harness"));
    let output = registry
        .call("ext__load_thesaurus_from_json", args, &granted)
        .await
        .expect("a granted call runs upstream");
    assert_eq!(
        output.texts()[0],
        "Successfully loaded thesaurus from JSON with 2 terms"
    );
    // A built-in tool beside it still runs under the default context.
    let mut mixed = ToolRegistry::with_builtin_tools();
    client.register_tools(&mut mixed, "ext__").await.unwrap();
    let output = mixed
        .call(
            "load_thesaurus_from_json",
            json!({"json_str": THESAURUS}),
            &ToolContext::new(),
        )
        .await
        .expect("built-in tools are granted by default");
    assert!(!output.is_error());
}

#[tokio::test]
async fn a_taken_name_registers_nothing() {
    let root = tempfile::tempdir().unwrap();
    let client = McpClient::spawn("harness", harness_command(root.path()))
        .await
        .unwrap();
    let mut registry = ToolRegistry::with_builtin_tools();
    let before = registry.len();
    // No prefix: every external tool collides with a built-in one.
    let error = client.register_tools(&mut registry, "").await.unwrap_err();
    assert!(error.to_string().contains("already registered"), "{error}");
    assert_eq!(registry.len(), before);

    // One clash among free names: still nothing is registered.
    let first = client.tool_specs("").await.unwrap().remove(0);
    let mut registry = ToolRegistry::new();
    registry.register(LocalTool(first.clone())).unwrap();
    assert!(client.register_tools(&mut registry, "").await.is_err());
    assert_eq!(registry.len(), 1);
    assert_eq!(registry.spec(&first.name).unwrap().name, first.name);
}

#[tokio::test]
async fn the_connection_outlives_the_client_while_a_tool_holds_it() {
    let root = tempfile::tempdir().unwrap();
    let mut registry = ToolRegistry::new();
    {
        let client = McpClient::spawn("harness", harness_command(root.path()))
            .await
            .unwrap();
        client.register_tools(&mut registry, "").await.unwrap();
    }
    let output = registry
        .call(
            "load_thesaurus_from_json",
            json!({"json_str": THESAURUS}),
            &ToolContext::new().grant(external_capability("harness")),
        )
        .await
        .expect("the registered tool keeps the connection open");
    assert!(!output.is_error());
}

#[tokio::test]
async fn a_missing_binary_is_a_spawn_error() {
    let command = tokio::process::Command::new("/nonexistent/terraphim-mcp-server");
    let error = McpClient::spawn("missing", command).await.unwrap_err();
    assert!(
        matches!(error, terraphim_mcp::client::ClientError::Spawn(_)),
        "{error:?}"
    );
}
