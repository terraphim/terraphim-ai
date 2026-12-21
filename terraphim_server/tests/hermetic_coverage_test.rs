//! Every in-process server test runs on the hermetic test host.
//!
//! A test that opens storage (directly, through `ConfigState`, or through an
//! in-process server or router) before `common::use_hermetic_settings()` runs
//! reads the host's real settings and can write the host's real data
//! directory. That happened on bigbox on 2026-12-14 (terraphim-ai#3768): a
//! workspace test run wrote `~/.terraphim/selection/kv/@/role`. Review round 1
//! of #3768 then found five test files the first rollout of the helper had
//! missed. This test scans the integration-test sources so a new or edited
//! test file cannot miss it again.

use std::path::Path;

/// Calls that open storage or start a server in this process.
const OPENS_STORAGE: &[&str] = &[
    "build_router_for_tests(",
    "ConfigState::new(",
    "axum_server(",
    "axum_server_with_security(",
    "load_documents_by_ids(",
    "DeviceStorage::",
    "Persistable",
];

/// Files that open storage without the helper, and why that is hermetic.
const EXEMPT: &[(&str, &str)] = &[
    (
        "config_security_test.rs",
        "starts each server as a child process with its own temporary settings, and \
         reads that server's store through explicit settings (from_settings_lazy)",
    ),
    (
        "shipped_settings_test.rs",
        "loads each settings file in a child process with its own data directory",
    ),
    (
        "terraphim_graph_search_test.rs",
        "every test calls DeviceStorage::init_memory_only() before opening storage",
    ),
    (
        "hermetic_coverage_test.rs",
        "this file only names the storage calls it scans for",
    ),
];

fn count_test_fns(source: &str) -> usize {
    source
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            line.starts_with("#[tokio::test") || line.starts_with("#[test]")
        })
        .count()
}

#[test]
fn every_test_that_opens_storage_uses_the_hermetic_host() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut checked = 0;
    let mut missing = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("read the tests directory") {
        let path = entry.expect("tests directory entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let source = std::fs::read_to_string(&path).expect("read a test file");
        if !OPENS_STORAGE.iter().any(|call| source.contains(call)) {
            continue;
        }
        if let Some((_, reason)) = EXEMPT.iter().find(|(file, _)| *file == name) {
            assert!(!reason.is_empty());
            continue;
        }
        checked += 1;
        let tests = count_test_fns(&source);
        let calls = source.matches("use_hermetic_settings()").count();
        if calls < tests {
            missing.push(format!("{name}: {tests} tests, {calls} helper calls"));
        }
    }
    assert!(
        checked > 0,
        "no test file opens storage; the scan found nothing"
    );
    assert!(
        missing.is_empty(),
        "these test files open storage but not every test calls \
         common::use_hermetic_settings() first:\n{}",
        missing.join("\n")
    );
}

#[test]
fn the_exemptions_name_files_that_exist() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    for (file, _) in EXEMPT {
        assert!(
            dir.join(file).is_file(),
            "exempt file {file} does not exist"
        );
    }
}
