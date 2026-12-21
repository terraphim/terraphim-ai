//! The YAML report reads back as the same data, through this crate's YAML
//! library and through serde_yaml 0.9, which wrote it before #3678.
//!
//! serde_yaml is deprecated and depends on unsafe-libyaml (RUSTSEC-2024-0449),
//! so this crate does not depend on it, not even for tests (#3699). Its
//! results were recorded once, from serde_yaml 0.9.34 at terraphim-ai
//! `ebb57fef`, into `tests/fixtures/serde_yaml-0.9.34/yaml_report.json`.
//! `scripts/serde-yaml-oracle/record.sh` re-records them.
//!
//! The report's id, timestamps and metadata are pinned, so the YAML text is
//! the same on every run. The replay is strict: the text must be the recorded
//! text.

use std::path::Path;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::{ReportFormat, ReportMetadata, ValidationReport};
use crate::validators::ValidationSummary;

pub(super) const FIXTURE: &str = "tests/fixtures/serde_yaml-0.9.34/yaml_report.json";

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .with_timezone(&Utc)
}

/// A completed, empty validation summary in a report, with every value that
/// is random or host-dependent pinned.
pub(super) fn pinned_report() -> ValidationReport {
    let mut summary = ValidationSummary::new("1.0.0".to_string());
    summary.complete();
    summary.id = Uuid::from_u128(0x0f3c_7a52_1d9e_4b6a_8c21_5e7f_9a0b_3c4d);
    summary.start_time = at("2026-12-12T21:00:00.123456789Z");
    summary.end_time = Some(at("2026-12-12T21:00:01.5Z"));
    summary.total_duration_ms = 1376;
    let mut report = ValidationReport::from_summary(summary);
    report.id = Uuid::from_u128(0x6b1e_2f40_9c3d_4e8a_b7f2_0d5c_1a9e_8f36);
    report.generated_at = at("2026-12-12T21:00:02Z");
    report.metadata = ReportMetadata {
        environment: "unknown".to_string(),
        validator_version: "1.0.0".to_string(),
        hostname: "host: with a colon".to_string(),
        user: "yes".to_string(),
        os_version: "0755".to_string(),
        rust_version: "1.91.0".to_string(),
    };
    report
}

/// The YAML text of the pinned report.
pub(super) fn report_yaml() -> String {
    pinned_report().generate(&ReportFormat::Yaml).unwrap()
}

#[derive(serde::Deserialize)]
struct Recorded {
    recorded_from: String,
    input: String,
    /// The report serde_yaml read from `input`, as JSON.
    serde_yaml_report: serde_json::Value,
    /// serde_yaml's own `Value` of `input`, as JSON.
    serde_yaml_value: serde_json::Value,
}

#[test]
fn test_yaml_report_reads_back_as_the_same_data() {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE))
        .expect("recorded serde_yaml results");
    let recorded: Recorded = serde_json::from_str(&text).unwrap();
    assert_eq!(recorded.recorded_from, "serde_yaml 0.9.34");

    let report = pinned_report();
    let yaml = report_yaml();
    assert_eq!(
        yaml, recorded.input,
        "the report text changed; re-record with scripts/serde-yaml-oracle/record.sh"
    );
    let expected = serde_json::to_value(&report).unwrap();

    let ours: ValidationReport = terraphim_yaml::from_str(&yaml).unwrap();
    assert_eq!(serde_json::to_value(&ours).unwrap(), expected, "{yaml}");
    assert_eq!(recorded.serde_yaml_report, expected, "{yaml}");
    let ours_value: terraphim_yaml::Value = terraphim_yaml::from_str(&yaml).unwrap();
    assert_eq!(
        serde_json::to_value(&ours_value).unwrap(),
        recorded.serde_yaml_value,
        "{yaml}"
    );
}
