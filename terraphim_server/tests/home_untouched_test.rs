//! The in-process test server never touches the real HOME of the person
//! running the tests (terraphim-ai#3756). From 3.0 the server writes the
//! host's shared role selection to its data directory, so a test on the
//! host's own settings would write their `~/.terraphim`.
//!
//! This test starts the server in-process on the shared hermetic test host
//! ([`common::use_hermetic_settings`]), makes every kind of write the server
//! makes (a role selection, a whole-config save, a document), checks that
//! each one landed in the temporary host, and then that the real HOME's
//! `~/.terraphim` and `~/.config/terraphim` are byte for byte as before.

mod common;

use std::net::SocketAddr;

use serde_json::{Value, json};
use serial_test::serial;
use terraphim_config::{Config, ConfigState};
use terraphim_server::{ServerSecurity, axum_server_with_security};

const API_KEY: &str = "home-untouched-test-key-0123456789";

fn test_config() -> Config {
    let role = |name: &str, short: &str| {
        json!({
            "shortname": short,
            "name": name,
            "relevance_function": "title-scorer",
            "terraphim_it": false,
            "theme": "spacelab",
            "kg": null,
            "haystacks": [],
            "extra": {}
        })
    };
    serde_json::from_value(json!({
        "id": "Server",
        "global_shortcut": "Ctrl+Shift+T",
        "roles": {
            "Engineer": role("Engineer", "eng"),
            "Reviewer": role("Reviewer", "rev"),
        },
        "default_role": "Engineer",
        "selected_role": "Engineer"
    }))
    .expect("test config")
}

async fn config_and_etag(client: &reqwest::Client, base: &str) -> (Value, String) {
    let response = client
        .get(format!("{base}/config"))
        .bearer_auth(API_KEY)
        .send()
        .await
        .expect("GET /config");
    assert!(response.status().is_success(), "{}", response.status());
    let etag = response.headers()["etag"].to_str().unwrap().to_string();
    let body: Value = response.json().await.expect("config JSON");
    (body["config"].clone(), etag)
}

#[tokio::test]
#[serial]
async fn server_writes_land_in_the_test_host_not_the_real_home() {
    let host = common::use_hermetic_settings();

    let port = portpicker::pick_unused_port().expect("free port");
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut config = test_config();
    let config_state = ConfigState::new(&mut config).await.expect("config state");
    tokio::spawn(async move {
        axum_server_with_security(addr, config_state, ServerSecurity::with_api_key(API_KEY))
            .await
            .expect("server");
    });
    common::wait_for_server_ready(addr).await;
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // A role selection: the shared selection's role record.
    let (_, etag) = config_and_etag(&client, &base).await;
    let response = client
        .post(format!("{base}/config/selected_role"))
        .bearer_auth(API_KEY)
        .header("If-Match", &etag)
        .json(&json!({ "selected_role": "Reviewer" }))
        .send()
        .await
        .expect("POST /config/selected_role");
    assert!(response.status().is_success(), "{}", response.status());

    // A whole-config save: the config record in the store.
    let (mut config, etag) = config_and_etag(&client, &base).await;
    config["global_shortcut"] = json!("Ctrl+Alt+H");
    let response = client
        .post(format!("{base}/config"))
        .bearer_auth(API_KEY)
        .header("If-Match", &etag)
        .json(&config)
        .send()
        .await
        .expect("POST /config");
    assert!(response.status().is_success(), "{}", response.status());

    // A document: a cache record in the store.
    let response = client
        .post(format!("{base}/documents"))
        .json(&json!({
            "id": "home-untouched-doc",
            "title": "home untouched",
            "url": "home-untouched",
            "body": "a document saved by the home-untouched test"
        }))
        .send()
        .await
        .expect("POST /documents");
    assert!(response.status().is_success(), "{}", response.status());

    // Every write is in the temporary host.
    let selection = terraphim_persistence::selection::SelectionFile::new(
        terraphim_persistence::selection::dir_in(&host.data_dir),
    );
    assert_eq!(selection.role().unwrap().as_deref(), Some("Reviewer"));
    let store = host.data_dir.join("store");
    assert!(store.join("FORMAT").is_file() || store.join("kv").is_dir());
    let files: Vec<_> = walk_files(&store.join("kv"));
    assert!(
        files.iter().any(|f| f.contains("server_config")),
        "the config record is in the test store: {files:?}"
    );
    assert!(
        files
            .iter()
            .any(|f| f.contains("home") && f.contains("untouched")),
        "the document is in the test store: {files:?}"
    );

    host.assert_real_home_untouched();
}

fn walk_files(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk_files(&path));
            } else {
                out.push(path.display().to_string());
            }
        }
    }
    out
}
