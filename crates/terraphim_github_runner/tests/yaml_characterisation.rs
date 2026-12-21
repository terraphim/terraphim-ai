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

/// Decision table for a step's `timeout-minutes`.
///
/// Characterisation note: the quoted-string case used to be **rejecting** -
/// `timeout-minutes: "5"` fell back to the 1800 s default because the parser
/// only accepted a YAML number. The Gitea server re-marshals the job it hands
/// to the runner and types `timeout-minutes` as a string, so the runner was
/// always given the quoted form and always discarded the declared bound
/// (Refs #3742). A quoted numeric value is now honoured like a bare integer;
/// do not "restore" the old 1800 s expectation for it.
///
/// Everything that is not a whole number of minutes inside the accepted range
/// still falls back to the default: never a zero timeout, never an absurd one.
///
/// Two bounds are enforced, and both are deliberate:
///
/// - **Zero is rejected.** It used to parse to a zero-second timeout, which
///   cancels the step the instant it starts. Zero was accepted on `main` too,
///   through the YAML-number path only.
/// - **360 minutes is the ceiling.** GitHub Actions caps a job at 360 minutes;
///   a larger declared value is a mistake. The bound also keeps `minutes * 60`
///   clear of a `u64` overflow, which a quoted value could otherwise reach.
///
/// One value never reaches this table at all: a **bare** integer beyond `u64`
/// is not a value the YAML layer can represent, so the whole document is
/// rejected before a step is read. That is the reference behaviour rather than
/// a quirk - see [`a_bare_integer_beyond_u64_rejects_the_document`].
#[test]
fn timeout_minutes_accepts_bare_and_quoted_non_negative_integers() {
    let cases = [
        // A bare integer is honoured, as before.
        ("        timeout-minutes: 5\n", 300),
        ("        timeout-minutes: 95\n", 5700),
        // A quoted integer is honoured too - the server quotes the value.
        ("        timeout-minutes: \"5\"\n", 300),
        ("        timeout-minutes: \"95\"\n", 5700),
        // Surrounding whitespace inside the quotes does not disqualify it.
        ("        timeout-minutes: \" 5 \"\n", 300),
        // Absent: the default timeout.
        ("", 1800),
        // Zero would cancel the step on arrival; fall back instead.
        ("        timeout-minutes: 0\n", 1800),
        ("        timeout-minutes: \"0\"\n", 1800),
        // The ceiling itself is honoured.
        ("        timeout-minutes: 360\n", 21600),
        ("        timeout-minutes: \"360\"\n", 21600),
        // Above the ceiling: a mistake, so fall back.
        ("        timeout-minutes: 361\n", 1800),
        ("        timeout-minutes: \"361\"\n", 1800),
        // Unusable values fall back to the default.
        ("        timeout-minutes: \"\"\n", 1800),
        ("        timeout-minutes: \"abc\"\n", 1800),
        ("        timeout-minutes: -5\n", 1800),
        ("        timeout-minutes: \"-5\"\n", 1800),
        ("        timeout-minutes: 1.5\n", 1800),
        ("        timeout-minutes: \"1.5\"\n", 1800),
        // An explicit null is not a number, in any of YAML's spellings.
        ("        timeout-minutes:\n", 1800),
        ("        timeout-minutes: null\n", 1800),
        ("        timeout-minutes: ~\n", 1800),
        // Exponential notation is a float, not a whole number of minutes.
        ("        timeout-minutes: 1e2\n", 1800),
        ("        timeout-minutes: 1.0e2\n", 1800),
        ("        timeout-minutes: \"1e2\"\n", 1800),
        // A plus-signed integer is the integer it names, in both spellings.
        ("        timeout-minutes: +5\n", 300),
        ("        timeout-minutes: \"+5\"\n", 300),
        // A boolean is not a number.
        ("        timeout-minutes: true\n", 1800),
        // YAML 1.1-style hexadecimal is an integer, so it is honoured in the
        // bare form. The quoted form is a decimal string, and a hexadecimal
        // string is not one, so it falls back. The asymmetry is deliberate: the
        // quoted path accepts a decimal integer, optionally plus-signed, and
        // nothing else.
        ("        timeout-minutes: 0x10\n", 960),
        ("        timeout-minutes: \"0x10\"\n", 1800),
        // Underscore separators are a YAML 1.1 form this parser does not take
        // as a number, so the value is a string and falls back.
        ("        timeout-minutes: 1_000\n", 1800),
        // The largest value that does not overflow `minutes * 60`: it is far
        // above the ceiling, so it falls back rather than becoming an
        // effectively unbounded timeout.
        ("        timeout-minutes: 307445734561825860\n", 1800),
        ("        timeout-minutes: \"307445734561825860\"\n", 1800),
        // `minutes * 60` overflows: fall back instead of wrapping.
        ("        timeout-minutes: 307445734561825861\n", 1800),
        ("        timeout-minutes: \"307445734561825861\"\n", 1800),
        // Beyond `u64`: not a number the parser can use.
        ("        timeout-minutes: \"18446744073709551616\"\n", 1800),
    ];
    for (extra, expected) in cases {
        let parsed = parse_single_workflow_yaml(&workflow("  A: a", extra)).expect("parses");
        assert_eq!(parsed.steps[0].timeout_seconds, expected, "case {extra:?}");
    }
}

/// A bare integer beyond `u64` rejects the whole document.
///
/// This is the one "too large" input that never reaches
/// [`timeout_minutes_accepts_bare_and_quoted_non_negative_integers`]: it is not a
/// value the YAML layer can represent, so the document fails to deserialise and
/// the job is refused before a step is read.
///
/// That is the **reference** behaviour, not a quirk of this crate. `terraphim_yaml`
/// exists to give serde_yaml 0.9 semantics without unsafe libyaml, and serde_yaml
/// 0.9 refuses the same document with the same error:
///
/// ```text
/// serde_yaml 0.9: invalid type: integer `18446744073709551616` as u128,
///                expected any YAML value
/// ```
///
/// The YAML crate's own differential corpus already pins this: `18446744073709551616`
/// and `123456789012345678901234567890` are both in its scalar list, and the
/// differential test requires the set of disagreements with serde_yaml 0.9 to stay
/// exactly as declared.
///
/// The failure is fail-closed. No step runs, so no step can be handed an unbounded
/// timeout. The **quoted** form of the same value is representable, and it falls
/// back to the 1800 s default like any other unusable value.
#[test]
fn a_bare_integer_beyond_u64_rejects_the_document() {
    let error = parse_single_workflow_yaml(&workflow(
        "  A: a",
        "        timeout-minutes: 18446744073709551616\n",
    ))
    .expect_err("a bare integer beyond u64 is not representable");
    let message = error.to_string();
    assert!(
        message.contains("u128"),
        "the error should name the unrepresentable integer, got: {message}"
    );
    assert!(
        message.contains("18446744073709551616"),
        "the error should name the integer that could not be represented, got: {message}"
    );

    // The quoted form of the same value is representable, so the document parses
    // and the step falls back to the default.
    let parsed = parse_single_workflow_yaml(&workflow(
        "  A: a",
        "        timeout-minutes: \"18446744073709551616\"\n",
    ))
    .expect("the quoted form parses");
    assert_eq!(parsed.steps[0].timeout_seconds, 1800);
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
