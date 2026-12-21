// ---- Recorder: appended by scripts/serde-yaml-oracle/record.sh to a copy of
// this file in a checkout where serde_yaml 0.9.34 is still a dev-dependency.
// Every comparison runs live against serde_yaml before anything is written.

#[test]
fn record_serde_yaml_results() {
    let mut recorded = Vec::new();
    for target in targets() {
        let config = config(target);
        let json = serde_json::to_value(&config).unwrap();

        let ours = terraphim_yaml::to_string(&config).unwrap();
        assert_eq!(ours, terraphim_yaml::to_string(&config).unwrap());
        let read_by_reference: BuildConfig = serde_yaml::from_str(&ours)
            .unwrap_or_else(|e| panic!("serde_yaml cannot read:\n{ours}\n{e}"));
        assert_eq!(read_by_reference, config, "{ours}");

        let theirs = serde_yaml::to_string(&config).unwrap();
        let read_theirs: BuildConfig = terraphim_yaml::from_str(&theirs)
            .unwrap_or_else(|e| panic!("cannot read serde_yaml's text:\n{theirs}\n{e}"));
        assert_eq!(read_theirs, config, "{theirs}");

        recorded.push(serde_json::json!({
            "config": json,
            "ours": ours,
            "serde_yaml_reads_ours": serde_json::to_value(&read_by_reference).unwrap(),
            "serde_yaml_wrote": theirs,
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
