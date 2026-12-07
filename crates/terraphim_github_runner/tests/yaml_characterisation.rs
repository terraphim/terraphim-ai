//! Characterisation tests for `parse_single_workflow_yaml`.
//!
//! They pin how workflow YAML is interpreted (scalar rendering, numeric
//! coercion, aliases, duplicate keys, document shape) so that replacing the
//! YAML library (terraphim-ai#3678) cannot silently change what the native
//! runner executes. Each expectation was recorded against the serde_yaml 0.9
//! implementation before the swap.

use terraphim_github_runner::parse_single_workflow_yaml;

fn workflow(env_block: &str, step_extra: &str) -> String {
    format!(
        "name: char\nenv:\n{env_block}\njobs:\n  only:\n    steps:\n      - run: echo hi\n{step_extra}"
    )
}

#[test]
fn env_scalars_render_as_strings() {
    let yaml = workflow(
        "  S: text\n  B: true\n  I: 42\n  NEG: -3\n  F: 1.50\n  E: 1e3\n  HEX: 0x1A\n  N: ~\n  Q: \"42\"\n  ON: on\n  YES: yes\n  NESTED:\n    a: 1\n  LIST: [1, 2]\n  1: numeric-key",
        "",
    );
    let parsed = parse_single_workflow_yaml(&yaml).expect("parses");
    let env = &parsed.environment;
    assert_eq!(env.get("S").map(String::as_str), Some("text"));
    assert_eq!(env.get("B").map(String::as_str), Some("true"));
    assert_eq!(env.get("I").map(String::as_str), Some("42"));
    assert_eq!(env.get("NEG").map(String::as_str), Some("-3"));
    assert_eq!(env.get("F").map(String::as_str), Some("1.5"));
    assert_eq!(env.get("E").map(String::as_str), Some("1000.0"));
    assert_eq!(env.get("HEX").map(String::as_str), Some("26"));
    assert_eq!(env.get("N").map(String::as_str), Some(""));
    assert_eq!(env.get("Q").map(String::as_str), Some("42"));
    // YAML 1.2 core schema: `on` and `yes` are strings, not booleans.
    assert_eq!(env.get("ON").map(String::as_str), Some("on"));
    assert_eq!(env.get("YES").map(String::as_str), Some("yes"));
    // Mappings, sequences and non-string keys are not environment entries.
    assert!(!env.contains_key("NESTED"));
    assert!(!env.contains_key("LIST"));
    assert!(!env.contains_key("1"));
    assert_eq!(env.len(), 11);
}

#[test]
fn timeout_minutes_accepts_only_non_negative_integers() {
    let cases = [
        ("        timeout-minutes: 5\n", 300),
        ("        timeout-minutes: 0\n", 0),
        ("        timeout-minutes: -1\n", 1800),
        ("        timeout-minutes: 2.5\n", 1800),
        ("        timeout-minutes: \"5\"\n", 1800),
    ];
    for (extra, expected) in cases {
        let parsed = parse_single_workflow_yaml(&workflow("  A: a", extra)).expect("parses");
        assert_eq!(parsed.steps[0].timeout_seconds, expected, "case {extra:?}");
    }
}

#[test]
fn continue_on_error_requires_a_yaml_boolean() {
    let truthy =
        parse_single_workflow_yaml(&workflow("  A: a", "        continue-on-error: true\n"))
            .unwrap();
    assert!(truthy.steps[0].continue_on_error);
    let quoted =
        parse_single_workflow_yaml(&workflow("  A: a", "        continue-on-error: \"true\"\n"))
            .unwrap();
    assert!(!quoted.steps[0].continue_on_error);
}

#[test]
fn first_job_in_document_order_is_used() {
    let yaml = "jobs:\n  zeta:\n    steps:\n      - run: echo zeta\n  alpha:\n    steps:\n      - run: echo alpha\n";
    let parsed = parse_single_workflow_yaml(yaml).unwrap();
    assert_eq!(parsed.steps[0].command, "echo zeta");
}

#[test]
fn anchors_and_aliases_are_resolved() {
    let yaml = "env: &shared\n  A: one\njobs:\n  only:\n    steps:\n      - run: echo hi\n        env: *shared\n";
    let parsed = parse_single_workflow_yaml(yaml).unwrap();
    assert_eq!(parsed.environment.get("A").map(String::as_str), Some("one"));
    assert_eq!(
        parsed.steps[0].environment.get("A").map(String::as_str),
        Some("one")
    );
}

#[test]
fn duplicate_mapping_keys_are_rejected() {
    let yaml = "jobs:\n  only:\n    steps:\n      - run: echo first\n        run: echo second\n";
    let error = parse_single_workflow_yaml(yaml).unwrap_err().to_string();
    assert!(error.contains("not valid YAML"), "{error}");
}

#[test]
fn document_shape_errors() {
    let empty = parse_single_workflow_yaml("").unwrap_err().to_string();
    assert!(empty.contains("has no job"), "{empty}");
    let two_docs = parse_single_workflow_yaml("jobs: {}\n---\njobs: {}\n")
        .unwrap_err()
        .to_string();
    assert!(two_docs.contains("not valid YAML"), "{two_docs}");
    let not_yaml = parse_single_workflow_yaml("jobs: [unclosed\n")
        .unwrap_err()
        .to_string();
    assert!(not_yaml.contains("not valid YAML"), "{not_yaml}");
}

#[test]
fn yaml_one_point_one_words_and_numbers() {
    let yaml = workflow(
        "  NO: no\n  OFF: off\n  Y: y\n  OCT: 0755\n  OCT_O: 0o17\n  BIG: 9223372036854775807\n  INF: .inf\n  NINF: -.inf\n  NAN: .nan\n  TILDE: ~\n  NULLWORD: null\n  EMPTY:",
        "",
    );
    let parsed = parse_single_workflow_yaml(&yaml).expect("parses");
    let env = &parsed.environment;
    let get = |key: &str| env.get(key).map(String::as_str);
    assert_eq!(get("NO"), Some("no"));
    assert_eq!(get("OFF"), Some("off"));
    assert_eq!(get("Y"), Some("y"));
    // A leading zero is not a YAML 1.2 integer, so the value stays a string.
    assert_eq!(get("OCT"), Some("0755"));
    assert_eq!(get("OCT_O"), Some("15"));
    assert_eq!(get("BIG"), Some("9223372036854775807"));
    assert_eq!(get("INF"), Some(".inf"));
    assert_eq!(get("NINF"), Some("-.inf"));
    assert_eq!(get("NAN"), Some(".nan"));
    assert_eq!(get("TILDE"), Some(""));
    assert_eq!(get("NULLWORD"), Some(""));
    assert_eq!(get("EMPTY"), Some(""));
}

#[test]
fn merge_keys_are_not_applied() {
    // serde_yaml 0.9 keeps `<<` as an ordinary key; a mapping value is not an
    // environment entry, so nothing from the merged mapping leaks in.
    let yaml = "base: &base\n  A: one\nenv:\n  <<: *base\n  B: two\njobs:\n  only:\n    steps:\n      - run: echo hi\n";
    let parsed = parse_single_workflow_yaml(yaml).unwrap();
    assert_eq!(parsed.environment.get("B").map(String::as_str), Some("two"));
    assert!(!parsed.environment.contains_key("A"));
    assert!(!parsed.environment.contains_key("<<"));
}

#[test]
fn tagged_scalars() {
    let yaml = workflow(
        "  CORE_STR: !!str 42\n  CORE_INT: !!int \"7\"\n  CUSTOM: !custom value",
        "",
    );
    let parsed = parse_single_workflow_yaml(&yaml).expect("parses");
    let env = &parsed.environment;
    assert_eq!(env.get("CORE_STR").map(String::as_str), Some("42"));
    assert_eq!(env.get("CORE_INT").map(String::as_str), Some("7"));
    // A custom-tagged value is not a plain scalar, so it is not an entry.
    assert!(!env.contains_key("CUSTOM"));
}
