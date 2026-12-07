//! Serialisation: serde data model -> saphyr `Yaml` tree -> saphyr's
//! `YamlEmitter`.
//!
//! Every scalar is handed to the emitter as an explicit
//! `Yaml::Representation`, so this module, not the emitter, decides how each
//! scalar is written. A string is written plain only when this crate's own
//! reader would give the same string back (see `scalar::plain_reads_as_string`)
//! and it has no characters with YAML meaning; otherwise it is double-quoted
//! with escapes. Enum variants with content are written as `!Variant`, as
//! `serde_yaml` writes them. The text differs from `serde_yaml`'s in quoting
//! choices and layout; what it reads back as is the same, which the
//! round-trip tests check against `serde_yaml` in both directions.

use std::borrow::Cow;

use saphyr::{Yaml, YamlEmitter};
use saphyr_parser::{ScalarStyle, Tag as ParserTag};
use serde::ser::{self, Serialize};

use crate::error::{Error, Result};
use crate::scalar::plain_reads_as_string;

/// Serialise `value` as a YAML document. The output has no leading `---`
/// and ends with a newline.
pub fn to_string<T: ?Sized + Serialize>(value: &T) -> Result<String> {
    let node = value.serialize(Serializer)?;
    let yaml = node.into_yaml()?;
    let mut out = String::new();
    YamlEmitter::new(&mut out)
        .dump(&yaml)
        .map_err(|error| Error::new(format!("YAML emitter error: {error}")))?;
    let mut text = match out.strip_prefix("---\n") {
        Some(body) => body.to_owned(),
        None => out
            .strip_prefix("---")
            .unwrap_or(&out)
            .trim_start()
            .to_owned(),
    };
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Ok(text)
}

/// The serialiser's own tree. Strings are kept apart from other scalars so
/// that quoting is decided once, when the tree becomes saphyr nodes, and so a
/// one-entry `{"!Tag": value}` map can be recognised as a tagged value.
enum Node {
    /// A string, quoted as needed when emitted.
    Str(String),
    /// A scalar emitted exactly as given: numbers, booleans, null.
    Plain(String),
    Seq(Vec<Node>),
    Map(Vec<(Node, Node)>),
    Tagged(String, Box<Node>),
}

impl Node {
    fn into_yaml(self) -> Result<Yaml<'static>> {
        Ok(match self {
            Node::Str(s) => string_yaml(s),
            Node::Plain(s) => Yaml::Representation(Cow::Owned(s), ScalarStyle::Plain, None),
            Node::Seq(items) => Yaml::Sequence(
                items
                    .into_iter()
                    .map(Node::into_yaml)
                    .collect::<Result<Vec<_>>>()?,
            ),
            Node::Map(entries) => {
                let mut mapping = saphyr::Mapping::new();
                for (k, v) in entries {
                    mapping.insert(k.into_yaml()?, v.into_yaml()?);
                }
                Yaml::Mapping(mapping)
            }
            Node::Tagged(tag, inner) => {
                if matches!(*inner, Node::Tagged(..)) {
                    return Err(Error::new(
                        "serializing nested enums in YAML is not supported yet",
                    ));
                }
                Yaml::Tagged(
                    Cow::Owned(ParserTag {
                        handle: "!".to_owned(),
                        suffix: tag,
                    }),
                    Box::new(inner.into_yaml()?),
                )
            }
        })
    }
}

/// Words that YAML 1.1 readers take as booleans or null. This crate's
/// reader keeps them as strings, but other tools that read the files
/// (GitHub Actions, PyYAML) may not, so they are always quoted.
const YAML_1_1_WORDS: &[&str] = &[
    "y", "Y", "yes", "Yes", "YES", "n", "N", "no", "No", "NO", "on", "On", "ON", "off", "Off",
    "OFF",
];

fn plain_safe(s: &str) -> bool {
    let Some(first) = s.chars().next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_' || first == '/')
        && !s.ends_with(' ')
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '-' | '.' | '/' | '+' | '(' | ')' | '=' | '$' | ' ')
        })
        && !YAML_1_1_WORDS.contains(&s)
        && plain_reads_as_string(s)
}

fn string_yaml(s: String) -> Yaml<'static> {
    if plain_safe(&s) {
        Yaml::Representation(Cow::Owned(s), ScalarStyle::Plain, None)
    } else {
        Yaml::Representation(
            Cow::Owned(escape_double_quoted(&s)),
            ScalarStyle::DoubleQuoted,
            None,
        )
    }
}

/// The body of a YAML double-quoted scalar (without the quotes).
fn escape_double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            '\u{85}' => out.push_str("\\N"),
            '\u{2028}' => out.push_str("\\L"),
            '\u{2029}' => out.push_str("\\P"),
            '\u{feff}' => out.push_str("\\uFEFF"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                out.push_str(&format!("\\x{:02X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

fn float_text(v: f64) -> String {
    if v.is_nan() {
        ".nan".to_owned()
    } else if v.is_infinite() {
        (if v.is_sign_negative() {
            "-.inf"
        } else {
            ".inf"
        })
        .to_owned()
    } else {
        ryu::Buffer::new().format_finite(v).to_owned()
    }
}

fn int_text(v: impl itoa::Integer) -> Node {
    Node::Plain(itoa::Buffer::new().format(v).to_owned())
}

struct Serializer;

impl ser::Serializer for Serializer {
    type Ok = Node;
    type Error = Error;
    type SerializeSeq = SeqBuilder;
    type SerializeTuple = SeqBuilder;
    type SerializeTupleStruct = SeqBuilder;
    type SerializeTupleVariant = SeqBuilder;
    type SerializeMap = MapBuilder;
    type SerializeStruct = MapBuilder;
    type SerializeStructVariant = MapBuilder;

    fn serialize_bool(self, v: bool) -> Result<Node> {
        Ok(Node::Plain(if v { "true" } else { "false" }.to_owned()))
    }

    fn serialize_i8(self, v: i8) -> Result<Node> {
        Ok(int_text(v))
    }

    fn serialize_i16(self, v: i16) -> Result<Node> {
        Ok(int_text(v))
    }

    fn serialize_i32(self, v: i32) -> Result<Node> {
        Ok(int_text(v))
    }

    fn serialize_i64(self, v: i64) -> Result<Node> {
        Ok(int_text(v))
    }

    fn serialize_i128(self, v: i128) -> Result<Node> {
        Ok(int_text(v))
    }

    fn serialize_u8(self, v: u8) -> Result<Node> {
        Ok(int_text(v))
    }

    fn serialize_u16(self, v: u16) -> Result<Node> {
        Ok(int_text(v))
    }

    fn serialize_u32(self, v: u32) -> Result<Node> {
        Ok(int_text(v))
    }

    fn serialize_u64(self, v: u64) -> Result<Node> {
        Ok(int_text(v))
    }

    fn serialize_u128(self, v: u128) -> Result<Node> {
        Ok(int_text(v))
    }

    fn serialize_f32(self, v: f32) -> Result<Node> {
        Ok(Node::Plain(if v.is_finite() {
            ryu::Buffer::new().format_finite(v).to_owned()
        } else {
            float_text(f64::from(v))
        }))
    }

    fn serialize_f64(self, v: f64) -> Result<Node> {
        Ok(Node::Plain(float_text(v)))
    }

    fn serialize_char(self, v: char) -> Result<Node> {
        Ok(Node::Str(v.to_string()))
    }

    fn serialize_str(self, v: &str) -> Result<Node> {
        Ok(Node::Str(v.to_owned()))
    }

    fn serialize_bytes(self, _v: &[u8]) -> Result<Node> {
        Err(Error::bytes_unsupported())
    }

    fn serialize_none(self) -> Result<Node> {
        self.serialize_unit()
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<Node> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<Node> {
        Ok(Node::Plain("null".to_owned()))
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<Node> {
        self.serialize_unit()
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<Node> {
        Ok(Node::Str(variant.to_owned()))
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<Node> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Node> {
        Ok(Node::Tagged(
            variant.to_owned(),
            Box::new(value.serialize(Serializer)?),
        ))
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<SeqBuilder> {
        Ok(SeqBuilder {
            items: Vec::with_capacity(len.unwrap_or(0)),
            variant: None,
        })
    }

    fn serialize_tuple(self, len: usize) -> Result<SeqBuilder> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_struct(self, _name: &'static str, len: usize) -> Result<SeqBuilder> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<SeqBuilder> {
        Ok(SeqBuilder {
            items: Vec::with_capacity(len),
            variant: Some(variant),
        })
    }

    fn serialize_map(self, len: Option<usize>) -> Result<MapBuilder> {
        Ok(MapBuilder {
            entries: Vec::with_capacity(len.unwrap_or(0)),
            pending_key: None,
            variant: None,
            detect_tag: true,
        })
    }

    fn serialize_struct(self, _name: &'static str, len: usize) -> Result<MapBuilder> {
        Ok(MapBuilder {
            entries: Vec::with_capacity(len),
            pending_key: None,
            variant: None,
            detect_tag: false,
        })
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<MapBuilder> {
        Ok(MapBuilder {
            entries: Vec::with_capacity(len),
            pending_key: None,
            variant: Some(variant),
            detect_tag: false,
        })
    }
}

struct SeqBuilder {
    items: Vec<Node>,
    variant: Option<&'static str>,
}

impl SeqBuilder {
    fn push<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        self.items.push(value.serialize(Serializer)?);
        Ok(())
    }

    fn finish(self) -> Node {
        let seq = Node::Seq(self.items);
        match self.variant {
            Some(variant) => Node::Tagged(variant.to_owned(), Box::new(seq)),
            None => seq,
        }
    }
}

impl ser::SerializeSeq for SeqBuilder {
    type Ok = Node;
    type Error = Error;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        self.push(value)
    }

    fn end(self) -> Result<Node> {
        Ok(self.finish())
    }
}

impl ser::SerializeTuple for SeqBuilder {
    type Ok = Node;
    type Error = Error;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        self.push(value)
    }

    fn end(self) -> Result<Node> {
        Ok(self.finish())
    }
}

impl ser::SerializeTupleStruct for SeqBuilder {
    type Ok = Node;
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        self.push(value)
    }

    fn end(self) -> Result<Node> {
        Ok(self.finish())
    }
}

impl ser::SerializeTupleVariant for SeqBuilder {
    type Ok = Node;
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        self.push(value)
    }

    fn end(self) -> Result<Node> {
        Ok(self.finish())
    }
}

struct MapBuilder {
    entries: Vec<(Node, Node)>,
    pending_key: Option<Node>,
    variant: Option<&'static str>,
    /// Only a plain map (not a struct) can carry a `{"!Tag": value}` entry.
    detect_tag: bool,
}

impl MapBuilder {
    fn finish(mut self) -> Node {
        if self.detect_tag
            && self.entries.len() == 1
            && let (Node::Str(key), _) = &self.entries[0]
            && key.len() > 1
            && key.starts_with('!')
        {
            let (key, value) = self.entries.pop().expect("one entry");
            let Node::Str(key) = key else {
                unreachable!("checked above")
            };
            return Node::Tagged(key[1..].to_owned(), Box::new(value));
        }
        let map = Node::Map(self.entries);
        match self.variant {
            Some(variant) => Node::Tagged(variant.to_owned(), Box::new(map)),
            None => map,
        }
    }
}

impl ser::SerializeMap for MapBuilder {
    type Ok = Node;
    type Error = Error;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<()> {
        self.pending_key = Some(key.serialize(Serializer)?);
        Ok(())
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        let key = self
            .pending_key
            .take()
            .ok_or_else(|| Error::new("serialize_value called before serialize_key"))?;
        self.entries.push((key, value.serialize(Serializer)?));
        Ok(())
    }

    fn end(self) -> Result<Node> {
        Ok(self.finish())
    }
}

impl ser::SerializeStruct for MapBuilder {
    type Ok = Node;
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<()> {
        self.entries
            .push((Node::Str(key.to_owned()), value.serialize(Serializer)?));
        Ok(())
    }

    fn end(self) -> Result<Node> {
        Ok(self.finish())
    }
}

impl ser::SerializeStructVariant for MapBuilder {
    type Ok = Node;
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<()> {
        self.entries
            .push((Node::Str(key.to_owned()), value.serialize(Serializer)?));
        Ok(())
    }

    fn end(self) -> Result<Node> {
        Ok(self.finish())
    }
}
