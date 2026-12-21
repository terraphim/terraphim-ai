//! Every settings file in the repository must load through the real settings
//! loader, declare only `memory` and/or `file` profiles, and pass the storage
//! probe the server runs at start-up, so a file that would stop the server
//! cannot ship (ADR-3756 revision 2, terraphim-ai#3756: a removed scheme such
//! as `sqlite`, `redb` or `dashmap` is a start-up error, and a file store
//! whose root cannot be created or written fails the probe).
//!
//! `DeviceStorage` is a process-wide singleton and the settings expand
//! `${TERRAPHIM_DATA_PATH:-~/.terraphim}`, so each file is checked in a child
//! process of this test binary with a cleared environment: HOME,
//! TERRAPHIM_DATA_PATH and the working directory point into a temporary
//! directory, so nothing touches the real home. No mocks: the real loader and
//! real file stores.

use std::path::{Path, PathBuf};
use std::process::Command;

const PHASE_ENV: &str = "SHIPPED_SETTINGS_CHILD";
const FILE_ENV: &str = "SHIPPED_SETTINGS_FILE";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("terraphim_server sits in the repository root")
        .to_path_buf()
}

/// Every settings file in the repository: a `*.toml` or `*.toml.template`
/// with a top-level `[profiles.<name>]` table, found by walking the tree (not
/// a hard-coded list), so a new settings file is covered automatically.
/// Build output, dependencies and VCS metadata are skipped.
fn settings_files() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if !matches!(
                    name.as_str(),
                    "target" | "node_modules" | ".git" | "vendor" | ".bb-vendor" | "dist"
                ) {
                    walk(&path, out);
                }
            } else if (name.ends_with(".toml") || name.ends_with(".toml.template"))
                && std::fs::read_to_string(&path)
                    .map(|t| t.lines().any(|l| l.starts_with("[profiles.")))
                    .unwrap_or(false)
            {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(&repo_root(), &mut out);
    out.sort();
    out
}

/// The walk finds the server's own settings, so an empty or wrong walk
/// cannot let the test below pass vacuously.
#[test]
fn the_walk_finds_the_server_settings() {
    let found = settings_files();
    let root = repo_root();
    for rel in [
        "terraphim_server/default/settings.toml",
        "terraphim_server/default/settings_default_server.toml",
        "terraphim_server/default/settings_rust_engineer_server.toml",
        "terraphim_server/default/settings_system_operator_server.toml",
        "terraphim_server/default/settings_terraphim_engineer_server.toml",
        "terraphim_server/conf/working_settings.toml",
        "terraphim_server/crates/terraphim_settings/default/settings.toml",
    ] {
        assert!(
            found.contains(&root.join(rel)),
            "{rel} not found: {found:?}"
        );
    }
}

#[test]
fn every_settings_file_loads_and_probes_its_storage() {
    let files = settings_files();
    let mut failures = Vec::new();
    for file in &files {
        let rel = file
            .strip_prefix(repo_root())
            .unwrap()
            .display()
            .to_string();
        let root = tempfile::tempdir().unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "child_open_one_settings_file",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", root.path().join("home"))
            .env("TERRAPHIM_DATA_PATH", root.path().join("data"))
            .env("TERRAPHIM_INSTANCE", "shipped-settings-test")
            .env(PHASE_ENV, "1")
            .env(FILE_ENV, file)
            .env("TMPDIR", root.path())
            .current_dir(root.path())
            .output()
            .expect("spawn the child");
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if !out.status.success() || !text.contains("1 passed") {
            failures.push(format!("{rel} ({}):\n{text}", out.status));
        } else {
            println!("ok: {rel}");
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} settings files do not load, or do not probe, with this build:\n{}",
        failures.len(),
        files.len(),
        failures.join("\n")
    );
    println!("{} settings files load and probe", files.len());
}

#[tokio::test]
#[ignore = "child process of every_settings_file_loads_and_probes_its_storage"]
async fn child_open_one_settings_file() {
    if std::env::var(PHASE_ENV).is_err() {
        return;
    }
    let file = PathBuf::from(std::env::var(FILE_ENV).unwrap());
    let dir = Path::new(&std::env::var("TMPDIR").unwrap()).join("settings");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(&file, dir.join("settings.toml")).unwrap();
    let settings = terraphim_settings::DeviceSettings::load_from_env_and_file(Some(dir))
        .unwrap_or_else(|e| panic!("{} does not load: {e}", file.display()));
    assert!(
        !settings.profiles.is_empty(),
        "{} declares no storage profile",
        file.display()
    );
    let declared = settings.profiles.len();
    // from_settings builds every profile and probes it, as the server's
    // start-up does: a file store's root is created and written here.
    let storage = terraphim_persistence::DeviceStorage::from_settings(settings)
        .await
        .unwrap_or_else(|e| panic!("{} does not probe: {e}", file.display()));
    assert_eq!(
        storage.profile_names().count(),
        declared,
        "{}: every declared profile is built",
        file.display()
    );
    // Shipped settings hold only `memory` and/or `file` (owner decision):
    // an opt-in `s3` profile would need a non-default build.
    for (name, store, _) in storage.profiles() {
        assert!(
            matches!(store.scheme(), "memory" | "file"),
            "{}: profile `{name}` is `{}`; shipped settings hold only memory and/or file",
            file.display(),
            store.scheme()
        );
    }
}
