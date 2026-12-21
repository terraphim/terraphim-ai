//! End-to-end tests for the config-plane security contract (issue #3543).
//!
//! Each test starts the real `terraphim_server` binary as a child process with
//! a cleared environment, its own temporary HOME, settings directory and
//! data directory (the plain-file store at `<data>/store`, and the host's
//! shared role selection at `<data>/selection`; ADR-3756 revision 2), and
//! talks to it over HTTP. Persistence is a process-wide singleton in
//! `terraphim_persistence`, so a separate process per scenario is what lets
//! one test make its data directory read-only. The store has no locks, so the
//! test reads what the server persisted from the live store directly.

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
        set_tree_mode(&self.data_dir, 0o755);
    }
}

struct Launch<'a> {
    bind_ip: &'a str,
    env: Vec<(&'a str, &'a str)>,
    /// Unix only: once the server is up, makes every directory under the data
    /// directory read-only via mode bits, so neither the shared selection nor
    /// the store (which the start-up probe has already created) can be
    /// written.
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
    std::fs::write(
        settings_dir.join("settings.toml"),
        format!(
            "server_hostname = \"{bind}\"\napi_endpoint = \"http://{bind}/api\"\n\
             initialized = true\ndefault_data_path = \"{data}\"\n\n\
             [profiles.file]\ntype = \"file\"\nroot = \"{store}\"\n",
            data = data_dir.display(),
            store = store_root(&data_dir).display(),
        ),
    )
    .expect("write settings");
    let config_path = root.join("config.json");
    std::fs::write(&config_path, test_config(&haystack).to_string()).expect("write config");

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
    #[cfg(unix)]
    if launch.read_only_persistence {
        assert!(
            store_root(&server.data_dir).join("FORMAT").is_file(),
            "the start-up probe created the store"
        );
        set_tree_mode(&server.data_dir, 0o555);
    }
    server
}

/// Spawn the real binary on the settings, config and data under `root`.
fn spawn_server(root: &Path, env: &[(String, String)]) -> Child {
    spawn_server_with(root, env, "server.log", None)
}

/// [`spawn_server`] logging to `log_name`, and, on Unix, with the process's
/// file size limit (`RLIMIT_FSIZE`) set to `max_file_bytes`: any write that
/// would grow a file past it fails with `EFBIG` (SIGXFSZ is ignored, so the
/// process is not killed).
fn spawn_server_with(
    root: &Path,
    env: &[(String, String)],
    log_name: &str,
    max_file_bytes: Option<u64>,
) -> Child {
    let home = root.join("home");
    let xdg_config = root.join("xdg-config");
    let settings_dir = xdg_config.join("terraphim");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join(log_name))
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
    #[cfg(unix)]
    if let Some(limit) = max_file_bytes {
        use std::os::unix::process::CommandExt;
        // SAFETY: runs in the forked child before exec and calls only
        // async-signal-safe functions (signal, setrlimit).
        unsafe {
            command.pre_exec(move || {
                libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
                let rlimit = libc::rlimit {
                    rlim_cur: limit as libc::rlim_t,
                    rlim_max: limit as libc::rlim_t,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &rlimit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    assert!(max_file_bytes.is_none(), "file size limits need Unix");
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

/// The server's plain-file store under the data directory.
fn store_root(data_dir: &Path) -> PathBuf {
    data_dir.join("store")
}

/// The host's shared role selection under the data directory.
fn selection_file(data_dir: &Path) -> terraphim_persistence::selection::SelectionFile {
    terraphim_persistence::selection::SelectionFile::new(terraphim_persistence::selection::dir_in(
        data_dir,
    ))
}

/// Sets the mode of `dir` and of every directory beneath it.
#[cfg(unix)]
fn set_tree_mode(dir: &Path, mode: u32) {
    // Parents are opened up first and closed last, so the walk can always
    // read the next level.
    if mode & 0o200 != 0 {
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode));
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                set_tree_mode(&entry.path(), mode);
            }
        }
    }
    if mode & 0o200 == 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode))
            .expect("set directory mode");
    }
}

/// The persisted `server_config.json` exactly as stored in the server's file
/// store, read from the live store through the persistence crate (the store
/// has no locks; every write the server acknowledged was synced and renamed
/// into place).
fn stored_config(server: &Server) -> Value {
    stored_config_if_any(server).expect("persisted server_config.json")
}

/// [`stored_config`], or `None` when no config has been persisted yet (the
/// server started from `--config` and nothing was written since). Any other
/// storage error fails the test.
fn stored_config_if_any(server: &Server) -> Option<Value> {
    let mut settings = terraphim_settings::DeviceSettings::default_embedded();
    settings.default_data_path = server.data_dir.display().to_string();
    settings.profiles = [(
        "file".to_string(),
        [
            ("type".to_string(), "file".to_string()),
            (
                "root".to_string(),
                store_root(&server.data_dir).display().to_string(),
            ),
        ]
        .into_iter()
        .collect(),
    )]
    .into();
    // Built without the probe, which would write: the store may be read-only.
    let storage =
        terraphim_persistence::DeviceStorage::from_settings_lazy(settings).expect("file profile");
    let store = storage.profile("file").expect("file profile");
    let raw = std::thread::spawn(move || {
        tokio::runtime::Runtime::new()
            .expect("runtime")
            .block_on(async {
                match store.read("server_config.json").await {
                    Ok(raw) => Some(raw),
                    Err(e) if e.is_not_found() => None,
                    Err(e) => panic!("reading server_config.json: {e:?}"),
                }
            })
    })
    .join()
    .expect("read thread");
    raw.map(|raw| serde_json::from_slice(&raw).expect("stored config is JSON"))
}

/// The host's shared selected role, if one has been selected.
fn shared_role(server: &Server) -> Option<String> {
    selection_file(&server.data_dir)
        .role()
        .expect("read the shared role selection")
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

// Relies on Unix permission bits to make the data directory unwritable once the
// server is up. Each write fails at the step it should, and memory and the
// durable state are unchanged (ADR-3756 revision 2):
// - a role change, through either endpoint, fails at the shared selection,
//   which is written before the config;
// - a change of other fields only fails at the config save in the store.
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
    let log = server_log(&server);
    assert_eq!(
        log.matches("Failed to write the shared role selection")
            .count(),
        2,
        "both role changes fail at the selection; server log:\n{log}"
    );
    assert!(
        !log.contains("Failed to persist configuration"),
        "server log:\n{log}"
    );

    // No role change: the config save itself fails in the read-only store.
    config["selected_role"] = json!("Engineer");
    let response = post_config(&server, &config, Some(&etag)).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let log = server_log(&server);
    assert!(
        log.contains("Failed to persist configuration"),
        "server log:\n{log}"
    );

    let (after, etag_after) = read_config(&server).await;
    assert_eq!(etag_after, etag);
    assert_eq!(after["global_shortcut"], "Ctrl+Shift+T");
    assert_eq!(after["selected_role"], "Engineer");
    // Nothing reached durable storage either: the server started from
    // --config and every write failed, so no config was ever persisted.
    assert_eq!(shared_role(&server), None);
    assert_eq!(stored_config_if_any(&server), None);
}

/// The config save itself fails (a real I/O error, not a stand-in): the server
/// is restarted with a file size limit of 1 MiB, so writing a config of about
/// 1.5 MB to the store gets `EFBIG`, while the shared selection's role record
/// (a few dozen bytes) is written. The API answers 500, the running config is
/// unchanged, the role written first is put back, and after a restart without
/// the limit the durable config is unchanged too.
#[cfg(unix)]
#[tokio::test]
async fn config_save_failure_returns_500_and_rolls_back_the_selection() {
    const FILE_SIZE_LIMIT: u64 = 1 << 20;
    let mut server = start(Launch::with_key()).await;
    // One successful write without the limit, so there is a durable config
    // to compare against.
    let (mut config, etag) = read_config(&server).await;
    config["global_shortcut"] = json!("Ctrl+Alt+R");
    assert_eq!(
        post_config(&server, &config, Some(&etag)).await.status(),
        StatusCode::OK
    );
    let durable_before = stored_config(&server);
    assert_eq!(durable_before["global_shortcut"], "Ctrl+Alt+R");
    assert_eq!(shared_role(&server), None);

    let _ = server.child.kill();
    let _ = server.child.wait();
    server.child = spawn_server_with(
        server.dir.path(),
        &server.env,
        "server-limited.log",
        Some(FILE_SIZE_LIMIT),
    );
    wait_ready(&mut server).await;

    // About 1.5 MB of random text, over the limit and under axum's 2 MB
    // request body limit.
    let mut noise = vec![0u8; 1_500_000];
    std::io::Read::read_exact(
        &mut std::fs::File::open("/dev/urandom").expect("urandom"),
        &mut noise,
    )
    .expect("random bytes");
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let noise: String = noise
        .iter()
        .map(|b| ALPHABET[(b & 63) as usize] as char)
        .collect();

    // The server starts from --config, so after the restart its running
    // config is the file's again; compare against what it runs now.
    let (running, etag) = read_config(&server).await;
    let mut config = running.clone();
    config["global_shortcut"] = json!(noise);
    config["selected_role"] = json!("Reviewer");
    let response = post_config(&server, &config, Some(&etag)).await;
    let log =
        std::fs::read_to_string(server.dir.path().join("server-limited.log")).unwrap_or_default();
    assert_eq!(
        response.status(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "the save must fail under the file size limit; server log:\n{log}"
    );
    // The failure is the config save, not the selection write before it.
    assert!(
        log.contains("Failed to persist configuration"),
        "server log:\n{log}"
    );
    assert!(
        !log.contains("Failed to write the shared role selection"),
        "server log:\n{log}"
    );

    let (after, etag_after) = read_config(&server).await;
    assert_eq!(etag_after, etag);
    assert_eq!(after, running);
    assert_eq!(after["selected_role"], "Engineer");
    // No role was selected before the request, so none is selected again.
    assert_eq!(shared_role(&server), None);
    assert_eq!(stored_config(&server), durable_before);

    // Durable state after a restart without the limit.
    restart(&mut server).await;
    assert_eq!(stored_config(&server), durable_before);
    let (after_restart, _) = read_config(&server).await;
    assert_eq!(after_restart["selected_role"], "Engineer");
}

/// A role chosen through `POST /config/selected_role` is written to the
/// shared selection only: the persisted config is not rewritten (ADR-3756
/// revision 2, decision Q2). A role written there by another process (here
/// this test, through the same persistence code the CLI uses) is what the
/// server then reports.
#[tokio::test]
async fn selected_role_is_shared_through_the_selection_store() {
    let server = start(Launch::with_key()).await;
    let (_, etag) = read_config(&server).await;
    assert_eq!(shared_role(&server), None);
    let durable_before = stored_config_if_any(&server);

    let response = post_selected_role(&server, "Reviewer", Some(&etag)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(shared_role(&server).as_deref(), Some("Reviewer"));
    assert_eq!(stored_config_if_any(&server), durable_before);
    let (config, etag_reviewer) = read_config(&server).await;
    assert_eq!(config["selected_role"], "Reviewer");

    // Another process changes the selection.
    let cli = selection_file(&server.data_dir);
    cli.set_role(Some("Engineer"))
        .expect("write the shared role");
    let (config, etag_after) = read_config(&server).await;
    assert_eq!(config["selected_role"], "Engineer");
    // The ETag follows the content: a write with the tag read while Reviewer
    // was selected is now stale.
    assert_ne!(etag_after, etag_reviewer);
    assert_eq!(
        post_selected_role(&server, "Reviewer", Some(&etag_reviewer))
            .await
            .status(),
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(shared_role(&server).as_deref(), Some("Engineer"));

    // A project's choice is a separate record: the server's role write
    // leaves it as it was.
    let project = "a".repeat(64);
    cli.set_project(&project, Some("Reviewer"))
        .expect("write a project choice");
    let response = post_selected_role(&server, "Reviewer", Some(&etag_after)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(shared_role(&server).as_deref(), Some("Reviewer"));
    assert_eq!(
        cli.project(&project).expect("read the project choice"),
        Some(Some("Reviewer".to_string()))
    );

    // A role the server does not configure is ignored, not adopted.
    cli.set_role(Some("NoSuchRole"))
        .expect("write the shared role");
    let (config, _) = read_config(&server).await;
    assert_eq!(config["selected_role"], "Reviewer");
    assert_eq!(stored_config_if_any(&server), durable_before);
}

/// Waits for a server that must not start: returns its exit status and log.
async fn expect_start_failure(server: &mut Server, log_name: &str) -> String {
    for _ in 0..240 {
        if let Some(status) = server.child.try_wait().expect("poll child") {
            let log = std::fs::read_to_string(server.dir.path().join(log_name)).unwrap_or_default();
            assert!(!status.success(), "start-up must fail; server log:\n{log}");
            return log;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let log = std::fs::read_to_string(server.dir.path().join(log_name)).unwrap_or_default();
    panic!("the server kept running with unusable storage; server log:\n{log}");
}

/// Storage opens lazily from 3.0.0, so the server probes it at start-up
/// (ADR-3756 revision 2): a file store whose root cannot be created, and a
/// profile with a removed scheme, each stop start-up with the reason.
#[tokio::test]
async fn unusable_storage_stops_start_up() {
    let mut server = start(Launch::with_key()).await;
    let _ = server.child.kill();
    let _ = server.child.wait();
    let settings_path = server
        .dir
        .path()
        .join("xdg-config")
        .join("terraphim")
        .join("settings.toml");
    let good = std::fs::read_to_string(&settings_path).expect("read settings");
    let store = store_root(&server.data_dir).display().to_string();
    assert!(good.contains(&store), "settings name the store: {good}");

    // The root is a regular file: the probe cannot create the store.
    let blocker = server.dir.path().join("not-a-directory");
    std::fs::write(&blocker, b"x").expect("write a plain file");
    std::fs::write(
        &settings_path,
        good.replace(&store, &blocker.join("store").display().to_string()),
    )
    .expect("write settings");
    server.child = spawn_server_with(server.dir.path(), &server.env, "bad-root.log", None);
    let log = expect_start_failure(&mut server, "bad-root.log").await;
    assert!(
        log.contains("storage failed its start-up probe"),
        "server log:\n{log}"
    );

    // A 1.x redb profile is a start-up error that names the profile.
    let redb = good.replace(
        &format!("[profiles.file]\ntype = \"file\"\nroot = \"{store}\"\n"),
        &format!(
            "[profiles.redb]\ntype = \"redb\"\ndatadir = \"{}\"\ntable = \"terraphim\"\n",
            server.data_dir.join("terraphim.redb").display()
        ),
    );
    assert_ne!(redb, good, "the file profile was replaced");
    std::fs::write(&settings_path, redb).expect("write settings");
    server.child = spawn_server_with(server.dir.path(), &server.env, "redb.log", None);
    let log = expect_start_failure(&mut server, "redb.log").await;
    assert!(
        log.contains("storage settings are not usable") && log.contains("redb"),
        "server log:\n{log}"
    );

    // The same data with the good settings starts again.
    std::fs::write(&settings_path, good).expect("write settings");
    restart(&mut server).await;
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

    let durable_before = stored_config_if_any(&server);
    let response = post_selected_role(&server, "Reviewer", Some(&etag)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["config"]["selected_role"], "Reviewer");
    // The role is persisted in the shared selection, not by rewriting the
    // Config (ADR-3756 revision 2, decision Q2).
    assert_eq!(shared_role(&server).as_deref(), Some("Reviewer"));
    assert_eq!(stored_config_if_any(&server), durable_before);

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
/// is 412, and none of the rejected candidates reaches the durable store.
/// Afterwards the durable state matches the in-memory config: a winning
/// config write is the stored config, and a winning role selection is the
/// shared role, with no config stored (the server started from `--config`).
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
    let winner_was_config_write = winners[0].0 % 2 == 0;
    let durable = stored_config_if_any(&server);
    if winner_was_config_write {
        let durable = durable
            .as_ref()
            .expect("the winning config write is stored");
        assert_eq!(durable["global_shortcut"], memory["global_shortcut"]);
        assert_eq!(durable["selected_role"], memory["selected_role"]);
        assert_eq!(memory["selected_role"], "Engineer");
        assert_eq!(shared_role(&server), None);
    } else {
        assert_eq!(durable, None, "a role selection does not store the config");
        assert_eq!(memory["global_shortcut"], config["global_shortcut"]);
        assert_eq!(memory["selected_role"], "Reviewer");
        assert_eq!(shared_role(&server).as_deref(), Some("Reviewer"));
    }

    // A stale write after the race is refused and leaves disk untouched.
    let mut stale = config.clone();
    stale["global_shortcut"] = json!("Ctrl+Alt+Stale");
    assert_eq!(
        post_config(&server, &stale, Some(&etag)).await.status(),
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(stored_config_if_any(&server), durable);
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
/// Engineer, in order, as persisted in the store.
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
/// secret on an unchanged redacted round trip, as persisted in the store.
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
/// naming its path, and neither memory nor the store changes.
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
