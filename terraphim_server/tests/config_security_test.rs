//! End-to-end tests for the config-plane security contract (issue #3543).
//!
//! Each test starts the real `terraphim_server` binary as a child process with
//! a cleared environment, its own temporary HOME, settings directory and
//! SQLite persistence directory, and talks to it over HTTP. Persistence is a
//! process-wide singleton in `terraphim_persistence`, so a separate process
//! per scenario is what lets one test use a read-only persistence directory.

use std::net::SocketAddr;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;

const API_KEY: &str = "test-config-key-0123456789abcdef";
const WRONG_KEY: &str = "test-config-key-0123456789abcdeX";
const LLM_KEY: &str = "sk-llm-secret-value-1111";
const ATOMIC_SECRET: &str = "atomic-secret-value-2222";
const OPENROUTER_KEY: &str = "sk-or-secret-value-3333";
const REDACTED: &str = "[REDACTED]";

struct Server {
    child: Child,
    base: String,
    dir: TempDir,
    data_dir: PathBuf,
    env: Vec<(String, String)>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Restore write permission so the temporary directory can be removed.
        #[cfg(unix)]
        let _ = std::fs::set_permissions(&self.data_dir, std::fs::Permissions::from_mode(0o755));
    }
}

struct Launch<'a> {
    bind_ip: &'a str,
    env: Vec<(&'a str, &'a str)>,
    /// Unix only: makes the persistence directory read-only via mode bits.
    #[cfg(unix)]
    read_only_persistence: bool,
}

impl<'a> Launch<'a> {
    fn loopback() -> Self {
        Self {
            bind_ip: "127.0.0.1",
            env: Vec::new(),
            #[cfg(unix)]
            read_only_persistence: false,
        }
    }

    fn with_key() -> Self {
        Self::loopback().env("TERRAPHIM_SERVER_API_KEY", API_KEY)
    }

    fn env(mut self, name: &'a str, value: &'a str) -> Self {
        self.env.push((name, value));
        self
    }
}

fn test_config(haystack_dir: &Path) -> Value {
    json!({
        "id": "Server",
        "global_shortcut": "Ctrl+Shift+T",
        "roles": {
            "Engineer": {
                "shortname": "eng",
                "name": "Engineer",
                "relevance_function": "title-scorer",
                "terraphim_it": false,
                "theme": "spacelab",
                "kg": null,
                "llm_enabled": false,
                "llm_api_key": LLM_KEY,
                "haystacks": [
                    {
                        "location": haystack_dir.to_string_lossy(),
                        "service": "Ripgrep",
                        "read_only": true,
                        "extra_parameters": {}
                    },
                    {
                        "location": "http://127.0.0.1:9",
                        "service": "Atomic",
                        "read_only": true,
                        "atomic_server_secret": ATOMIC_SECRET,
                        "extra_parameters": {}
                    }
                ],
                "extra": { "openrouter_api_key": OPENROUTER_KEY }
            },
            "Reviewer": {
                "shortname": "rev",
                "name": "Reviewer",
                "relevance_function": "title-scorer",
                "terraphim_it": false,
                "theme": "lumen",
                "kg": null,
                "haystacks": [],
                "extra": {}
            }
        },
        "default_role": "Engineer",
        "selected_role": "Engineer"
    })
}

async fn start(launch: Launch<'_>) -> Server {
    let dir = TempDir::new().expect("temp dir");
    let root = dir.path();
    let home = root.join("home");
    let xdg_config = root.join("xdg-config");
    let settings_dir = xdg_config.join("terraphim");
    let data_dir = root.join("data");
    let haystack = root.join("haystack");
    for path in [&home, &settings_dir, &data_dir, &haystack] {
        std::fs::create_dir_all(path).expect("create dir");
    }

    let port = portpicker::pick_unused_port().expect("free port");
    let bind = format!("{}:{port}", launch.bind_ip);
    let db = data_dir.join("terraphim.db");
    std::fs::write(
        settings_dir.join("settings.toml"),
        format!(
            "server_hostname = \"{bind}\"\napi_endpoint = \"http://{bind}/api\"\n\
             initialized = true\ndefault_data_path = \"{data}\"\n\n\
             [profiles.sqlite]\ntype = \"sqlite\"\ndatadir = \"{data}\"\n\
             connection_string = \"{db}\"\ntable = \"terraphim_kv\"\n",
            data = data_dir.display(),
            db = db.display(),
        ),
    )
    .expect("write settings");
    let config_path = root.join("config.json");
    std::fs::write(&config_path, test_config(&haystack).to_string()).expect("write config");

    #[cfg(unix)]
    if launch.read_only_persistence {
        std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o555))
            .expect("make persistence read-only");
    }

    let env: Vec<(String, String)> = launch
        .env
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    let child = spawn_server(root, &env);

    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let mut server = Server {
        child,
        base: format!("http://{addr}"),
        dir,
        data_dir,
        env,
    };
    wait_ready(&mut server).await;
    server
}

/// Spawn the real binary on the settings, config and data under `root`.
fn spawn_server(root: &Path, env: &[(String, String)]) -> Child {
    let home = root.join("home");
    let xdg_config = root.join("xdg-config");
    let settings_dir = xdg_config.join("terraphim");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("server.log"))
        .expect("log file");
    let mut command = Command::new(env!("CARGO_BIN_EXE_terraphim_server"));
    command
        .arg("--config")
        .arg(root.join("config.json"))
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", root.join("xdg-data"))
        .env("XDG_CACHE_HOME", root.join("xdg-cache"))
        .env("TERRAPHIM_SETTINGS_PATH", &settings_dir)
        .env("RUST_LOG", "info")
        .stdout(Stdio::null())
        .stderr(log.try_clone().expect("log handle"));
    for (name, value) in env {
        command.env(name, value);
    }
    command.spawn().expect("spawn terraphim_server")
}

/// Stop the server process and start a new one on the same port, settings,
/// config file and data.
async fn restart(server: &mut Server) {
    let _ = server.child.kill();
    let _ = server.child.wait();
    server.child = spawn_server(server.dir.path(), &server.env);
    wait_ready(server).await;
}

async fn wait_ready(server: &mut Server) {
    let client = Client::new();
    for _ in 0..240 {
        if let Some(status) = server.child.try_wait().expect("poll child") {
            panic!(
                "terraphim_server exited early ({status}):\n{}",
                server_log(server)
            );
        }
        if let Ok(response) = client.get(format!("{}/health", server.base)).send().await
            && response.status().is_success()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("terraphim_server not ready:\n{}", server_log(server));
}

fn server_log(server: &Server) -> String {
    std::fs::read_to_string(server.dir.path().join("server.log")).unwrap_or_default()
}

fn client() -> Client {
    Client::new()
}

async fn get_config(server: &Server, key: Option<&str>) -> reqwest::Response {
    let mut request = client().get(format!("{}/config", server.base));
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    request.send().await.expect("GET /config")
}

/// GET /config with the right key: the redacted body and its ETag.
async fn read_config(server: &Server) -> (Value, String) {
    let response = get_config(server, Some(API_KEY)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let etag = response
        .headers()
        .get(header::ETAG)
        .expect("GET /config carries an ETag")
        .to_str()
        .unwrap()
        .to_string();
    let body: Value = response.json().await.unwrap();
    (body["config"].clone(), etag)
}

async fn post_config(server: &Server, config: &Value, if_match: Option<&str>) -> reqwest::Response {
    let mut request = client()
        .post(format!("{}/config", server.base))
        .bearer_auth(API_KEY)
        .json(config);
    if let Some(tag) = if_match {
        request = request.header(header::IF_MATCH, tag);
    }
    request.send().await.expect("POST /config")
}

async fn post_selected_role(
    server: &Server,
    role: &str,
    if_match: Option<&str>,
) -> reqwest::Response {
    let mut request = client()
        .post(format!("{}/config/selected_role", server.base))
        .bearer_auth(API_KEY)
        .json(&json!({ "selected_role": role }));
    if let Some(tag) = if_match {
        request = request.header(header::IF_MATCH, tag);
    }
    request.send().await.expect("POST /config/selected_role")
}

/// The persisted `server_config.json` exactly as stored in SQLite.
fn stored_config(server: &Server) -> Value {
    let db = server.data_dir.join("terraphim.db");
    let connection =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open persistence db");
    let raw: Vec<u8> = connection
        .query_row(
            "SELECT value FROM terraphim_kv WHERE key = 'server_config.json'",
            [],
            |row| row.get(0),
        )
        .expect("persisted server_config.json");
    serde_json::from_slice(&raw).expect("stored config is JSON")
}

#[tokio::test]
async fn config_endpoints_require_the_bearer_key() {
    let server = start(Launch::with_key()).await;
    let endpoints = [
        ("GET", "/config"),
        ("GET", "/config/"),
        ("GET", "/config/schema"),
        ("POST", "/config"),
        ("POST", "/config/selected_role"),
    ];
    for (method, path) in endpoints {
        for key in [None, Some(WRONG_KEY)] {
            let url = format!("{}{path}", server.base);
            let mut request = match method {
                "GET" => client().get(url),
                _ => client()
                    .post(url)
                    .json(&json!({ "selected_role": "Engineer" })),
            };
            if let Some(key) = key {
                request = request.bearer_auth(key);
            }
            let response = request.send().await.unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {path} with key {key:?}"
            );
        }
    }
    assert_eq!(WRONG_KEY.len(), API_KEY.len());
    assert_eq!(
        get_config(&server, Some(API_KEY)).await.status(),
        StatusCode::OK
    );
    let schema = client()
        .get(format!("{}/config/schema", server.base))
        .bearer_auth(API_KEY)
        .send()
        .await
        .unwrap();
    assert_eq!(schema.status(), StatusCode::OK);
    // The search API is not part of the config plane.
    let health = client()
        .get(format!("{}/health", server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
}

#[tokio::test]
async fn unset_key_refuses_config_with_403() {
    let server = start(Launch::loopback()).await;
    let response = get_config(&server, Some(API_KEY)).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body: Value = response.json().await.unwrap();
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("TERRAPHIM_SERVER_API_KEY"),
        "{body}"
    );
}

#[tokio::test]
async fn loopback_opt_in_allows_unauthenticated_access_on_loopback_bind() {
    let server =
        start(Launch::loopback().env("TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK", "1")).await;
    assert_eq!(get_config(&server, None).await.status(), StatusCode::OK);
    assert!(server_log(&server).contains("UNAUTHENTICATED"));
}

#[tokio::test]
async fn loopback_opt_in_is_ignored_on_a_non_loopback_bind() {
    let mut launch = Launch::loopback().env("TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK", "1");
    launch.bind_ip = "0.0.0.0";
    let server = start(launch).await;
    assert_eq!(
        get_config(&server, None).await.status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn opt_in_value_other_than_one_does_not_enable_loopback_access() {
    let server =
        start(Launch::loopback().env("TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK", "true"))
            .await;
    assert_eq!(
        get_config(&server, None).await.status(),
        StatusCode::FORBIDDEN
    );
}

fn loopback_mode() -> Launch<'static> {
    Launch::loopback().env("TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK", "1")
}

fn port(server: &Server) -> u16 {
    server.base.rsplit(':').next().unwrap().parse().unwrap()
}

/// GET /config without a key, sending `host` as the `Host` header.
async fn get_config_with_host(server: &Server, host: &str) -> StatusCode {
    client()
        .get(format!("{}/config", server.base))
        .header(header::HOST, host)
        .send()
        .await
        .expect("GET /config")
        .status()
}

#[tokio::test]
async fn loopback_mode_accepts_loopback_host_headers() {
    let server = start(loopback_mode()).await;
    let port = port(&server);
    for host in [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
        "localhost".to_string(),
    ] {
        assert_eq!(
            get_config_with_host(&server, &host).await,
            StatusCode::OK,
            "Host: {host}"
        );
    }
}

#[tokio::test]
async fn loopback_mode_rejects_a_rebound_host_with_403() {
    let server = start(loopback_mode()).await;
    let port = port(&server);
    for host in [
        "evil.example".to_string(),
        format!("evil.example:{port}"),
        format!("localhost.evil.example:{port}"),
    ] {
        assert_eq!(
            get_config_with_host(&server, &host).await,
            StatusCode::FORBIDDEN,
            "Host: {host}"
        );
    }
    // Writes are guarded before the precondition or body is looked at.
    let write = client()
        .post(format!("{}/config/selected_role", server.base))
        .header(header::HOST, "evil.example")
        .json(&json!({ "selected_role": "Reviewer" }))
        .send()
        .await
        .unwrap();
    assert_eq!(write.status(), StatusCode::FORBIDDEN);
    let body: Value = write.json().await.unwrap();
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("TERRAPHIM_SERVER_ALLOWED_HOSTS"),
        "{body}"
    );
    // The rest of the API is outside this guard (see the issue notes).
    let health = client()
        .get(format!("{}/health", server.base))
        .header(header::HOST, "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
}

#[tokio::test]
async fn allowed_hosts_admits_a_listed_host_in_loopback_mode() {
    let server = start(loopback_mode().env(
        "TERRAPHIM_SERVER_ALLOWED_HOSTS",
        "devbox.internal, other.internal",
    ))
    .await;
    let port = port(&server);
    assert_eq!(
        get_config_with_host(&server, &format!("devbox.internal:{port}")).await,
        StatusCode::OK
    );
    assert_eq!(
        get_config_with_host(&server, "OTHER.internal").await,
        StatusCode::OK
    );
    assert_eq!(
        get_config_with_host(&server, "evil.example").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get_config_with_host(&server, &format!("127.0.0.1:{port}")).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn config_writes_reject_non_json_bodies_with_415() {
    for launch in [loopback_mode(), Launch::with_key()] {
        let server = start(launch).await;
        let (config, etag) = read_config(&server).await;
        let writes = [
            ("/config", config.to_string()),
            (
                "/config/selected_role",
                json!({ "selected_role": "Reviewer" }).to_string(),
            ),
        ];
        for (path, body) in writes {
            // A cross-site HTML form can only send these content types.
            for content_type in [
                "text/plain",
                "application/x-www-form-urlencoded",
                "multipart/form-data; boundary=x",
            ] {
                let response = client()
                    .post(format!("{}{path}", server.base))
                    .bearer_auth(API_KEY)
                    .header(header::IF_MATCH, &etag)
                    .header(header::CONTENT_TYPE, content_type)
                    .body(body.clone())
                    .send()
                    .await
                    .unwrap();
                assert_eq!(
                    response.status(),
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "POST {path} as {content_type}"
                );
            }
        }
        // Nothing was written: the ETag is unchanged.
        assert_eq!(read_config(&server).await.1, etag);
    }
}

async fn cors_probe(server: &Server, origin: &str) -> (Option<String>, Option<String>) {
    let simple = get_config_with_origin(server, origin).await;
    let preflight = client()
        .request(reqwest::Method::OPTIONS, format!("{}/config", server.base))
        .header(header::ORIGIN, origin)
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header(
            header::ACCESS_CONTROL_REQUEST_HEADERS,
            "authorization,content-type,if-match",
        )
        .send()
        .await
        .unwrap();
    let allow = |response: &reqwest::Response| {
        response
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .map(|value| value.to_str().unwrap().to_string())
    };
    (allow(&simple), allow(&preflight))
}

async fn get_config_with_origin(server: &Server, origin: &str) -> reqwest::Response {
    client()
        .get(format!("{}/config", server.base))
        .bearer_auth(API_KEY)
        .header(header::ORIGIN, origin)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn cors_allows_only_the_desktop_origins_by_default() {
    let server = start(Launch::with_key()).await;
    assert_eq!(
        cors_probe(&server, "https://evil.example").await,
        (None, None)
    );
    assert_eq!(
        cors_probe(&server, "http://localhost:3000").await,
        (None, None)
    );
    // The desktop Vite dev server origins are allowed alongside Tauri.
    for origin in ["http://localhost:5173", "http://127.0.0.1:5173"] {
        let dev = Some(origin.to_string());
        assert_eq!(cors_probe(&server, origin).await, (dev.clone(), dev));
    }
    let tauri = Some("tauri://localhost".to_string());
    assert_eq!(
        cors_probe(&server, "tauri://localhost").await,
        (tauri.clone(), tauri)
    );
    let response = get_config_with_origin(&server, "tauri://localhost").await;
    assert!(
        response
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
            .is_none(),
        "credentials must never be allowed"
    );
}

#[tokio::test]
async fn cors_origins_come_from_the_environment_and_wildcards_are_dropped() {
    let server =
        start(Launch::with_key().env("TERRAPHIM_SERVER_CORS_ORIGINS", "http://localhost:4000, *"))
            .await;
    let dev = Some("http://localhost:4000".to_string());
    assert_eq!(
        cors_probe(&server, "http://localhost:4000").await,
        (dev.clone(), dev)
    );
    // The variable replaces the defaults rather than extending them.
    assert_eq!(
        cors_probe(&server, "http://localhost:5173").await,
        (None, None)
    );
    assert_eq!(
        cors_probe(&server, "https://evil.example").await,
        (None, None)
    );
    assert_eq!(cors_probe(&server, "tauri://localhost").await, (None, None));
}

#[tokio::test]
async fn get_config_contains_no_key_material() {
    let server = start(Launch::with_key()).await;
    let response = get_config(&server, Some(API_KEY)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = response.text().await.unwrap();
    for secret in [LLM_KEY, ATOMIC_SECRET, OPENROUTER_KEY, API_KEY] {
        assert!(
            !text.contains(secret),
            "secret leaked in GET /config: {text}"
        );
    }
    let body: Value = serde_json::from_str(&text).unwrap();
    let role = &body["config"]["roles"]["Engineer"];
    assert_eq!(role["llm_api_key"], REDACTED);
    assert_eq!(role["haystacks"][1]["atomic_server_secret"], REDACTED);
    assert_eq!(role["extra"]["openrouter_api_key"], REDACTED);
    // A role without a key stays distinguishable from a redacted one.
    assert!(body["config"]["roles"]["Reviewer"]["llm_api_key"].is_null());
}

#[tokio::test]
async fn redacted_round_trip_keeps_stored_secrets_and_literal_is_rejected() {
    let server = start(Launch::with_key()).await;
    let (mut config, etag) = read_config(&server).await;
    config["global_shortcut"] = json!("Ctrl+Alt+R");

    let response = post_config(&server, &config, Some(&etag)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let new_etag = response.headers()[header::ETAG]
        .to_str()
        .unwrap()
        .to_string();
    assert_ne!(new_etag, etag);
    let text = response.text().await.unwrap();
    assert!(
        !text.contains(LLM_KEY),
        "POST /config response leaked a key"
    );

    let stored = stored_config(&server);
    assert_eq!(stored["global_shortcut"], "Ctrl+Alt+R");
    let role = &stored["roles"]["Engineer"];
    assert_eq!(role["llm_api_key"], LLM_KEY);
    assert_eq!(role["haystacks"][1]["atomic_server_secret"], ATOMIC_SECRET);
    assert_eq!(role["extra"]["openrouter_api_key"], OPENROUTER_KEY);

    // The literal marker on a role with no stored key would become the secret.
    let (mut config, etag) = read_config(&server).await;
    assert_eq!(etag, new_etag);
    config["roles"]["Reviewer"]["llm_api_key"] = json!(REDACTED);
    config["global_shortcut"] = json!("Ctrl+Alt+X");
    let response = post_config(&server, &config, Some(&etag)).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = response.json().await.unwrap();
    assert!(
        body["message"].as_str().unwrap().contains("Reviewer"),
        "{body}"
    );
    let stored = stored_config(&server);
    assert_eq!(stored["global_shortcut"], "Ctrl+Alt+R");
    assert!(stored["roles"]["Reviewer"]["llm_api_key"].is_null());
    assert_eq!(
        read_config(&server).await.1,
        etag,
        "memory unchanged after 400"
    );
}

#[tokio::test]
async fn post_config_validates_role_pointers() {
    let server = start(Launch::with_key()).await;
    let (mut config, etag) = read_config(&server).await;
    config["selected_role"] = json!("Nobody");
    assert_eq!(
        post_config(&server, &config, Some(&etag)).await.status(),
        StatusCode::BAD_REQUEST
    );
    let (mut config, etag) = read_config(&server).await;
    config["default_role"] = json!("Nobody");
    assert_eq!(
        post_config(&server, &config, Some(&etag)).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post_selected_role(&server, "Nobody", Some(&etag))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
}

// Relies on Unix permission bits to make the SQLite directory unwritable.
#[cfg(unix)]
#[tokio::test]
async fn persistence_failure_returns_500_and_leaves_memory_unchanged() {
    let server = start(Launch {
        read_only_persistence: true,
        ..Launch::with_key()
    })
    .await;
    let (mut config, etag) = read_config(&server).await;
    config["global_shortcut"] = json!("Ctrl+Alt+F");
    config["selected_role"] = json!("Reviewer");

    let response = post_config(&server, &config, Some(&etag)).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let response = post_selected_role(&server, "Reviewer", Some(&etag)).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let (after, etag_after) = read_config(&server).await;
    assert_eq!(etag_after, etag);
    assert_eq!(after["global_shortcut"], "Ctrl+Shift+T");
    assert_eq!(after["selected_role"], "Engineer");
}

#[tokio::test]
async fn writes_need_a_current_if_match() {
    let server = start(Launch::with_key()).await;
    let (config, etag) = read_config(&server).await;

    assert_eq!(
        post_config(&server, &config, None).await.status(),
        StatusCode::PRECONDITION_REQUIRED
    );
    assert_eq!(
        post_selected_role(&server, "Reviewer", None).await.status(),
        StatusCode::PRECONDITION_REQUIRED
    );
    for stale in ["\"0000\"", "*"] {
        assert_eq!(
            post_config(&server, &config, Some(stale)).await.status(),
            StatusCode::PRECONDITION_FAILED
        );
    }

    let response = post_selected_role(&server, "Reviewer", Some(&etag)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["config"]["selected_role"], "Reviewer");
    assert_eq!(stored_config(&server)["selected_role"], "Reviewer");

    // The tag read before that write is now stale for both write endpoints.
    assert_eq!(
        post_config(&server, &config, Some(&etag)).await.status(),
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(
        post_selected_role(&server, "Engineer", Some(&etag))
            .await
            .status(),
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(read_config(&server).await.0["selected_role"], "Reviewer");
}

/// The ETag is keyed per process: the same config read from a second server
/// process carries a different tag, and the first process's tag is stale
/// there, so the client simply reads again.
#[tokio::test]
async fn etags_differ_across_server_processes_for_the_same_config() {
    let mut server = start(Launch::with_key()).await;
    let (first_config, first_etag) = read_config(&server).await;
    // Same config again in the same process: the tag is stable.
    assert_eq!(read_config(&server).await.1, first_etag);

    restart(&mut server).await;
    let (second_config, second_etag) = read_config(&server).await;
    assert_eq!(
        first_config, second_config,
        "both processes serve one config"
    );
    assert_ne!(first_etag, second_etag);

    assert_eq!(
        post_config(&server, &second_config, Some(&first_etag))
            .await
            .status(),
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(
        post_config(&server, &second_config, Some(&second_etag))
            .await
            .status(),
        StatusCode::OK
    );
}

/// Concurrent writers racing on one ETag: exactly one wins, every other write
/// is 412, and none of the rejected candidates reaches the durable store. The
/// SQLite copy must always equal the in-memory config afterwards.
#[tokio::test]
async fn rejected_writes_never_reach_the_durable_store() {
    let server = start(Launch::with_key()).await;
    let (config, etag) = read_config(&server).await;

    let writers = (0..8).map(|index| {
        let mut candidate = config.clone();
        candidate["global_shortcut"] = json!(format!("Ctrl+Alt+{index}"));
        let server = &server;
        let etag = etag.clone();
        async move {
            let status = if index % 2 == 0 {
                post_config(server, &candidate, Some(&etag)).await.status()
            } else {
                post_selected_role(server, "Reviewer", Some(&etag))
                    .await
                    .status()
            };
            (index, status)
        }
    });
    let results = futures_util::future::join_all(writers).await;

    let winners: Vec<_> = results
        .iter()
        .filter(|(_, status)| *status == StatusCode::OK)
        .collect();
    assert_eq!(winners.len(), 1, "exactly one writer wins: {results:?}");
    assert!(
        results
            .iter()
            .all(|(_, status)| *status == StatusCode::OK
                || *status == StatusCode::PRECONDITION_FAILED),
        "losers are 412: {results:?}"
    );

    let (memory, _) = read_config(&server).await;
    let durable = stored_config(&server);
    assert_eq!(durable["global_shortcut"], memory["global_shortcut"]);
    assert_eq!(durable["selected_role"], memory["selected_role"]);

    // A stale write after the race is refused and leaves disk untouched.
    let mut stale = config.clone();
    stale["global_shortcut"] = json!("Ctrl+Alt+Stale");
    assert_eq!(
        post_config(&server, &stale, Some(&etag)).await.status(),
        StatusCode::PRECONDITION_FAILED
    );
    let durable_after = stored_config(&server);
    assert_eq!(durable_after["global_shortcut"], memory["global_shortcut"]);
    assert_ne!(durable_after["global_shortcut"], "Ctrl+Alt+Stale");
}

const DUPLICATE_SECRET_ONE: &str = "atomic-duplicate-secret-4444";
const DUPLICATE_SECRET_TWO: &str = "atomic-duplicate-secret-5555";

/// Give the Engineer two Atomic haystacks with the same `location` and
/// `service` but distinct secrets (and a distinct `read_only`), written with
/// the real values. Returns the redacted config and ETag read back.
async fn with_duplicate_haystacks(server: &Server) -> (Value, String) {
    let (mut config, etag) = read_config(server).await;
    let haystacks = config["roles"]["Engineer"]["haystacks"]
        .as_array_mut()
        .unwrap();
    haystacks[1]["atomic_server_secret"] = json!(DUPLICATE_SECRET_ONE);
    let mut twin = haystacks[1].clone();
    twin["read_only"] = json!(false);
    twin["atomic_server_secret"] = json!(DUPLICATE_SECRET_TWO);
    haystacks.push(twin);
    let response = post_config(server, &config, Some(&etag)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(durable_atomic_secrets(server), duplicates_as_written());
    read_config(server).await
}

fn duplicates_as_written() -> Vec<Value> {
    vec![
        json!([true, DUPLICATE_SECRET_ONE]),
        json!([false, DUPLICATE_SECRET_TWO]),
    ]
}

/// `[read_only, atomic_server_secret]` of every Atomic haystack of the
/// Engineer, in order, as persisted in SQLite.
fn durable_atomic_secrets(server: &Server) -> Vec<Value> {
    stored_config(server)["roles"]["Engineer"]["haystacks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|haystack| haystack["service"] == "Atomic")
        .map(|haystack| json!([haystack["read_only"], haystack["atomic_server_secret"]]))
        .collect()
}

/// Two haystacks that share `location` and `service` each keep their own
/// secret on an unchanged redacted round trip, as persisted in SQLite.
#[tokio::test]
async fn duplicate_haystacks_keep_their_own_secrets_on_a_redacted_round_trip() {
    let server = start(Launch::with_key()).await;
    let (mut config, etag) = with_duplicate_haystacks(&server).await;
    let haystacks = &config["roles"]["Engineer"]["haystacks"];
    assert_eq!(haystacks[1]["atomic_server_secret"], REDACTED);
    assert_eq!(haystacks[2]["atomic_server_secret"], REDACTED);

    config["global_shortcut"] = json!("Ctrl+Alt+D");
    let response = post_config(&server, &config, Some(&etag)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stored_config(&server)["global_shortcut"], "Ctrl+Alt+D");
    assert_eq!(durable_atomic_secrets(&server), duplicates_as_written());

    // A second, entirely unchanged round trip keeps them too.
    let (config, etag) = read_config(&server).await;
    assert_eq!(
        post_config(&server, &config, Some(&etag)).await.status(),
        StatusCode::OK
    );
    assert_eq!(durable_atomic_secrets(&server), duplicates_as_written());
}

/// The same two haystacks swapped in order follow their own content, so
/// neither receives the other's secret.
#[tokio::test]
async fn swapped_duplicate_haystacks_are_never_cross_assigned() {
    let server = start(Launch::with_key()).await;
    let (mut config, etag) = with_duplicate_haystacks(&server).await;
    config["roles"]["Engineer"]["haystacks"]
        .as_array_mut()
        .unwrap()
        .swap(1, 2);

    let response = post_config(&server, &config, Some(&etag)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        durable_atomic_secrets(&server),
        [
            json!([false, DUPLICATE_SECRET_TWO]),
            json!([true, DUPLICATE_SECRET_ONE]),
        ]
    );
}

/// An extra duplicate carrying the marker has no stored counterpart: 400
/// naming its path, and neither memory nor SQLite changes.
#[tokio::test]
async fn extra_redacted_duplicate_haystack_is_rejected_and_nothing_changes() {
    let server = start(Launch::with_key()).await;
    let (mut config, etag) = with_duplicate_haystacks(&server).await;
    let durable_before = stored_config(&server);
    let haystacks = config["roles"]["Engineer"]["haystacks"]
        .as_array_mut()
        .unwrap();
    let extra = haystacks[1].clone();
    haystacks.push(extra);
    config["global_shortcut"] = json!("Ctrl+Alt+E");

    let response = post_config(&server, &config, Some(&etag)).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = response.json().await.unwrap();
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("$.roles.Engineer.haystacks[3]"),
        "{body}"
    );
    assert_eq!(stored_config(&server), durable_before);
    assert_eq!(durable_atomic_secrets(&server), duplicates_as_written());
    assert_eq!(
        read_config(&server).await.1,
        etag,
        "memory unchanged after 400"
    );
}
