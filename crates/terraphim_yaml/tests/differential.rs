//! Differential tests: terraphim_yaml against serde_yaml 0.9 on a corpus of
//! scalars and documents, for the dynamic `Value` and for typed targets.
//!
//! Every disagreement is collected, and the full list must equal
//! `KNOWN_DIVERGENCES`. A new divergence, or a listed one that no longer
//! happens, fails the test with the complete list.

mod common;

use std::collections::{BTreeMap, HashMap};

use common::{Diff, F};
use serde::Deserialize;
use terraphim_yaml::Value;

const SCALARS: &[&str] = &[
    // Core-schema words and YAML 1.1 words that must stay strings.
    "true",
    "True",
    "TRUE",
    "false",
    "False",
    "FALSE",
    "tRUE",
    "yes",
    "Yes",
    "no",
    "on",
    "off",
    "y",
    "n",
    "~",
    "null",
    "Null",
    "NULL",
    "", // Integers in every base, signs and leading zeros.
    "0",
    "-0",
    "+0",
    "00",
    "0755",
    "-0755",
    "+0755",
    "0o17",
    "0o8",
    "0x1A",
    "0xGG",
    "-0x1A",
    "+0x1A",
    "0x-1",
    "0b101",
    "-0b101",
    "1_000",
    "+1",
    "-1",
    "12345", // Integer range edges.
    "18446744073709551615",
    "18446744073709551616",
    "-9223372036854775808",
    "-9223372036854775809",
    "123456789012345678901234567890",
    "0x7FFFFFFFFFFFFFFF",
    "0xFFFFFFFFFFFFFFFFF", // Floats.
    "1e3",
    "1E3",
    "1.5e-3",
    "-3.5e+10",
    ".5",
    "-.5",
    "1.",
    "1.50",
    "0.1",
    "3.14159",
    ".inf",
    "-.inf",
    "+.inf",
    ".Inf",
    ".INF",
    ".nan",
    ".NaN",
    ".NAN",
    "inf",
    "nan",
    "NaN",
    "infinity",
    "1.7976931348623157e309", // Quoting.
    "'0755'",
    "'true'",
    "\"true\"",
    "\"42\"",
    "'~'",
    "\"\"",
    "''",
    "'it''s'",
    "\"esc\\n\\t\\u00e9\"", // Core tags.
    "!!str 42",
    "!!str true",
    "!!str",
    "!!int 7",
    "!!int 0x1F",
    "!!int abc",
    "!!bool true",
    "!!bool yes",
    "!!bool \"true\"",
    "!!float 1",
    "!!float abc",
    "!!null ~",
    "!!null x",
    "!<tag:yaml.org,2002:str> 42",
    "!<tag:yaml.org,2002:int> 42",
    // Local and non-specific tags.
    "!custom value",
    "!custom 42",
    "!custom 'q'",
    "!custom",
    "! x",
    "! 42",
    // Block scalars.
    "|\n  true\n",
    "!!bool |\n  true\n",
    "!!int |\n  42\n",
    ">\n  folded\n  text\n",
    "|-\n  no newline\n", // Other plain text.
    "plain text",
    "2026-12-07",
    "2026-12-07T10:00:00Z",
    "12:30",
    "1:30",
    "x86_64-unknown-linux-gnu",
    "${{ github.token }}",
];

const DOCUMENTS: &[&str] = &[
    "",
    "# only a comment\n",
    "---\n",
    "--- \n...\n",
    "a: 1\n---\nb: 2\n",
    "key:\n",
    "key: ~\nother: null\nempty:\n",
    "a: 1\na: 2\n",
    "a: 1\n\"a\": 2\n",
    "1: a\n0x1: b\n",
    "true: a\nTrue: b\n",
    "? [1]\n: x\n",
    "? {a: 1}\n: x\n",
    "base: &b {x: 1}\nderived:\n  <<: *b\n  y: 2\n",
    "a: &x 1\nb: *x\n",
    "list: &l [1, 2]\ncopy: *l\n",
    "a: *undefined\n",
    "[1, 2",
    "{a: 1, a: 1}",
    "key: [a, b]\nother: {c: d}\n",
    "!Tagged\na: 1\n",
    // Tags on keys and items inside a tagged collection are their own.
    "!Outer\n!Key x: y\n",
    "v: !Outer {!Key x: y, plain: !Val z}\n",
    "!Outer [!Item a, b]\n",
    "!Outer\n? !Key [1, 2]\n: v\n",
    "x: !Variant {a: 1}\n",
    "x: !Variant [1, 2]\n",
    "x: !!map {a: 1}\n",
    "x: !!seq [1]\n",
    "%YAML 1.2\n---\na: 1\n",
    "a: |+\n  keep\n\n",
    "a: >-\n  fold\n  me\n",
    "- - - deep\n",
    "a: b: c\n",
    "a:\n\t- tab\n",
    "- a\n- b\n- 3\n",
    "a: 1\nb: [x, 2, true, ~, 0755, 0o17]\nc: {d: !e f}\n",
    "env:\n  A: 1\n  B: true\n  C: 0755\n  D: 1.50\n  E: ~\n",
    "!!str key: value\n",
    // Block scalars at the very end of an input with no final line break,
    // and near misses that do end with one, or end in a comment or spaces.
    "v: |\n  a\n  b",
    "v: |+\n  keep",
    "v: |-\n  strip",
    "v: >\n  folded\n  text",
    "v: |\n  caf\u{e9} \u{65e5}\u{672c}",
    "v: |\n  a\n",
    "v: |\n  a\n# trailing comment",
    "v: |\n  a\n  ",
    "v: |\n  a\n\t",
    "v: |\n  a\n  \n  b",
    "v: |\n  a\n\n",
    "- |\n  item",
    "|\n  root",
    // A raw U+2028 (a line break only in YAML 1.1) inside a quoted scalar.
    "'a\u{2028}  b'\n",
    "'quoted key': 1\n\"double\": 2\n",
];

#[derive(Debug, PartialEq, Deserialize)]
enum Shape {
    Plain,
    Other,
    #[serde(rename = "custom")]
    Custom(String),
    Variant(Value),
    Pair(i64, i64),
    Rec {
        a: i64,
    },
}

#[derive(Debug, PartialEq, Deserialize)]
struct Doc {
    a: Option<i64>,
    #[serde(default)]
    key: Option<String>,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Strict {
    a: Option<Value>,
}

#[derive(Debug, PartialEq, Deserialize)]
struct Wrapped {
    v: Value,
}

/// Run each scalar through every target, at the document root and as a
/// mapping value.
fn scalar_cases(diff: &mut Diff, src: &str) {
    diff.value(src);
    diff.typed::<bool>("bool", src);
    diff.typed::<u64>("u64", src);
    diff.typed::<u8>("u8", src);
    diff.typed::<i64>("i64", src);
    diff.typed::<i32>("i32", src);
    diff.typed::<u128>("u128", src);
    diff.typed::<i128>("i128", src);
    diff.typed::<F>("f64", src);
    diff.typed::<String>("String", src);
    diff.typed::<char>("char", src);
    diff.typed::<Option<String>>("Option<String>", src);
    diff.typed::<Option<bool>>("Option<bool>", src);
    diff.typed::<Option<u64>>("Option<u64>", src);
    diff.typed::<()>("()", src);
    diff.typed::<Vec<String>>("Vec<String>", src);
    diff.typed::<HashMap<String, String>>("HashMap<String,String>", src);
    diff.typed::<Shape>("enum", src);
    diff.typed::<Option<Shape>>("Option<enum>", src);
}

#[test]
fn scalars_and_documents_match_serde_yaml() {
    let mut diff = Diff::default();
    for &scalar in SCALARS {
        scalar_cases(&mut diff, scalar);
        // The same scalar as a mapping value: block scalars need indenting.
        let nested = if scalar.contains('\n') {
            format!("v: {}", scalar.replace('\n', "\n  ").trim_end())
        } else {
            format!("v: {scalar}")
        };
        diff.value(&nested);
        diff.typed::<HashMap<String, Value>>("HashMap<String,Value>", &nested);
        diff.typed::<Wrapped>("struct{v: Value}", &nested);
        diff.typed::<BTreeMap<String, Option<String>>>("BTreeMap<String,Option<String>>", &nested);
    }
    for &doc in DOCUMENTS {
        diff.value(doc);
        diff.typed::<HashMap<String, Value>>("HashMap<String,Value>", doc);
        diff.typed::<HashMap<String, i64>>("HashMap<String,i64>", doc);
        diff.typed::<BTreeMap<String, String>>("BTreeMap<String,String>", doc);
        diff.typed::<Vec<Value>>("Vec<Value>", doc);
        diff.typed::<Option<Value>>("Option<Value>", doc);
        diff.typed::<Doc>("struct Doc", doc);
        diff.typed::<Strict>("struct Strict", doc);
        diff.typed::<Wrapped>("struct{v: Value}", doc);
        diff.typed::<()>("()", doc);
        diff.typed::<Shape>("enum", doc);
    }

    // Each known divergence is matched exactly: target, input, which library
    // succeeded, and both results (values or error messages). Anything else,
    // or a listed entry that no longer happens, fails with the full list.
    let matches = |d: &common::Divergence, k: &Known| {
        d.target == k.target
            && d.src == k.src
            && d.ours_ok == k.ours_ok
            && d.reference_ok == k.reference_ok
            && d.detail == k.detail
    };
    let unexpected: Vec<String> = diff
        .divergences
        .iter()
        .filter(|d| !KNOWN_DIVERGENCES.iter().any(|k| matches(d, k)))
        .map(|d| {
            format!(
                "known({:?}, {:?}, {}, {}, {:?}, REASON),",
                d.target, d.src, d.ours_ok, d.reference_ok, d.detail
            )
        })
        .collect();
    let stale: Vec<String> = KNOWN_DIVERGENCES
        .iter()
        .filter(|k| !diff.divergences.iter().any(|d| matches(d, k)))
        .map(|k| format!("{} {:?} ({})", k.target, k.src, k.reason))
        .collect();
    assert!(
        unexpected.is_empty() && stale.is_empty(),
        "{} comparisons; unexpected divergences:\n{}\n\nlisted but not seen:\n{}",
        diff.compared,
        unexpected.join("\n"),
        stale.join("\n")
    );
    assert_eq!(diff.divergences.len(), KNOWN_DIVERGENCES.len());
    assert!(diff.compared > 2000, "only {} comparisons", diff.compared);
}

/// A known difference from serde_yaml, listed in the #3678 pull request.
#[derive(Debug)]
struct Known {
    target: &'static str,
    src: &'static str,
    ours_ok: bool,
    reference_ok: bool,
    /// Both results exactly as recorded: "ours Ok(..)/Err(..), serde_yaml ..".
    detail: &'static str,
    reason: &'static str,
}

const fn known(
    target: &'static str,
    src: &'static str,
    ours_ok: bool,
    reference_ok: bool,
    detail: &'static str,
    reason: &'static str,
) -> Known {
    Known {
        target,
        src,
        ours_ok,
        reference_ok,
        detail,
        reason,
    }
}

/// A tab-only line after a block scalar: libyaml refuses it ("found a tab
/// character where an indentation space is expected"); saphyr 0.4.1 reads it
/// as a blank line.
const TAB_AFTER_BLOCK: &str = "saphyr accepts a tab-only line after a block scalar";
const TAB_DOC: &str = "v: |\n  a\n\t";
/// Raw U+2028 inside a quoted scalar: a line break to libyaml (YAML 1.1), so
/// the following indentation is folded away; an ordinary character to saphyr
/// (YAML 1.2), so the spaces are kept. Both succeed with different strings.
const LINE_SEPARATOR: &str = "U+2028 is a line break in YAML 1.1 only";
const LS_DOC: &str = "'a\u{2028}  b'\n";
/// Duplicate keys: saphyr's loader rejects them for every target; serde_yaml
/// rejects them for Value and structs but lets the last one win for HashMap
/// and BTreeMap targets.
const DUPLICATE_KEYS: &str = "duplicate keys rejected for map targets too";

const KNOWN_DIVERGENCES: &[Known] = &[
    known(
        "HashMap<String,Value>",
        "a: 1\na: 2\n",
        false,
        true,
        "ours Err(duplicated key in mapping at byte 5 line 2 column 1), serde_yaml Ok({\"a\": Number(Number(2))})",
        DUPLICATE_KEYS,
    ),
    known(
        "HashMap<String,i64>",
        "a: 1\na: 2\n",
        false,
        true,
        "ours Err(duplicated key in mapping at byte 5 line 2 column 1), serde_yaml Ok({\"a\": 2})",
        DUPLICATE_KEYS,
    ),
    known(
        "BTreeMap<String,String>",
        "a: 1\na: 2\n",
        false,
        true,
        "ours Err(duplicated key in mapping at byte 5 line 2 column 1), serde_yaml Ok({\"a\": \"2\"})",
        DUPLICATE_KEYS,
    ),
    known(
        "HashMap<String,Value>",
        "{a: 1, a: 1}",
        false,
        true,
        "ours Err(duplicated key in mapping at byte 7 line 1 column 8), serde_yaml Ok({\"a\": Number(Number(1))})",
        DUPLICATE_KEYS,
    ),
    known(
        "HashMap<String,i64>",
        "{a: 1, a: 1}",
        false,
        true,
        "ours Err(duplicated key in mapping at byte 7 line 1 column 8), serde_yaml Ok({\"a\": 1})",
        DUPLICATE_KEYS,
    ),
    known(
        "BTreeMap<String,String>",
        "{a: 1, a: 1}",
        false,
        true,
        "ours Err(duplicated key in mapping at byte 7 line 1 column 8), serde_yaml Ok({\"a\": \"1\"})",
        DUPLICATE_KEYS,
    ),
    known(
        "Value",
        TAB_DOC,
        true,
        false,
        "ours Ok(Mapping(Mapping {String(\"v\"): String(\"a\\n\")})), serde_yaml Err(found a tab character where an indentation space is expected at line 3 column 1, while scanning a block scalar at line 1 column 4)",
        TAB_AFTER_BLOCK,
    ),
    known(
        "Value(visitor)",
        TAB_DOC,
        true,
        false,
        "ours Ok(Mapping(Mapping {String(\"v\"): String(\"a\\n\")})), serde_yaml Err(found a tab character where an indentation space is expected at line 3 column 1, while scanning a block scalar at line 1 column 4)",
        TAB_AFTER_BLOCK,
    ),
    known(
        "HashMap<String,Value>",
        TAB_DOC,
        true,
        false,
        "ours Ok({\"v\": String(\"a\\n\")}), serde_yaml Err(found a tab character where an indentation space is expected at line 3 column 1, while scanning a block scalar at line 1 column 4)",
        TAB_AFTER_BLOCK,
    ),
    known(
        "BTreeMap<String,String>",
        TAB_DOC,
        true,
        false,
        "ours Ok({\"v\": \"a\\n\"}), serde_yaml Err(found a tab character where an indentation space is expected at line 3 column 1, while scanning a block scalar at line 1 column 4)",
        TAB_AFTER_BLOCK,
    ),
    known(
        "Option<Value>",
        TAB_DOC,
        true,
        false,
        "ours Ok(Some(Mapping(Mapping {String(\"v\"): String(\"a\\n\")}))), serde_yaml Err(found a tab character where an indentation space is expected at line 3 column 1, while scanning a block scalar at line 1 column 4)",
        TAB_AFTER_BLOCK,
    ),
    known(
        "struct Doc",
        TAB_DOC,
        true,
        false,
        "ours Ok(Doc { a: None, key: None }), serde_yaml Err(found a tab character where an indentation space is expected at line 3 column 1, while scanning a block scalar at line 1 column 4)",
        TAB_AFTER_BLOCK,
    ),
    known(
        "struct{v: Value}",
        TAB_DOC,
        true,
        false,
        "ours Ok(Wrapped { v: String(\"a\\n\") }), serde_yaml Err(found a tab character where an indentation space is expected at line 3 column 1, while scanning a block scalar at line 1 column 4)",
        TAB_AFTER_BLOCK,
    ),
    known(
        "Value",
        LS_DOC,
        true,
        true,
        "ours Ok(String(\"a\\u{2028}  b\")), serde_yaml Ok(String(\"a\\u{2028}b\"))",
        LINE_SEPARATOR,
    ),
    known(
        "Value(visitor)",
        LS_DOC,
        true,
        true,
        "ours Ok(String(\"a\\u{2028}  b\")), serde_yaml Ok(String(\"a\\u{2028}b\"))",
        LINE_SEPARATOR,
    ),
    known(
        "Option<Value>",
        LS_DOC,
        true,
        true,
        "ours Ok(Some(String(\"a\\u{2028}  b\"))), serde_yaml Ok(Some(String(\"a\\u{2028}b\")))",
        LINE_SEPARATOR,
    ),
];

/// saphyr's loader copies an anchor's subtree at each alias and refuses a
/// document once those copies exceed 100,000 nodes in total; serde_yaml
/// follows aliases without copying and refuses only after more than 100 alias
/// jumps per document event. A 1,001-item anchor costs saphyr 1,002 nodes per
/// alias, so 99 aliases (99,198 nodes) read the same in both and 100 aliases
/// (100,200 nodes) are refused here but accepted by serde_yaml. Listed in the
/// #3678 pull request; the budget is kept because saphyr really does copy.
#[test]
fn alias_expansion_budget_boundary() {
    let anchor: String = (0..1001).map(|i| format!("  - {i}\n")).collect();
    let document =
        |aliases: usize| format!("base: &a\n{anchor}refs:\n{}", "  - *a\n".repeat(aliases));

    let mut diff = Diff::default();
    diff.value(&document(99));
    assert!(diff.divergences.is_empty(), "{:#?}", diff.divergences);

    let over = document(100);
    assert!(terraphim_yaml::from_str::<Value>(&over).is_err());
    assert!(serde_yaml::from_str::<serde_yaml::Value>(&over).is_ok());
}

#[test]
fn deep_nesting_is_an_error_not_a_crash() {
    // serde_yaml stops typed deserialisation at 128 levels; so does this
    // crate. Both must agree just below and just above the limit.
    let mut diff = Diff::default();
    for depth in [100usize, 127, 128, 129, 200] {
        let doc = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        diff.value(&doc);
    }
    assert!(diff.divergences.is_empty(), "{:#?}", diff.divergences);

    // Far deeper than any real file: block nesting is not bounded by
    // saphyr's scanner, so the loader's own guard must reject it.
    let block = format!("{}x\n", "- ".repeat(20_000));
    assert!(terraphim_yaml::from_str::<Value>(&block).is_err());
    let flow = format!("{}{}", "[".repeat(20_000), "]".repeat(20_000));
    assert!(terraphim_yaml::from_str::<Value>(&flow).is_err());
    // Block nesting past the 1024-level load guard is refused even where the
    // subtree would be ignored; serde_yaml has no such guard.
    let deep_ignored = format!("a: 1\nskip:\n  {}x\n", "- ".repeat(2_000));
    assert!(terraphim_yaml::from_str::<Value>(&deep_ignored).is_err());
    // A subtree deeper than the 128-level typed limit is still accepted
    // where it is ignored, as in serde_yaml (200 is under saphyr's 255-level
    // flow cap).
    #[derive(Debug, PartialEq, Deserialize)]
    struct OnlyA {
        a: i64,
    }
    let ignored = format!("a: 1\nskip: {}{}\n", "[".repeat(200), "]".repeat(200));
    let mut diff = Diff::default();
    diff.typed::<OnlyA>("struct OnlyA", &ignored);
    assert!(diff.divergences.is_empty(), "{:#?}", diff.divergences);
    assert_eq!(
        terraphim_yaml::from_str::<OnlyA>(&ignored).unwrap(),
        OnlyA { a: 1 }
    );
}

#[test]
fn owner_listed_behaviours() {
    // yes/on into bool are rejected; true is accepted.
    assert!(terraphim_yaml::from_str::<bool>("yes").is_err());
    assert!(terraphim_yaml::from_str::<bool>("on").is_err());
    assert!(terraphim_yaml::from_str::<bool>("true").unwrap());
    // 0755 into String stays "0755"; numbers into String keep their text.
    assert_eq!(terraphim_yaml::from_str::<String>("0755").unwrap(), "0755");
    assert_eq!(terraphim_yaml::from_str::<String>("42").unwrap(), "42");
    assert_eq!(terraphim_yaml::from_str::<String>("1.50").unwrap(), "1.50");
    assert_eq!(terraphim_yaml::from_str::<String>("0x1A").unwrap(), "0x1A");
    // In a Value, 0755 is a string and 0o17 an integer.
    assert_eq!(
        terraphim_yaml::from_str::<Value>("0755").unwrap(),
        Value::String("0755".into())
    );
    assert_eq!(
        terraphim_yaml::from_str::<Value>("0o17").unwrap(),
        Value::from(15u64)
    );
    // Option: ~, null and an empty value are None; quoted "null" is Some.
    assert_eq!(
        terraphim_yaml::from_str::<Option<String>>("~").unwrap(),
        None
    );
    assert_eq!(
        terraphim_yaml::from_str::<Option<String>>("").unwrap(),
        None
    );
    assert_eq!(
        terraphim_yaml::from_str::<Option<String>>("'null'").unwrap(),
        Some("null".into())
    );
    // A custom tag is a tagged value, not a plain string.
    let tagged = terraphim_yaml::from_str::<Value>("!custom value").unwrap();
    assert!(matches!(tagged, Value::Tagged(_)), "{tagged:?}");
    assert_eq!(tagged.as_str(), Some("value"));
    // Unknown fields: ignored by default, rejected under deny_unknown_fields.
    assert!(terraphim_yaml::from_str::<Doc>("a: 1\nextra: 2\n").is_ok());
    assert!(terraphim_yaml::from_str::<Strict>("a: 1\nextra: 2\n").is_err());
    // Duplicate keys are rejected.
    assert!(terraphim_yaml::from_str::<Value>("a: 1\na: 2\n").is_err());
}

/// Floats at the exponent thresholds and extremes, and some ordinary ones.
const FLOATS: &[f64] = &[
    0.0,
    -0.0,
    0.1,
    0.3,
    1.0,
    -1.0,
    1.5,
    3.25,
    100.0,
    123456789.123,
    9.9e15,
    1e15,
    1e16,
    1.5e16,
    1e17,
    1e20,
    -1e20,
    1e21,
    1e-4,
    9.99e-5,
    2.5e-5,
    -2.5e-5,
    1e-5,
    9.9e-6,
    1e-6,
    1e-7,
    2.5e-300,
    1.5e300,
    f64::MAX,
    f64::MIN_POSITIVE,
    5e-324,
    1.0 / 3.0,
    f64::INFINITY,
    f64::NEG_INFINITY,
];
const FLOATS_F32: &[f32] = &[
    0.1,
    1.0,
    -1.0,
    3.25,
    1e12,
    9.9e12,
    1e13,
    1e14,
    9.9e14,
    1e15,
    5e15,
    1e16,
    1.5e16,
    1e17,
    1e20,
    1e-4,
    9.99e-5,
    2.5e-5,
    -2.5e-5,
    1e-5,
    9.9e-6,
    1e-6,
    9.9e-7,
    1e-7,
    16777216.0,
    3.4028235e38,
    1.1754944e-38,
    1e-45,
    f32::INFINITY,
];

/// Number text, compared with serde_yaml (which uses ryu and itoa; this
/// crate uses std formatting, by owner decision). Integers always match.
/// Float texts that differ are pinned here exactly as (case, ours,
/// serde_yaml), and listed in the #3678 pull request. Every value must still
/// read back as the same number through both libraries.
#[test]
fn number_text_against_serde_yaml() {
    let mut differences: Vec<(String, String, String)> = Vec::new();

    for literal in [
        "0",
        "10",
        "-3",
        "0x1A",
        "0o17",
        "18446744073709551615",
        "-9223372036854775808",
        "+7",
        "1_000",
    ] {
        let ours = terraphim_yaml::from_str::<Value>(literal).unwrap();
        let theirs = serde_yaml::from_str::<serde_yaml::Value>(literal).unwrap();
        match (&ours, &theirs) {
            (Value::Number(o), serde_yaml::Value::Number(t)) => {
                assert_eq!(o.to_string(), t.to_string(), "{literal}")
            }
            _ => assert_eq!(common::convert(&theirs), ours, "{literal}"),
        }
    }

    for &f in FLOATS {
        let display = Value::from(f);
        let Value::Number(ours) = &display else {
            unreachable!()
        };
        let theirs = serde_yaml::Number::from(f).to_string();
        if ours.to_string() != theirs {
            differences.push((format!("Display {f:?}"), ours.to_string(), theirs));
        }
        let ours_text = terraphim_yaml::to_string(&f).unwrap();
        let theirs_text = serde_yaml::to_string(&f).unwrap();
        if ours_text != theirs_text {
            differences.push((
                format!("to_string {f:?}"),
                ours_text.clone(),
                theirs_text.clone(),
            ));
        }
        for text in [&ours_text, &theirs_text] {
            let back_ours: f64 = terraphim_yaml::from_str(text).unwrap();
            let back_ref: f64 = serde_yaml::from_str(text).unwrap();
            assert!(
                back_ours == f || (back_ours.is_nan() && f.is_nan()),
                "{text:?}"
            );
            assert!(
                back_ref == f || (back_ref.is_nan() && f.is_nan()),
                "{text:?}"
            );
            assert_eq!(
                back_ours.is_sign_negative(),
                f.is_sign_negative(),
                "{text:?}"
            );
        }
    }
    for &f in FLOATS_F32 {
        let ours_text = terraphim_yaml::to_string(&f).unwrap();
        let theirs_text = serde_yaml::to_string(&f).unwrap();
        if ours_text != theirs_text {
            differences.push((
                format!("to_string {f:?}f32"),
                ours_text.clone(),
                theirs_text.clone(),
            ));
        }
        for text in [&ours_text, &theirs_text] {
            assert_eq!(
                terraphim_yaml::from_str::<f32>(text).unwrap(),
                f,
                "{text:?}"
            );
            assert_eq!(serde_yaml::from_str::<f32>(text).unwrap(), f, "{text:?}");
        }
    }

    let found: Vec<(&str, &str, &str)> = differences
        .iter()
        .map(|(c, o, t)| (c.as_str(), o.as_str(), t.as_str()))
        .collect();
    assert_eq!(
        found,
        NUMBER_TEXT_DIFFERENCES,
        "number text differences changed; found:\n{}",
        differences
            .iter()
            .map(|d| format!("    ({:?}, {:?}, {:?}),", d.0, d.1, d.2))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// (case, terraphim_yaml text, serde_yaml text). Both read back as the same
/// number in both libraries (checked above). std's `{:?}` writes an exponent
/// below 1e-4 and from 1e16, for f64 and f32 alike. ryu switches elsewhere:
/// for f64 below 1e-5 and from 1e16; for f32 below 1e-6 and from 1e13. So
/// f64 text differs only in [1e-5, 1e-4), and f32 text (serialiser only;
/// `Number` holds f64) differs in [1e-6, 1e-4) and [1e13, 1e16). Every other
/// swept value, and all integer text, matches.
const NUMBER_TEXT_DIFFERENCES: &[(&str, &str, &str)] = &[
    ("Display 9.99e-5", "9.99e-5", "0.0000999"),
    ("to_string 9.99e-5", "9.99e-5\n", "0.0000999\n"),
    ("Display 2.5e-5", "2.5e-5", "0.000025"),
    ("to_string 2.5e-5", "2.5e-5\n", "0.000025\n"),
    ("Display -2.5e-5", "-2.5e-5", "-0.000025"),
    ("to_string -2.5e-5", "-2.5e-5\n", "-0.000025\n"),
    ("Display 1e-5", "1e-5", "0.00001"),
    ("to_string 1e-5", "1e-5\n", "0.00001\n"),
    (
        "to_string 10000000000000.0f32",
        "10000000000000.0\n",
        "1e13\n",
    ),
    (
        "to_string 100000000000000.0f32",
        "100000000000000.0\n",
        "1e14\n",
    ),
    (
        "to_string 990000000000000.0f32",
        "990000000000000.0\n",
        "9.9e14\n",
    ),
    (
        "to_string 1000000000000000.0f32",
        "1000000000000000.0\n",
        "1e15\n",
    ),
    (
        "to_string 5000000000000000.0f32",
        "5000000000000000.0\n",
        "5e15\n",
    ),
    ("to_string 9.99e-5f32", "9.99e-5\n", "0.0000999\n"),
    ("to_string 2.5e-5f32", "2.5e-5\n", "0.000025\n"),
    ("to_string -2.5e-5f32", "-2.5e-5\n", "-0.000025\n"),
    ("to_string 1e-5f32", "1e-5\n", "0.00001\n"),
    ("to_string 9.9e-6f32", "9.9e-6\n", "0.0000099\n"),
    ("to_string 1e-6f32", "1e-6\n", "0.000001\n"),
];

#[test]
fn index_operator_returns_null_for_missing_entries() {
    let doc: Value = terraphim_yaml::from_str("jobs:\n  a: 1\nlist: [x]\n").unwrap();
    assert_eq!(doc["jobs"]["a"], Value::from(1u64));
    assert_eq!(doc["missing"], Value::Null);
    assert_eq!(doc["list"][0], Value::from("x"));
    assert_eq!(doc["list"][5], Value::Null);
}
