//! A JSON-RPC client for the harness, over the real stdio of a child process.
//!
//! Each [`Server`] is the `terraphim_tools_mcp_harness` binary started as a
//! child process in a hermetic root: its own `HOME`, XDG config directory and
//! `TERRAPHIM_SETTINGS_PATH` (an in-memory persistence profile), with the rest
//! of the environment cleared. Requests go to its stdin as newline-delimited
//! JSON-RPC and responses are read from its stdout, matched by `id`, since the
//! server may answer concurrent requests out of order. Its stderr (logs) is
//! drained on a thread so it cannot fill the pipe and stall the server.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long one request may take. Searches over `docs/src` with a fresh
/// configuration state per call take seconds on a debug build.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// A temporary directory laid out as the server's tests laid out theirs:
/// `home/`, `data/` and `settings/settings.toml` with an in-memory profile.
pub struct HermeticRoot {
    dir: tempfile::TempDir,
}

impl HermeticRoot {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("temporary root");
        let root = dir.path();
        for sub in ["home/.config", "data", "settings"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        std::fs::write(
            root.join("settings/settings.toml"),
            format!(
                "server_hostname = \"127.0.0.1:8000\"\napi_endpoint = \"http://localhost:8000/api\"\ninitialized = true\ndefault_data_path = \"{}\"\n\n[profiles.memory]\ntype = \"memory\"\n",
                root.join("data").display()
            ),
        )
        .unwrap();
        Self { dir }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

/// The repository root, which holds `docs/src` and `terraphim_server/fixtures`.
pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

pub struct Server {
    child: Child,
    stdin: ChildStdin,
    responses: Receiver<Value>,
    pending: HashMap<u64, Value>,
    next_id: u64,
    timeout: Duration,
    pub initialize_result: Value,
}

impl Server {
    /// Start the harness with `args`, working directory `cwd`, inside `root`,
    /// and complete the `initialize` handshake the way rmcp's client does.
    pub fn start(root: &HermeticRoot, cwd: &Path, args: &[&str]) -> Self {
        Self::start_with_initialize(
            root,
            cwd,
            args,
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "terraphim-tools-replay", "version": "1.0.0"}
            }),
        )
    }

    pub fn start_with_initialize(
        root: &HermeticRoot,
        cwd: &Path,
        args: &[&str],
        initialize_params: Value,
    ) -> Self {
        let home = root.path().join("home");
        let mut child = Command::new(env!("CARGO_BIN_EXE_terraphim_tools_mcp_harness"))
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("TERRAPHIM_SETTINGS_PATH", root.path().join("settings"))
            .env("TERRAPHIM_DATA_PATH", root.path().join("data"))
            .env("RUST_LOG", "warn")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn the harness");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();

        let (sender, responses) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let message: Value = serde_json::from_str(&line)
                    .unwrap_or_else(|e| panic!("stdout carried a non-JSON line ({e}): {line}"));
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                if line.is_err() {
                    break;
                }
            }
        });

        let mut server = Self {
            child,
            stdin,
            responses,
            pending: HashMap::new(),
            next_id: 1,
            timeout: REQUEST_TIMEOUT,
            initialize_result: Value::Null,
        };
        let response = server.request("initialize", initialize_params);
        server.initialize_result = response
            .get("result")
            .cloned()
            .unwrap_or_else(|| panic!("initialize failed: {response}"));
        server.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        server
    }

    /// Allow each request up to `timeout`, for a test gated as slow.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Write one JSON-RPC message (a request or a notification) without
    /// waiting for an answer.
    pub fn send(&mut self, message: &Value) {
        writeln!(self.stdin, "{message}").expect("write to the harness");
        self.stdin.flush().expect("flush the harness stdin");
    }

    /// Send a request and return its whole JSON-RPC response.
    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.request_with_id(id, method, params)
    }

    /// Send a request with a caller-chosen `id`.
    pub fn request_with_id(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        self.wait_for(id)
    }

    /// Wait for the response to request `id`.
    pub fn wait_for(&mut self, id: u64) -> Value {
        let deadline = Instant::now() + self.timeout;
        loop {
            if let Some(response) = self.pending.remove(&id) {
                return response;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.responses.recv_timeout(remaining) {
                Ok(message) => {
                    if let Some(got) = message.get("id").and_then(Value::as_u64) {
                        self.pending.insert(got, message);
                    }
                }
                Err(RecvTimeoutError::Timeout) => panic!("no response to request {id}"),
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("the harness closed stdout before answering request {id}")
                }
            }
        }
    }

    /// `tools/list`: the tools array.
    pub fn list_tools(&mut self) -> Vec<Value> {
        let response = self.request("tools/list", json!({}));
        response["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("tools/list failed: {response}"))
            .clone()
    }

    /// `tools/call`: `Ok(result)` for a result, `Err(error)` for a JSON-RPC
    /// error, as rmcp's client returned them to the server's tests.
    pub fn call_tool(&mut self, name: &str, arguments: Value) -> Result<CallResult, Value> {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        match (response.get("result"), response.get("error")) {
            (Some(result), None) => Ok(CallResult(result.clone())),
            (None, Some(error)) => Err(error.clone()),
            _ => panic!("malformed response: {response}"),
        }
    }

    /// `tools/call` that must not be a JSON-RPC error.
    pub fn call(&mut self, name: &str, arguments: Value) -> CallResult {
        self.call_tool(name, arguments.clone())
            .unwrap_or_else(|e| panic!("{name} {arguments} returned a JSON-RPC error: {e}"))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A `CallToolResult` as JSON.
#[derive(Debug, Clone)]
pub struct CallResult(pub Value);

impl CallResult {
    /// `isError`, absent counting as `None`, as rmcp's `is_error` field.
    pub fn is_error(&self) -> Option<bool> {
        self.0.get("isError").and_then(Value::as_bool)
    }

    pub fn content(&self) -> &[Value] {
        self.0["content"].as_array().map_or(&[], Vec::as_slice)
    }

    /// The text of item `index`, if it is a text item.
    pub fn text(&self, index: usize) -> Option<&str> {
        self.content().get(index)?.get("text")?.as_str()
    }

    /// Every embedded resource as `uri -> text`.
    pub fn resources(&self) -> std::collections::BTreeMap<String, String> {
        self.content()
            .iter()
            .filter_map(|item| item.get("resource"))
            .map(|resource| {
                (
                    resource["uri"].as_str().unwrap().to_owned(),
                    resource["text"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect()
    }
}

/// A stand-in for the slice of rmcp's client API (`RunningService`) that the
/// server's transport-only tests use, so their bodies replay verbatim: each
/// `call_tool(CallToolRequestParam { .. }).await?` becomes a `tools/call`
/// over the harness's stdio, and a JSON-RPC error becomes `Err`, as with rmcp.
pub mod rmcp_client {
    use std::borrow::Cow;
    use std::cell::RefCell;

    use serde_json::{Map, Value};

    use super::{HermeticRoot, Server};

    pub struct CallToolRequestParam {
        pub name: Cow<'static, str>,
        pub arguments: Option<Map<String, Value>>,
    }

    #[derive(Debug, Clone)]
    pub struct CallToolResult {
        pub content: Vec<Value>,
    }

    #[derive(Debug)]
    pub struct ListToolsResult {
        pub tools: Vec<Tool>,
    }

    #[derive(Debug)]
    pub struct Tool {
        pub name: String,
    }

    pub struct Service {
        server: RefCell<Server>,
        _root: HermeticRoot,
    }

    impl Service {
        /// The harness with `args`, in a fresh hermetic root as its working
        /// directory (the originals inherited the test's own directory).
        pub fn start(args: &[&str]) -> Self {
            let root = HermeticRoot::new();
            let server = Server::start(&root, root.path(), args);
            Self {
                server: RefCell::new(server),
                _root: root,
            }
        }

        pub async fn call_tool(
            &self,
            request: CallToolRequestParam,
        ) -> anyhow::Result<CallToolResult> {
            let arguments = Value::Object(request.arguments.unwrap_or_default());
            match self.server.borrow_mut().call_tool(&request.name, arguments) {
                Ok(result) => Ok(CallToolResult {
                    content: result.content().to_vec(),
                }),
                Err(error) => Err(anyhow::anyhow!("JSON-RPC error: {error}")),
            }
        }

        pub async fn list_tools(&self, _request: Option<()>) -> anyhow::Result<ListToolsResult> {
            Ok(ListToolsResult {
                tools: self
                    .server
                    .borrow_mut()
                    .list_tools()
                    .iter()
                    .map(|tool| Tool {
                        name: tool["name"].as_str().unwrap_or_default().to_owned(),
                    })
                    .collect(),
            })
        }
    }
}
