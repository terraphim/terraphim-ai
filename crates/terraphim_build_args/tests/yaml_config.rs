//! `BuildConfig` YAML files: written and read through terraphim_yaml, and
//! compatible in both directions with files written by serde_yaml 0.9, which
//! this crate used before #3678.

use terraphim_build_args::{BuildConfig, BuildTarget};

fn config(target: BuildTarget) -> BuildConfig {
    BuildConfig::builder()
        .target(target)
        .environment("production")
        .custom_arg("0755", "yes")
        .custom_arg("on", "1.50")
        .custom_arg("RUSTFLAGS", "-C target-cpu=native")
        .custom_arg("quote", "it's \"quoted\"\nand: multi-line")
        .build()
        .unwrap()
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

#[test]
fn yaml_text_is_compatible_with_serde_yaml_both_ways() {
    for target in targets() {
        let config = config(target);

        let ours = terraphim_yaml::to_string(&config).unwrap();
        let read_by_reference: BuildConfig = serde_yaml::from_str(&ours)
            .unwrap_or_else(|e| panic!("serde_yaml cannot read:\n{ours}\n{e}"));
        assert_eq!(read_by_reference, config, "{ours}");
        let read_by_us: BuildConfig = terraphim_yaml::from_str(&ours).unwrap();
        assert_eq!(read_by_us, config, "{ours}");

        let theirs = serde_yaml::to_string(&config).unwrap();
        let read_theirs: BuildConfig = terraphim_yaml::from_str(&theirs)
            .unwrap_or_else(|e| panic!("cannot read serde_yaml's text:\n{theirs}\n{e}"));
        assert_eq!(read_theirs, config, "{theirs}");
    }
}

#[test]
fn to_file_and_from_file_round_trip_yaml() {
    let dir = tempfile::tempdir().unwrap();
    for (i, target) in targets().into_iter().enumerate() {
        let config = config(target);
        for name in [format!("build-{i}.yaml"), format!("build-{i}.yml")] {
            let path = dir.path().join(name);
            let path = path.to_str().unwrap();
            config.to_file(path).unwrap();
            assert_eq!(BuildConfig::from_file(path).unwrap(), config);
            let text = std::fs::read_to_string(path).unwrap();
            assert_eq!(serde_yaml::from_str::<BuildConfig>(&text).unwrap(), config);
        }
    }
}
