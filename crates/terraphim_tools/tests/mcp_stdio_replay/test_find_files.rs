//! `tests/test_find_files.rs` (10765b3), over stdio.
//!
//! The originals called `McpService::find_files` and `grep_files` in
//! process; here the same arguments go to `terraphim_find_files` and
//! `terraphim_grep` through `tools/call`, and an `Err(ErrorData)` from the
//! service is a JSON-RPC error. The searched workspace is this repository's
//! root rather than terraphim-clients'. The server runs with no arguments,
//! whose desktop profile has no knowledge graph in the hermetic root, so no
//! path scorer is attached, as with the originals' plain `McpService::new`.
//! `find_files_with_kg_scorer_boosts_matching_paths` injects a scorer built
//! in process and is not replayable over stdio.

use serde_json::json;

use crate::support::{HermeticRoot, Server, repo_root};

fn start() -> (HermeticRoot, Server) {
    let root = HermeticRoot::new();
    let server = Server::start(&root, root.path(), &[]);
    (root, server)
}

fn workspace() -> String {
    repo_root().to_string_lossy().into_owned()
}

/// test_find_files.rs:40
#[test]
fn find_files_no_scorer_returns_results() {
    let (_root, mut server) = start();
    let result = server
        .call_tool(
            "terraphim_find_files",
            json!({"query": "lib.rs", "path": workspace(), "limit": 5}),
        )
        .expect("find_files should succeed");
    assert!(
        !result.is_error().unwrap_or(false),
        "expected success, got: {:?}",
        result.content()
    );
    assert!(
        !result.content().is_empty(),
        "expected at least one content item"
    );
    let summary = result.text(0).unwrap_or("");
    assert!(
        summary.contains("lib.rs") || summary.contains("Found"),
        "unexpected summary: {summary}"
    );
}

/// test_find_files.rs:121
#[test]
fn find_files_invalid_path_returns_error() {
    let (_root, mut server) = start();
    let result = server.call_tool(
        "terraphim_find_files",
        json!({"query": "anything", "path": "/tmp/__terraphim_nonexistent_dir_xyz__"}),
    );
    assert!(
        result.is_err(),
        "expected Err for non-existent path, got Ok"
    );
}

/// test_find_files.rs:145
#[test]
fn grep_files_returns_content_matches() {
    let (_root, mut server) = start();
    let result = server
        .call_tool(
            "terraphim_grep",
            json!({"query": "fn new(", "path": workspace(), "limit": 10}),
        )
        .expect("grep_files should succeed");
    assert!(
        !result.is_error().unwrap_or(false),
        "expected success, got: {:?}",
        result.content()
    );
    assert!(
        !result.content().is_empty(),
        "expected at least one content item"
    );
    let summary = result.text(0).unwrap_or("");
    assert!(
        summary.contains("Found") || summary.contains("match"),
        "unexpected summary: {summary}"
    );
    if result.content().len() > 1 {
        let first_match = result.text(1).unwrap_or("");
        assert!(
            first_match.contains(':'),
            "expected file:line:content format, got: {first_match}"
        );
    }
}

/// test_find_files.rs:202
#[test]
fn grep_files_files_mode_returns_paths() {
    let (_root, mut server) = start();
    let result = server
        .call_tool(
            "terraphim_grep",
            json!({"query": "pub fn", "path": workspace(), "limit": 5, "output_mode": "files"}),
        )
        .expect("grep_files should succeed");
    assert!(
        !result.is_error().unwrap_or(false),
        "expected success, got: {:?}",
        result.content()
    );
    for index in 1..result.content().len() {
        if let Some(text) = result.text(index) {
            assert!(!text.is_empty(), "expected non-empty file path line");
        }
    }
}

/// test_find_files.rs:250
#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "APFS refuses non-UTF-8 entry names, so the tree cannot be built here"
)]
#[cfg(unix)]
fn grep_files_refuses_non_utf8_tree() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::tempdir().expect("tempdir");
    // 6 x 250 invalid bytes is 1500 raw, inflating to 4500 under lossy
    // storage, comfortably past fff-search's 4096-byte path buffer.
    let raw = vec![0xFFu8; 250];
    let segment = OsStr::from_bytes(&raw);
    let mut dir = tmp.path().to_path_buf();
    for _ in 0..6 {
        dir = dir.join(segment);
        std::fs::create_dir(&dir).expect("create nested directory");
    }
    std::fs::write(dir.join("payload.rs"), "fn needle() {}\n").expect("write payload");

    let (_root, mut server) = start();
    let err = server
        .call_tool(
            "terraphim_grep",
            json!({"query": "needle", "path": tmp.path().to_string_lossy(), "limit": 10}),
        )
        .expect_err("grep_files over a hostile tree must fail");
    // The JSON-RPC error's `message` is rmcp's `ErrorData::message`.
    let message = err["message"].as_str().unwrap_or_default().to_owned();
    assert!(
        message.contains("not valid UTF-8"),
        "error must say why the tree was refused, got: {message}"
    );
    assert!(
        message.contains("\\xff") || message.contains("\\xFF"),
        "error must name the offending entry's bytes, got: {message}"
    );
}
