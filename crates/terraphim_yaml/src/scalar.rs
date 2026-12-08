// Scalar resolution, ported from serde_yaml 0.9.34 src/de.rs
// (David Tolnay, MIT OR Apache-2.0). These functions are the single place in
// Terraphim where a YAML scalar's text becomes a null, bool, integer, float
// or string; the deserialiser, `Value` and the serialiser's quoting all use
// them.

use std::num::ParseIntError;

use saphyr_parser::ScalarStyle;
use serde::de::{self, Unexpected, Visitor};

use crate::error::{Error, Result};

pub(crate) const TAG_BOOL: &str = "tag:yaml.org,2002:bool";
pub(crate) const TAG_INT: &str = "tag:yaml.org,2002:int";
pub(crate) const TAG_FLOAT: &str = "tag:yaml.org,2002:float";
pub(crate) const TAG_NULL: &str = "tag:yaml.org,2002:null";

/// A scalar as the parser saw it: its text, quoting style and full tag.
pub(crate) struct ScalarRef<'a> {
    pub(crate) value: &'a str,
    pub(crate) style: ScalarStyle,
    /// The resolved tag: `tag:yaml.org,2002:str` for `!!str`, `!Custom` for
    /// a local tag, `!` for the non-specific tag.
    pub(crate) tag: Option<String>,
}

pub(crate) fn parse_null(scalar: &str) -> Option<()> {
    match scalar {
        "null" | "Null" | "NULL" | "~" => Some(()),
        _ => None,
    }
}

pub(crate) fn parse_bool(scalar: &str) -> Option<bool> {
    match scalar {
        "true" | "True" | "TRUE" => Some(true),
        "false" | "False" | "FALSE" => Some(false),
        _ => None,
    }
}

pub(crate) fn parse_unsigned_int<T>(
    scalar: &str,
    from_str_radix: fn(&str, radix: u32) -> Result<T, ParseIntError>,
) -> Option<T> {
    let unpositive = scalar.strip_prefix('+').unwrap_or(scalar);
    if let Some(rest) = unpositive.strip_prefix("0x") {
        if rest.starts_with(['+', '-']) {
            return None;
        }
        if let Ok(int) = from_str_radix(rest, 16) {
            return Some(int);
        }
    }
    if let Some(rest) = unpositive.strip_prefix("0o") {
        if rest.starts_with(['+', '-']) {
            return None;
        }
        if let Ok(int) = from_str_radix(rest, 8) {
            return Some(int);
        }
    }
    if let Some(rest) = unpositive.strip_prefix("0b") {
        if rest.starts_with(['+', '-']) {
            return None;
        }
        if let Ok(int) = from_str_radix(rest, 2) {
            return Some(int);
        }
    }
    if unpositive.starts_with(['+', '-']) {
        return None;
    }
    if digits_but_not_number(scalar) {
        return None;
    }
    from_str_radix(unpositive, 10).ok()
}

pub(crate) fn parse_signed_int<T>(
    scalar: &str,
    from_str_radix: fn(&str, radix: u32) -> Result<T, ParseIntError>,
) -> Option<T> {
    let unpositive = if let Some(unpositive) = scalar.strip_prefix('+') {
        if unpositive.starts_with(['+', '-']) {
            return None;
        }
        unpositive
    } else {
        scalar
    };
    if let Some(rest) = unpositive.strip_prefix("0x") {
        if rest.starts_with(['+', '-']) {
            return None;
        }
        if let Ok(int) = from_str_radix(rest, 16) {
            return Some(int);
        }
    }
    if let Some(rest) = scalar.strip_prefix("-0x") {
        let negative = format!("-{}", rest);
        if let Ok(int) = from_str_radix(&negative, 16) {
            return Some(int);
        }
    }
    if let Some(rest) = unpositive.strip_prefix("0o") {
        if rest.starts_with(['+', '-']) {
            return None;
        }
        if let Ok(int) = from_str_radix(rest, 8) {
            return Some(int);
        }
    }
    if let Some(rest) = scalar.strip_prefix("-0o") {
        let negative = format!("-{}", rest);
        if let Ok(int) = from_str_radix(&negative, 8) {
            return Some(int);
        }
    }
    if let Some(rest) = unpositive.strip_prefix("0b") {
        if rest.starts_with(['+', '-']) {
            return None;
        }
        if let Ok(int) = from_str_radix(rest, 2) {
            return Some(int);
        }
    }
    if let Some(rest) = scalar.strip_prefix("-0b") {
        let negative = format!("-{}", rest);
        if let Ok(int) = from_str_radix(&negative, 2) {
            return Some(int);
        }
    }
    if digits_but_not_number(scalar) {
        return None;
    }
    from_str_radix(unpositive, 10).ok()
}

pub(crate) fn parse_negative_int<T>(
    scalar: &str,
    from_str_radix: fn(&str, radix: u32) -> Result<T, ParseIntError>,
) -> Option<T> {
    if let Some(rest) = scalar.strip_prefix("-0x") {
        let negative = format!("-{}", rest);
        if let Ok(int) = from_str_radix(&negative, 16) {
            return Some(int);
        }
    }
    if let Some(rest) = scalar.strip_prefix("-0o") {
        let negative = format!("-{}", rest);
        if let Ok(int) = from_str_radix(&negative, 8) {
            return Some(int);
        }
    }
    if let Some(rest) = scalar.strip_prefix("-0b") {
        let negative = format!("-{}", rest);
        if let Ok(int) = from_str_radix(&negative, 2) {
            return Some(int);
        }
    }
    if digits_but_not_number(scalar) {
        return None;
    }
    from_str_radix(scalar, 10).ok()
}

pub(crate) fn parse_f64(scalar: &str) -> Option<f64> {
    let unpositive = if let Some(unpositive) = scalar.strip_prefix('+') {
        if unpositive.starts_with(['+', '-']) {
            return None;
        }
        unpositive
    } else {
        scalar
    };
    if let ".inf" | ".Inf" | ".INF" = unpositive {
        return Some(f64::INFINITY);
    }
    if let "-.inf" | "-.Inf" | "-.INF" = scalar {
        return Some(f64::NEG_INFINITY);
    }
    if let ".nan" | ".NaN" | ".NAN" = scalar {
        return Some(f64::NAN.copysign(1.0));
    }
    if let Ok(float) = unpositive.parse::<f64>()
        && float.is_finite()
    {
        return Some(float);
    }
    None
}

/// Leading zero(s) followed by digits is a string under YAML 1.2, so `0755`
/// stays `"0755"` rather than becoming the YAML 1.1 octal 493.
pub(crate) fn digits_but_not_number(scalar: &str) -> bool {
    let scalar = scalar.strip_prefix(['-', '+']).unwrap_or(scalar);
    scalar.len() > 1 && scalar.starts_with('0') && scalar[1..].bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn visit_int<'de, V>(visitor: V, v: &str) -> Result<Result<V::Value>, V>
where
    V: Visitor<'de>,
{
    if let Some(int) = parse_unsigned_int(v, u64::from_str_radix) {
        return Ok(visitor.visit_u64(int));
    }
    if let Some(int) = parse_negative_int(v, i64::from_str_radix) {
        return Ok(visitor.visit_i64(int));
    }
    if let Some(int) = parse_unsigned_int(v, u128::from_str_radix) {
        return Ok(visitor.visit_u128(int));
    }
    if let Some(int) = parse_negative_int(v, i128::from_str_radix) {
        return Ok(visitor.visit_i128(int));
    }
    Err(visitor)
}

/// Resolve a plain, untagged scalar: null, bool, integer, float, else string.
pub(crate) fn visit_untagged_scalar<'de, V>(visitor: V, v: &str) -> Result<V::Value>
where
    V: Visitor<'de>,
{
    if v.is_empty() || parse_null(v) == Some(()) {
        return visitor.visit_unit();
    }
    if let Some(boolean) = parse_bool(v) {
        return visitor.visit_bool(boolean);
    }
    let visitor = match visit_int(visitor, v) {
        Ok(result) => return result,
        Err(visitor) => visitor,
    };
    if !digits_but_not_number(v)
        && let Some(float) = parse_f64(v)
    {
        return visitor.visit_f64(float);
    }
    visitor.visit_str(v)
}

/// Whether a plain scalar with this text would be read back as the string
/// itself. Used by the serialiser to decide when a string must be quoted.
pub(crate) fn plain_reads_as_string(v: &str) -> bool {
    !(v.is_empty()
        || parse_null(v).is_some()
        || parse_bool(v).is_some()
        || parse_unsigned_int(v, u128::from_str_radix).is_some()
        || parse_negative_int(v, i128::from_str_radix).is_some()
        || (!digits_but_not_number(v) && parse_f64(v).is_some()))
}

pub(crate) fn visit_scalar<'de, V>(
    visitor: V,
    scalar: &ScalarRef<'_>,
    tagged_already: bool,
) -> Result<V::Value>
where
    V: Visitor<'de>,
{
    let v = scalar.value;
    if let (Some(tag), false) = (&scalar.tag, tagged_already) {
        if tag == TAG_BOOL {
            return match parse_bool(v) {
                Some(v) => visitor.visit_bool(v),
                None => Err(de::Error::invalid_value(Unexpected::Str(v), &"a boolean")),
            };
        } else if tag == TAG_INT {
            return match visit_int(visitor, v) {
                Ok(result) => result,
                Err(_) => Err(de::Error::invalid_value(Unexpected::Str(v), &"an integer")),
            };
        } else if tag == TAG_FLOAT {
            return match parse_f64(v) {
                Some(v) => visitor.visit_f64(v),
                None => Err(de::Error::invalid_value(Unexpected::Str(v), &"a float")),
            };
        } else if tag == TAG_NULL {
            return match parse_null(v) {
                Some(()) => visitor.visit_unit(),
                None => Err(de::Error::invalid_value(Unexpected::Str(v), &"null")),
            };
        } else if tag.starts_with('!') && scalar.style == ScalarStyle::Plain {
            return visit_untagged_scalar(visitor, v);
        }
    } else if scalar.style == ScalarStyle::Plain {
        return visit_untagged_scalar(visitor, v);
    }
    visitor.visit_str(v)
}

/// A plain scalar, or a literal-style (`|`) scalar explicitly tagged with
/// the expected core tag.
pub(crate) fn is_plain_or_tagged_literal_scalar(
    expected: &str,
    scalar: &ScalarRef<'_>,
    tagged_already: bool,
) -> bool {
    match (scalar.style, &scalar.tag, tagged_already) {
        (ScalarStyle::Plain, _, _) => true,
        (ScalarStyle::Literal, Some(tag), false) => tag == expected,
        _ => false,
    }
}

/// The enum variant named by a local tag: `!Variant` gives `Variant`, the
/// bare non-specific tag `!` gives `!`, and core tags give `None`.
pub(crate) fn parse_tag(tag: &Option<String>) -> Option<&str> {
    let tag = tag.as_deref()?;
    let rest = tag.strip_prefix('!')?;
    if rest.is_empty() {
        Some(tag)
    } else {
        Some(rest)
    }
}

/// The error for a scalar that a typed visitor cannot take, worded as
/// `serde_yaml` words it ("invalid type: string \"yes\", expected a boolean").
pub(crate) fn invalid_scalar_type(scalar: &ScalarRef<'_>, exp: &dyn de::Expected) -> Error {
    enum Void {}

    struct InvalidType<'a> {
        exp: &'a dyn de::Expected,
    }

    impl<'de> Visitor<'de> for InvalidType<'_> {
        type Value = Void;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            self.exp.fmt(formatter)
        }
    }

    match visit_scalar(InvalidType { exp }, scalar, false) {
        Ok(void) => match void {},
        Err(invalid_type) => invalid_type,
    }
}

/// The text of a float, with no third-party formatter: `.nan`, `.inf` and
/// `-.inf` as YAML spells them, otherwise Rust's shortest round-trip `{:?}`
/// form, which always keeps a `.` or an exponent (`1.0`, `1e20`, `1e-7`), so
/// it reads back as a float. serde_yaml uses `ryu`; where the two texts
/// differ (exponent thresholds) the differential tests pin each case.
pub(crate) fn float_text<F: std::fmt::Debug + Into<f64> + Copy>(v: F) -> String {
    let wide: f64 = v.into();
    if wide.is_nan() {
        ".nan".to_owned()
    } else if wide.is_infinite() {
        if wide.is_sign_negative() {
            "-.inf"
        } else {
            ".inf"
        }
        .to_owned()
    } else {
        format!("{v:?}")
    }
}
