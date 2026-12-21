// ---- Recorder: appended by scripts/serde-yaml-oracle/record.sh to a copy of
// this file in a checkout where serde_yaml 0.9.34 is still a dev-dependency.
// Every comparison runs live against serde_yaml before anything is written.

#[test]
fn record_serde_yaml_results() {
    let mut recorded = Vec::new();
    for (name, input) in cases() {
        let ours: ActionMetadata = terraphim_yaml::from_str(&input).unwrap();
        let reference: ActionMetadata = serde_yaml::from_str(&input).unwrap();
        assert_eq!(ours, reference, "{name}");
        assert_eq!(canonical(&ours), canonical(&reference), "{name}");
        recorded.push(serde_json::json!({
            "name": name,
            "input": input,
            "serde_yaml": canonical(&reference),
        }));
    }
    let fixture = serde_json::json!({
        "recorded_from": "serde_yaml 0.9.34",
        "cases": recorded,
    });
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = serde_json::to_string_pretty(&fixture).unwrap() + "\n";
    std::fs::write(&path, &text).unwrap();
    // Also on stdout, for a recording made on another host.
    println!("SERDE_YAML_FIXTURE_BEGIN {FIXTURE}\n{text}SERDE_YAML_FIXTURE_END");
}
