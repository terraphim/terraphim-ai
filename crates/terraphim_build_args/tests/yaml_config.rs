//! `BuildConfig` YAML files: written and read through terraphim_yaml, and
//! compatible in both directions with files written by serde_yaml 0.9, which
//! this crate used before #3678.
//!
//! serde_yaml is deprecated and depends on unsafe-libyaml (RUSTSEC-2024-0449),
//! so this crate does not depend on it, not even for tests (#3699). Its
//! results were recorded once, from serde_yaml 0.9.34 at terraphim-ai
//! `ebb57fef`, into `tests/fixtures/serde_yaml-0.9.34/build_config.json`:
//! what serde_yaml read from the text terraphim_yaml writes, and the text
//! serde_yaml itself wrote. `scripts/serde-yaml-oracle/record.sh` re-records
//! them.
//!
//! The build id and timestamp are pinned, so the text is the same on every
//! run. The replay is strict: the configurations and the text terraphim_yaml
//! writes must be the recorded ones.

use std::path::Path;

use terraphim_build_args::{BuildConfig, BuildTarget};

const FIXTURE: &str = "tests/fixtures/serde_yaml-0.9.34/build_config.json";

fn config(target: BuildTarget) -> BuildConfig {
    let mut config = BuildConfig::builder()
        .target(target)
        .environment("production")
        .custom_arg("0755", "yes")
        .custom_arg("on", "1.50")
        .custom_arg("RUSTFLAGS", "-C target-cpu=native")
        .custom_arg("quote", "it's \"quoted\"\nand: multi-line")
        .build()
        .unwrap();
    config.metadata.build_id = "5c0b2e7a-9d41-4f3e-8a6c-1b2d3e4f5a60".to_string();
    config.metadata.timestamp = chrono::DateTime::parse_from_rfc3339("2026-12-12T21:00:00.5Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    config
}

fn targets() -> Vec<BuildTarget> {
    vec![
        BuildTarget::NativeRelease,
        BuildTarget::NativeDebug,
        BuildTarget::CrossCompile("x86_64-unknown-linux-gnu".to_string()),
        BuildTarget::Docker,
        BuildTarget::Earthly("+build".to_string()),
        BuildTarget::Custom("0755".to_string()),
    ]
}

#[derive(serde::Deserialize)]
struct Recorded {
    recorded_from: String,
    cases: Vec<RecordedCase>,
}

#[derive(serde::Deserialize)]
struct RecordedCase {
    /// The configuration, as JSON.
    config: serde_json::Value,
    /// The text terraphim_yaml wrote for it.
    ours: String,
    /// What serde_yaml read from `ours`, as JSON.
    serde_yaml_reads_ours: serde_json::Value,
    /// The text serde_yaml wrote for the configuration.
    serde_yaml_wrote: String,
}

fn recorded() -> Vec<(BuildConfig, RecordedCase)> {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE))
        .expect("recorded serde_yaml results");
    let recorded: Recorded = serde_json::from_str(&text).unwrap();
    assert_eq!(recorded.recorded_from, "serde_yaml 0.9.34");
    let configs: Vec<BuildConfig> = targets().into_iter().map(config).collect();
    assert_eq!(
        configs.len(),
        recorded.cases.len(),
        "the inputs changed; re-record with scripts/serde-yaml-oracle/record.sh"
    );
    configs.into_iter().zip(recorded.cases).collect()
}

#[test]
fn yaml_text_is_compatible_with_serde_yaml_both_ways() {
    for (config, case) in recorded() {
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(json, case.config, "the input changed; re-record");

        let ours = terraphim_yaml::to_string(&config).unwrap();
        assert_eq!(ours, case.ours, "the written text changed; re-record");
        assert_eq!(case.serde_yaml_reads_ours, json, "serde_yaml read:\n{ours}");
        let read_by_us: BuildConfig = terraphim_yaml::from_str(&ours).unwrap();
        assert_eq!(read_by_us, config, "{ours}");

        let theirs = &case.serde_yaml_wrote;
        let read_theirs: BuildConfig = terraphim_yaml::from_str(theirs)
            .unwrap_or_else(|e| panic!("cannot read serde_yaml's text:\n{theirs}\n{e}"));
        assert_eq!(read_theirs, config, "{theirs}");
    }
}

#[test]
fn to_file_and_from_file_round_trip_yaml() {
    let dir = tempfile::tempdir().unwrap();
    for (i, (config, case)) in recorded().into_iter().enumerate() {
        for name in [format!("build-{i}.yaml"), format!("build-{i}.yml")] {
            let path = dir.path().join(name);
            let path = path.to_str().unwrap();
            config.to_file(path).unwrap();
            assert_eq!(BuildConfig::from_file(path).unwrap(), config);
            // serde_yaml read this text as `config` (recorded).
            let text = std::fs::read_to_string(path).unwrap();
            assert_eq!(text, case.ours, "{path}");
            assert_eq!(
                case.serde_yaml_reads_ours,
                serde_json::to_value(&config).unwrap()
            );
        }
    }
}
