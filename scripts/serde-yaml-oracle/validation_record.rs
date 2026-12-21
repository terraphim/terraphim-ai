// ---- Recorder: appended by scripts/serde-yaml-oracle/record.sh to a copy of
// this file in a checkout where serde_yaml 0.9.34 is still a dev-dependency.
// Every comparison runs live against serde_yaml before anything is written.

#[test]
fn record_serde_yaml_results() {
    let report = pinned_report();
    let yaml = report_yaml();
    assert_eq!(
        yaml,
        report_yaml(),
        "the pinned report must write the same text"
    );
    let expected = serde_json::to_value(&report).unwrap();

    let reference: ValidationReport = serde_yaml::from_str(&yaml).unwrap();
    let serde_yaml_report = serde_json::to_value(&reference).unwrap();
    assert_eq!(serde_yaml_report, expected, "{yaml}");
    let value: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
    assert_eq!(value, serde_yaml::to_value(&report).unwrap(), "{yaml}");

    let fixture = serde_json::json!({
        "recorded_from": "serde_yaml 0.9.34",
        "input": yaml,
        "serde_yaml_report": serde_yaml_report,
        "serde_yaml_value": serde_json::to_value(&value).unwrap(),
    });
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = serde_json::to_string_pretty(&fixture).unwrap() + "\n";
    std::fs::write(&path, &text).unwrap();
    // Also on stdout, for a recording made on another host.
    println!("SERDE_YAML_FIXTURE_BEGIN {FIXTURE}\n{text}SERDE_YAML_FIXTURE_END");
}
