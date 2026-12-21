//! Action metadata must read the same with terraphim_yaml as it did with
//! serde_yaml 0.9: the captured PR #230 action files, and defaults that YAML
//! resolves differently by type, deserialise into the same `ActionMetadata`
//! (#3678).
//!
//! serde_yaml is deprecated and depends on unsafe-libyaml (RUSTSEC-2024-0449),
//! so this crate does not depend on it, not even for tests (#3699). Its
//! results were recorded once, from serde_yaml 0.9.34 at terraphim-ai
//! `ebb57fef`, into `tests/fixtures/serde_yaml-0.9.34/action_metadata.json`.
//! `scripts/serde-yaml-oracle/record.sh` re-records them.
//!
//! The replay is strict: the inputs must be the recorded inputs, in order, and
//! each result must equal the recorded one.

use std::path::{Path, PathBuf};

use super::ActionMetadata;

/// The inputs: every PR #230 action file (sorted by name), then one action
/// per default value.
pub(super) fn cases() -> Vec<(String, String)> {
    let actions = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pr230/actions");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&actions)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    assert_eq!(files.len(), 3, "PR #230 action fixtures");
    let mut cases: Vec<(String, String)> = files
        .iter()
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(path).unwrap())
        })
        .collect();
    for default in [
        "0755",
        "yes",
        "on",
        "true",
        "\"true\"",
        "1.50",
        "10",
        "0x1A",
        "~",
        "",
        "!custom x",
        "'${{ github.token }}'",
        "[a, b]",
        "{k: v}",
    ] {
        cases.push((
            format!("default: {default}"),
            format!(
                "inputs:\n  v:\n    default: {default}\n    required: false\nruns:\n  using: node20\n  main: index.js\n"
            ),
        ));
    }
    cases
}

/// `ActionMetadata` as text, with `inputs` sorted by name. It distinguishes
/// everything the derived `PartialEq` does: every field is printed with its
/// derived `Debug`, and the only unordered collection (`inputs`, a `HashMap`)
/// is sorted first.
pub(super) fn canonical(metadata: &ActionMetadata) -> String {
    let mut inputs: Vec<_> = metadata.inputs.iter().collect();
    inputs.sort_by(|a, b| a.0.cmp(b.0));
    format!("inputs: {inputs:?}\nruns: {:?}", metadata.runs)
}

pub(super) const FIXTURE: &str = "tests/fixtures/serde_yaml-0.9.34/action_metadata.json";

#[derive(serde::Deserialize)]
struct Recorded {
    recorded_from: String,
    cases: Vec<RecordedCase>,
}

#[derive(serde::Deserialize)]
struct RecordedCase {
    name: String,
    input: String,
    serde_yaml: String,
}

#[test]
fn action_metadata_reads_the_same_as_serde_yaml() {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE))
        .expect("recorded serde_yaml results");
    let recorded: Recorded = serde_json::from_str(&text).unwrap();
    assert_eq!(recorded.recorded_from, "serde_yaml 0.9.34");

    let cases = cases();
    assert_eq!(
        cases
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        recorded
            .cases
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        "the inputs changed; re-record with scripts/serde-yaml-oracle/record.sh"
    );
    for ((name, input), reference) in cases.iter().zip(&recorded.cases) {
        assert_eq!(input, &reference.input, "{name}: input changed; re-record");
        let ours: ActionMetadata = terraphim_yaml::from_str(input).unwrap();
        assert_eq!(canonical(&ours), reference.serde_yaml, "{name}");
    }
}
