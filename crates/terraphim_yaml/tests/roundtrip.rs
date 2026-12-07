//! Serialisation round trips. The emitted text differs from serde_yaml's
//! (quoting and layout), so the check is on meaning: text written by this
//! crate must read back as the same data through serde_yaml and through this
//! crate, and serde_yaml's text must read back through this crate.

mod common;

use std::collections::BTreeMap;
use std::fmt::Debug;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use terraphim_yaml::{Mapping, Tag, TaggedValue, Value};

const NASTY: &[&str] = &[
    "",
    " ",
    "~",
    "null",
    "Null",
    "true",
    "True",
    "false",
    "yes",
    "no",
    "on",
    "off",
    "y",
    "n",
    "0",
    "1",
    "-1",
    "1.0",
    "1e3",
    ".inf",
    "-.inf",
    ".nan",
    "0755",
    "0o17",
    "0x1A",
    "0b101",
    "+0x1A",
    "1_000",
    "-leading dash",
    "- item",
    "? key",
    ": colon",
    "key: value",
    "a:b",
    "#hash",
    "a #b",
    "a# b",
    "[x]",
    "{x}",
    "x, y",
    "*alias",
    "&anchor",
    "!tag",
    "!!str",
    "%dir",
    "@at",
    "`tick`",
    "|",
    ">",
    "---",
    "...",
    "\"quoted\"",
    "'single'",
    "it's",
    "back\\slash",
    "tab\there",
    "line1\nline2",
    "trailing\n",
    "\n",
    " leading",
    "trailing ",
    "\u{0}",
    "\u{7}",
    "\u{1b}",
    "\u{7f}",
    "\u{85}",
    "\u{a0}",
    "\u{feff}BOM",
    // Code points libyaml's reader refuses raw (C1 controls other than NEL,
    // U+FFFE, U+FFFF) and the edges of the ranges it accepts.
    "\u{80}",
    "\u{84}",
    "\u{86}",
    "\u{9f}",
    "a\u{9f}b",
    "\u{d7ff}",
    "\u{e000}",
    "\u{fffd}",
    "\u{fffe}",
    "\u{ffff}",
    "\u{10000}",
    "\u{10ffff}",
    "caf\u{e9}",
    "\u{65e5}\u{672c}",
    "${{ github.token }}",
    "x86_64-unknown-linux-gnu",
    "C:\\path\\to",
    "https://example.com/a?b=c#d",
    "plain words",
    "2026-12-07",
    "2026-12-07T10:00:00Z",
    "12:30",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum Target {
    NativeRelease,
    CrossCompile(String),
    Count(i64),
    Pair(String, u32),
    Rec { name: String, n: Option<u8> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Sample {
    s: String,
    list: Vec<String>,
    map: BTreeMap<String, String>,
    opt_none: Option<String>,
    opt_some: Option<String>,
    flag: bool,
    small: i8,
    big: u64,
    neg: i64,
    huge: u128,
    float: f64,
    single: f32,
    targets: Vec<Target>,
    maybe_target: Option<Target>,
    nested: Vec<BTreeMap<String, Vec<i32>>>,
    empty_list: Vec<String>,
    empty_map: BTreeMap<String, String>,
    unit: (),
    tuple: (String, i32, bool),
}

fn sample(s: &str) -> Sample {
    Sample {
        s: s.to_owned(),
        list: NASTY.iter().map(|s| (*s).to_owned()).collect(),
        map: NASTY
            .iter()
            .map(|k| ((*k).to_owned(), format!("v{k}")))
            .collect(),
        opt_none: None,
        opt_some: Some(s.to_owned()),
        flag: true,
        small: -7,
        big: u64::MAX,
        neg: i64::MIN,
        huge: u128::MAX,
        float: 0.1,
        single: 0.1,
        targets: vec![
            Target::NativeRelease,
            Target::CrossCompile(s.to_owned()),
            Target::Count(-3),
            Target::Pair("p".into(), 9),
            Target::Rec {
                name: s.to_owned(),
                n: None,
            },
        ],
        maybe_target: Some(Target::CrossCompile("aarch64".into())),
        nested: vec![BTreeMap::from([("k".to_owned(), vec![1, -2, 3])])],
        empty_list: vec![],
        empty_map: BTreeMap::new(),
        unit: (),
        tuple: (s.to_owned(), 0, false),
    }
}

#[track_caller]
fn round_trip<T: Serialize + DeserializeOwned + PartialEq + Debug>(value: &T) {
    let ours = terraphim_yaml::to_string(value).expect("terraphim_yaml::to_string");
    let read_by_reference: T = serde_yaml::from_str(&ours)
        .unwrap_or_else(|e| panic!("serde_yaml cannot read our text: {e}\n{ours}"));
    assert_eq!(&read_by_reference, value, "serde_yaml read of:\n{ours}");
    let read_by_us: T = terraphim_yaml::from_str(&ours)
        .unwrap_or_else(|e| panic!("we cannot read our text: {e}\n{ours}"));
    assert_eq!(&read_by_us, value, "terraphim_yaml read of:\n{ours}");

    let theirs = serde_yaml::to_string(value).expect("serde_yaml::to_string");
    let read_theirs: T = terraphim_yaml::from_str(&theirs)
        .unwrap_or_else(|e| panic!("we cannot read serde_yaml's text: {e}\n{theirs}"));
    assert_eq!(
        &read_theirs, value,
        "terraphim_yaml read of serde_yaml text:\n{theirs}"
    );
}

#[test]
fn every_nasty_string_round_trips_as_value_key_and_enum_content() {
    for s in NASTY {
        round_trip(&sample(s));
        round_trip(&s.to_string());
        round_trip(&vec![s.to_string()]);
    }
}

/// U+2028 and U+2029 are line breaks in YAML 1.1 but ordinary characters in
/// YAML 1.2. This crate writes them escaped (`\L`, `\P`), so its own text
/// reads back exactly through both libraries. serde_yaml (libyaml, YAML 1.1)
/// writes them raw inside a quoted scalar followed by continuation
/// indentation; saphyr reads that indentation as content. Known divergence,
/// listed in the #3678 pull request.
#[test]
fn yaml_1_1_line_separators() {
    for s in ["a\u{2028}b", "\u{2028}", "x\u{2029}y"] {
        let ours = terraphim_yaml::to_string(&s).unwrap();
        assert_eq!(
            serde_yaml::from_str::<String>(&ours).unwrap(),
            s,
            "{ours:?}"
        );
        assert_eq!(
            terraphim_yaml::from_str::<String>(&ours).unwrap(),
            s,
            "{ours:?}"
        );

        let theirs = serde_yaml::to_string(&s).unwrap();
        let read = terraphim_yaml::from_str::<String>(&theirs).unwrap();
        assert_ne!(
            read, s,
            "divergence gone for {theirs:?}: update the PR list"
        );
        assert_eq!(read.replace(' ', ""), s, "{theirs:?} read as {read:?}");
    }
}

#[test]
fn floats_round_trip() {
    for f in [
        0.0,
        -0.0,
        0.1,
        1.0,
        1e300,
        -2.5e-300,
        f64::MAX,
        f64::MIN_POSITIVE,
    ] {
        round_trip(&f);
    }
    for f in [f64::INFINITY, f64::NEG_INFINITY] {
        round_trip(&f);
    }
    let nan: f64 =
        terraphim_yaml::from_str(&terraphim_yaml::to_string(&f64::NAN).unwrap()).unwrap();
    assert!(nan.is_nan());
}

#[test]
fn values_round_trip_including_tags() {
    let mut map = Mapping::new();
    for s in NASTY {
        map.insert(Value::from(*s), Value::from(*s));
    }
    map.insert(Value::from(1u64), Value::Null);
    map.insert(Value::Bool(true), Value::from(-1i64));
    map.insert(
        Value::from("tagged"),
        Value::Tagged(Box::new(TaggedValue {
            tag: Tag::new("Custom"),
            value: Value::from("content"),
        })),
    );
    map.insert(
        Value::from("tagged_map"),
        Value::Tagged(Box::new(TaggedValue {
            tag: Tag::new("!Rec"),
            value: Value::Mapping(Mapping::from_iter([(Value::from("a"), Value::from(1u64))])),
        })),
    );
    let value = Value::Mapping(map);
    let ours = terraphim_yaml::to_string(&value).unwrap();
    let reference: serde_yaml::Value = serde_yaml::from_str(&ours)
        .unwrap_or_else(|e| panic!("serde_yaml cannot read our text: {e}\n{ours}"));
    assert_eq!(common::convert(&reference), value, "{ours}");
    assert_eq!(
        terraphim_yaml::from_str::<Value>(&ours).unwrap(),
        value,
        "{ours}"
    );
}

/// A map whose only key is a string starting with `!` is a map, not a tag.
/// Only `TaggedValue` (through `collect_str`) produces a tag, as in
/// serde_yaml.
#[test]
fn singleton_maps_with_bang_keys_stay_maps() {
    for key in ["!tag", "!", "!!str", "!Variant"] {
        round_trip(&BTreeMap::from([(key.to_owned(), "value".to_owned())]));
        round_trip(&BTreeMap::from([(key.to_owned(), vec![1, 2])]));

        let value = Value::Mapping(Mapping::from_iter([(
            Value::from(key),
            Value::from("value"),
        )]));
        let ours = terraphim_yaml::to_string(&value).unwrap();
        let reference: serde_yaml::Value = serde_yaml::from_str(&ours)
            .unwrap_or_else(|e| panic!("serde_yaml cannot read our text: {e}\n{ours}"));
        assert_eq!(common::convert(&reference), value, "{ours}");
        assert_eq!(
            terraphim_yaml::from_str::<Value>(&ours).unwrap(),
            value,
            "{ours}"
        );
    }
}

/// A tagged value written by either library reads back as the same tagged
/// value through this crate.
#[test]
fn tagged_values_cross_both_serialisers() {
    for (tag, inner) in [
        ("Custom", Value::from("content")),
        (
            "!Rec",
            Value::Mapping(Mapping::from_iter([(Value::from("a"), Value::from(1u64))])),
        ),
        ("Seq", Value::Sequence(vec![Value::from(1u64), Value::Null])),
    ] {
        let value = Value::Tagged(Box::new(TaggedValue {
            tag: Tag::new(tag),
            value: inner,
        }));
        for text in [
            terraphim_yaml::to_string(&value).unwrap(),
            serde_yaml::to_string(&value).unwrap(),
        ] {
            assert_eq!(
                terraphim_yaml::from_str::<Value>(&text).unwrap(),
                value,
                "{text}"
            );
            let reference: serde_yaml::Value = serde_yaml::from_str(&text).unwrap();
            assert_eq!(common::convert(&reference), value, "{text}");
        }
    }
}

#[test]
fn nested_enums_are_refused_like_serde_yaml() {
    #[derive(Serialize)]
    enum Inner {
        B(i32),
    }
    #[derive(Serialize)]
    enum Outer {
        A(Inner),
    }
    assert!(serde_yaml::to_string(&Outer::A(Inner::B(1))).is_err());
    assert!(terraphim_yaml::to_string(&Outer::A(Inner::B(1))).is_err());
}

#[test]
fn bytes_are_refused_like_serde_yaml() {
    struct Bytes;
    impl Serialize for Bytes {
        fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_bytes(b"x")
        }
    }
    assert!(serde_yaml::to_string(&Bytes).is_err());
    assert!(terraphim_yaml::to_string(&Bytes).is_err());
}

#[test]
fn output_has_no_document_marker_and_ends_with_newline() {
    let text = terraphim_yaml::to_string(&BTreeMap::from([("a", 1)])).unwrap();
    assert_eq!(text, "a: 1\n");
    assert_eq!(terraphim_yaml::to_string(&"word").unwrap(), "word\n");
    assert_eq!(terraphim_yaml::to_string(&"yes").unwrap(), "\"yes\"\n");
}

/// A small deterministic generator (xorshift64*), so the sweep is the same on
/// every run and needs no extra dependency.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

/// The f64 edge cases: signed zeros, subnormals, the extremes, the
/// neighbours of 1e16 (where std switches to an exponent), the ryu
/// thresholds, and a sum that is not exactly representable.
fn f64_edges() -> Vec<f64> {
    let mut v = vec![
        0.0,
        -0.0,
        f64::from_bits(1),
        -f64::from_bits(1),
        f64::from_bits(0x000F_FFFF_FFFF_FFFF),
        f64::MIN_POSITIVE,
        f64::MIN_POSITIVE / 2.0,
        f64::EPSILON,
        f64::MAX,
        f64::MIN,
        0.1 + 0.2,
        1.0 / 3.0,
        1e-5,
        1e-4,
        1e15,
        1e16,
        1e17,
        123456789012345680.0,
    ];
    for x in [1e16f64, 1e-4, 1e-5] {
        v.push(f64::from_bits(x.to_bits() - 1));
        v.push(f64::from_bits(x.to_bits() + 1));
    }
    v
}

/// Sampled evidence, not a proof over all floats. For each of 200,000
/// random f64 bit patterns plus the edges, the text this crate writes reads
/// back to the same bits (sign included) through this crate, as a typed f64
/// and inside a Value, and through serde_yaml; NaN reads back as NaN. The
/// general property rests on std's float `{:?}` (shortest digits that parse
/// back to the same value) and on correctly rounded `str::parse::<f64>`; this
/// test samples it rather than proving it.
#[test]
fn f64_text_round_trips_bit_exact() {
    let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
    let values: Vec<f64> = f64_edges()
        .into_iter()
        .chain((0..200_000).map(|_| f64::from_bits(rng.next())))
        .collect();
    for f in values {
        let text = terraphim_yaml::to_string(&f).unwrap();
        let ours: f64 = terraphim_yaml::from_str(&text).unwrap();
        let reference: f64 = serde_yaml::from_str(&text)
            .unwrap_or_else(|e| panic!("serde_yaml cannot read {text:?}: {e}"));
        let in_value = terraphim_yaml::from_str::<Value>(&text).unwrap().as_f64();
        if f.is_nan() {
            assert!(
                ours.is_nan() && reference.is_nan() && in_value.is_some_and(f64::is_nan),
                "{text:?}"
            );
        } else {
            assert_eq!(ours.to_bits(), f.to_bits(), "ours {text:?}");
            assert_eq!(reference.to_bits(), f.to_bits(), "serde_yaml {text:?}");
            assert_eq!(
                in_value.map(f64::to_bits),
                Some(f.to_bits()),
                "Value {text:?}"
            );
        }
    }
}

/// The same sampled check for f32: 100,000 random bit patterns plus edges.
/// An f32 is read through f64 and then narrowed, as in serde_yaml, so a
/// double-rounding case outside the sample is not excluded by this test.
#[test]
fn f32_text_round_trips_bit_exact() {
    let mut rng = XorShift(0xD1B5_4A32_D192_ED03);
    let edges = [
        0.0f32,
        -0.0,
        f32::from_bits(1),
        f32::MIN_POSITIVE,
        f32::EPSILON,
        f32::MAX,
        f32::MIN,
        0.1 + 0.2,
        1e-6,
        1e-4,
        1e13,
        1e16,
    ];
    let values: Vec<f32> = edges
        .into_iter()
        .chain((0..100_000).map(|_| f32::from_bits(rng.next() as u32)))
        .collect();
    for f in values {
        let text = terraphim_yaml::to_string(&f).unwrap();
        let ours: f32 = terraphim_yaml::from_str(&text).unwrap();
        let reference: f32 = serde_yaml::from_str(&text)
            .unwrap_or_else(|e| panic!("serde_yaml cannot read {text:?}: {e}"));
        if f.is_nan() {
            assert!(ours.is_nan() && reference.is_nan(), "{text:?}");
        } else {
            assert_eq!(ours.to_bits(), f.to_bits(), "ours {text:?}");
            assert_eq!(reference.to_bits(), f.to_bits(), "serde_yaml {text:?}");
        }
    }
}
