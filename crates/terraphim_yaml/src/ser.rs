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
/// that quoting is decided once, when the tree becomes saphyr nodes.
enum Node {
    /// A string, quoted as needed when emitted.
    Str(String),
    /// A tag name from `collect_str` (see `check_for_tag`). It becomes a tag
    /// only as the single key of a map opened with length 1, which is how a
    /// `TaggedValue` serialises; anywhere else it is the string `!name`.
    TagKey(String),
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
            Node::TagKey(tag) => string_yaml(format!("!{tag}")),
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

/// Whether libyaml's reader accepts `c` unescaped (unsafe-libyaml 0.2.11
/// src/reader.rs): tab, line feed, carriage return, printable ASCII, NEL, and
/// the Unicode ranges outside the surrogates and U+FFFE/U+FFFF. Anything else
/// must be escaped, or serde_yaml cannot read the text back.
fn libyaml_printable(c: char) -> bool {
    matches!(c as u32,
        0x09 | 0x0A | 0x0D | 0x20..=0x7E | 0x85 | 0xA0..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF)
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
            c if !libyaml_printable(c) => {
                let code = c as u32;
                if code <= 0xFF {
                    out.push_str(&format!("\\x{code:02X}"));
                } else if code <= 0xFFFF {
                    out.push_str(&format!("\\u{code:04X}"));
                } else {
                    out.push_str(&format!("\\U{code:08X}"));
                }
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

    /// `TaggedValue` writes its tag through `collect_str`, and only a value
    /// whose `Display` writes `"!"` and then the name, as `Tag` does, counts
    /// as a tag. A `String` key goes through `serialize_str` and never does.
    fn collect_str<T: ?Sized + std::fmt::Display>(self, value: &T) -> Result<Node> {
        Ok(match check_for_tag(value) {
            MaybeTag::Tag(name) => Node::TagKey(name),
            MaybeTag::NotTag(text) => Node::Str(text),
        })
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
            detect_tag: len == Some(1),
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
    /// Only a map opened with length 1 (not a struct) can carry a tag, as in
    /// serde_yaml's serialiser (`State::CheckForTag`).
    detect_tag: bool,
}

impl MapBuilder {
    fn finish(mut self) -> Node {
        if self.detect_tag
            && self.entries.len() == 1
            && matches!(self.entries[0].0, Node::TagKey(_))
        {
            let (key, value) = self.entries.pop().expect("one entry");
            let Node::TagKey(name) = key else {
                unreachable!("checked above")
            };
            return Node::Tagged(name, Box::new(value));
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

enum MaybeTag {
    Tag(String),
    NotTag(String),
}

/// Ported from serde_yaml 0.9.34 src/value/tagged.rs `check_for_tag`
/// (David Tolnay, MIT OR Apache-2.0): a value is a tag when its `Display`
/// writes exactly `"!"` and then one more non-empty chunk, which is what
/// `Tag`'s `Display` (`write!(f, "!{}", name)`) does.
fn check_for_tag<T: ?Sized + std::fmt::Display>(value: &T) -> MaybeTag {
    enum CheckForTag {
        Empty,
        Bang,
        Tag(String),
        NotTag(String),
    }

    impl std::fmt::Write for CheckForTag {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            if s.is_empty() {
                return Ok(());
            }
            match self {
                CheckForTag::Empty => {
                    if s == "!" {
                        *self = CheckForTag::Bang;
                    } else {
                        *self = CheckForTag::NotTag(s.to_owned());
                    }
                }
                CheckForTag::Bang => {
                    *self = CheckForTag::Tag(s.to_owned());
                }
                CheckForTag::Tag(string) => {
                    let mut string = std::mem::take(string);
                    string.push_str(s);
                    *self = CheckForTag::NotTag(string);
                }
                CheckForTag::NotTag(string) => {
                    string.push_str(s);
                }
            }
            Ok(())
        }
    }

    let mut check = CheckForTag::Empty;
    std::fmt::write(&mut check, format_args!("{value}")).expect("Display into a String");
    match check {
        CheckForTag::Empty => MaybeTag::NotTag(String::new()),
        CheckForTag::Bang => MaybeTag::NotTag("!".to_owned()),
        CheckForTag::Tag(string) => MaybeTag::Tag(string),
        CheckForTag::NotTag(string) => MaybeTag::NotTag(string),
    }
}
