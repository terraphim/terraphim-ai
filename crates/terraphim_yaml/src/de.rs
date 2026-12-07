// The deserialiser: serde_yaml 0.9.34's `DeserializerFromEvents` (src/de.rs,
// David Tolnay, MIT OR Apache-2.0) ported from libyaml's event stream to
// saphyr's raw tree. The rules for each target type are unchanged; only the
// way the next node is found differs.

use std::fmt;

use saphyr::Yaml;
use saphyr_parser::{ScalarStyle, Tag as ParserTag};
use serde::de::value::StrDeserializer;
use serde::de::{
    self, Deserialize, DeserializeOwned, DeserializeSeed, Expected, Unexpected, Visitor,
};

use crate::error::{Error, Result};
use crate::load;
use crate::path::Path;
use crate::scalar::{
    self, ScalarRef, TAG_BOOL, TAG_FLOAT, TAG_INT, TAG_NULL, is_plain_or_tagged_literal_scalar,
    parse_bool, parse_f64, parse_null, parse_signed_int, parse_tag, parse_unsigned_int,
};

/// Deserialise an instance of `T` from YAML text.
///
/// The text must hold at most one document. An empty input (or one with only
/// comments) is an empty document, which deserialises as null, an empty
/// sequence or mapping, or `None`, as it does with `serde_yaml`.
pub fn from_str<T: DeserializeOwned>(input: &str) -> Result<T> {
    let document = load::load_single(input)?;
    let mut de = Deserializer {
        node: document.as_ref(),
        path: Path::Root,
        remaining_depth: 128,
        current_enum: None,
    };
    T::deserialize(&mut de)
}

/// The full text of a tag, matching what libyaml reports to `serde_yaml`:
/// `!Custom` for a local tag, `tag:yaml.org,2002:str` for `!!str`.
pub(crate) fn tag_string(tag: &ParserTag) -> String {
    format!("{}{}", tag.handle, tag.suffix)
}

/// One node of the raw tree, classified.
enum Node<'a> {
    /// No node: an empty document.
    Void,
    Scalar(ScalarRef<'a>),
    Sequence(&'a [Yaml<'a>], Option<String>),
    Mapping(&'a saphyr::Mapping<'a>, Option<String>),
}

fn classify<'a>(node: Option<&'a Yaml<'a>>) -> Result<Node<'a>> {
    let Some(node) = node else {
        return Ok(Node::Void);
    };
    Ok(match node {
        Yaml::BadValue => Node::Void,
        Yaml::Representation(value, style, tag) => Node::Scalar(ScalarRef {
            value: value.as_ref(),
            style: *style,
            tag: tag.as_ref().map(|tag| tag_string(tag)),
        }),
        Yaml::Sequence(items) => Node::Sequence(items, None),
        Yaml::Mapping(entries) => Node::Mapping(entries, None),
        Yaml::Tagged(tag, inner) => match inner.as_ref() {
            Yaml::Sequence(items) => Node::Sequence(items, Some(tag_string(tag))),
            Yaml::Mapping(entries) => Node::Mapping(entries, Some(tag_string(tag))),
            Yaml::Representation(value, style, _) => Node::Scalar(ScalarRef {
                value: value.as_ref(),
                style: *style,
                tag: Some(tag_string(tag)),
            }),
            other => return Err(unexpected_node(other)),
        },
        other => return Err(unexpected_node(other)),
    })
}

fn unexpected_node(node: &Yaml<'_>) -> Error {
    // The loader runs with early_parse(false) and resolves aliases itself,
    // so resolved scalars and alias nodes never reach the deserialiser.
    Error::new(format!("unexpected YAML node in the raw tree: {node:?}"))
}

fn invalid_type(node: &Node<'_>, exp: &dyn Expected) -> Error {
    match node {
        Node::Scalar(scalar) => scalar::invalid_scalar_type(scalar, exp),
        Node::Sequence(..) => de::Error::invalid_type(Unexpected::Seq, exp),
        Node::Mapping(..) => de::Error::invalid_type(Unexpected::Map, exp),
        Node::Void => Error::end_of_stream(),
    }
}

/// An empty value (`key:`) or empty document: read as an empty sequence or
/// mapping where one is expected.
fn is_empty_plain(node: &Node<'_>) -> bool {
    match node {
        Node::Void => true,
        Node::Scalar(scalar) => scalar.value.is_empty() && scalar.style == ScalarStyle::Plain,
        _ => false,
    }
}

#[derive(Clone)]
struct CurrentEnum {
    name: Option<&'static str>,
    tag: String,
}

/// Deserialises one node of saphyr's raw tree.
pub(crate) struct Deserializer<'a, 'p> {
    node: Option<&'a Yaml<'a>>,
    path: Path<'p>,
    remaining_depth: u8,
    /// Set while deserialising the content of a `!Tag`ged enum variant, so
    /// that the tag is not applied twice.
    current_enum: Option<CurrentEnum>,
}

impl<'a, 'p> Deserializer<'a, 'p> {
    fn visit_sequence<'de, V: Visitor<'de>>(
        &mut self,
        visitor: V,
        items: &'a [Yaml<'a>],
    ) -> Result<V::Value> {
        let depth = self
            .remaining_depth
            .checked_sub(1)
            .ok_or_else(Error::recursion_limit_exceeded)?;
        let mut seq = SeqAccess {
            items: items.iter(),
            path: self.path,
            remaining_depth: depth,
            len: 0,
        };
        let value = visitor.visit_seq(&mut seq)?;
        let consumed = seq.len;
        if consumed == items.len() {
            Ok(value)
        } else {
            Err(de::Error::invalid_length(
                items.len(),
                &ExpectedSeq(consumed),
            ))
        }
    }

    fn visit_mapping<'de, V: Visitor<'de>>(
        &mut self,
        visitor: V,
        entries: &'a saphyr::Mapping<'a>,
    ) -> Result<V::Value> {
        let depth = self
            .remaining_depth
            .checked_sub(1)
            .ok_or_else(Error::recursion_limit_exceeded)?;
        let mut map = MapAccess {
            entries: entries.iter().collect::<Vec<_>>().into_iter(),
            path: self.path,
            remaining_depth: depth,
            key_enum: self.current_enum.clone(),
            len: 0,
            value: None,
            key: None,
        };
        let value = visitor.visit_map(&mut map)?;
        let consumed = map.len;
        if consumed == entries.len() {
            Ok(value)
        } else {
            Err(de::Error::invalid_length(
                entries.len(),
                &ExpectedMap(consumed),
            ))
        }
    }

    fn empty_seq<'de, V: Visitor<'de>>(&self, visitor: V) -> Result<V::Value> {
        visitor.visit_seq(SeqAccess {
            items: Default::default(),
            path: self.path,
            remaining_depth: self.remaining_depth,
            len: 0,
        })
    }

    fn empty_map<'de, V: Visitor<'de>>(&self, visitor: V) -> Result<V::Value> {
        visitor.visit_map(MapAccess {
            entries: Vec::new().into_iter(),
            path: self.path,
            remaining_depth: self.remaining_depth,
            key_enum: None,
            len: 0,
            value: None,
            key: None,
        })
    }

    fn enum_access(&mut self, name: Option<&'static str>, tag: &str) -> EnumAccess<'_, 'a, 'p> {
        EnumAccess {
            de: self,
            name,
            tag: tag.to_owned(),
        }
    }
}

struct ExpectedSeq(usize);

impl Expected for ExpectedSeq {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 == 1 {
            write!(formatter, "sequence of 1 element")
        } else {
            write!(formatter, "sequence of {} elements", self.0)
        }
    }
}

struct ExpectedMap(usize);

impl Expected for ExpectedMap {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 == 1 {
            write!(formatter, "map containing 1 entry")
        } else {
            write!(formatter, "map containing {} entries", self.0)
        }
    }
}

/// Generates the integer and float methods, which differ only in the core
/// tag they accept, the parser and the visitor method.
macro_rules! deserialize_number {
    ($method:ident, $tag:expr, $parse:expr, $visit:ident) => {
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            let tagged_already = self.current_enum.is_some();
            let node = classify(self.node)?;
            if let Node::Scalar(scalar) = &node {
                if is_plain_or_tagged_literal_scalar($tag, scalar, tagged_already) {
                    if let Some(number) = ($parse)(scalar.value) {
                        return visitor
                            .$visit::<Error>(number)
                            .map_err(|e| e.with_path(&self.path));
                    }
                }
            }
            Err(invalid_type(&node, &visitor).with_path(&self.path))
        }
    };
}

impl<'de, 'a, 'p> de::Deserializer<'de> for &mut Deserializer<'a, 'p> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let tagged_already = self.current_enum.is_some();
        let node = classify(self.node)?;
        let enum_tag = |tag: &Option<String>| -> Option<String> {
            if tagged_already {
                None
            } else {
                parse_tag(tag).map(str::to_owned)
            }
        };
        let result = match &node {
            Node::Scalar(scalar) => match enum_tag(&scalar.tag) {
                Some(tag) => visitor.visit_enum(self.enum_access(None, &tag)),
                None => scalar::visit_scalar(visitor, scalar, tagged_already),
            },
            Node::Sequence(items, tag) => match enum_tag(tag) {
                Some(tag) => visitor.visit_enum(self.enum_access(None, &tag)),
                None => self.visit_sequence(visitor, items),
            },
            Node::Mapping(entries, tag) => match enum_tag(tag) {
                Some(tag) => visitor.visit_enum(self.enum_access(None, &tag)),
                None => self.visit_mapping(visitor, entries),
            },
            Node::Void => visitor.visit_none(),
        };
        result.map_err(|e| e.with_path(&self.path))
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let tagged_already = self.current_enum.is_some();
        let node = classify(self.node)?;
        if let Node::Scalar(scalar) = &node
            && is_plain_or_tagged_literal_scalar(TAG_BOOL, scalar, tagged_already)
            && let Some(boolean) = parse_bool(scalar.value)
        {
            return visitor
                .visit_bool::<Error>(boolean)
                .map_err(|e| e.with_path(&self.path));
        }
        Err(invalid_type(&node, &visitor).with_path(&self.path))
    }

    deserialize_number!(
        deserialize_i64,
        TAG_INT,
        |v: &str| parse_signed_int(v, i64::from_str_radix),
        visit_i64
    );
    deserialize_number!(
        deserialize_i128,
        TAG_INT,
        |v: &str| parse_signed_int(v, i128::from_str_radix),
        visit_i128
    );
    deserialize_number!(
        deserialize_u64,
        TAG_INT,
        |v: &str| parse_unsigned_int(v, u64::from_str_radix),
        visit_u64
    );
    deserialize_number!(
        deserialize_u128,
        TAG_INT,
        |v: &str| parse_unsigned_int(v, u128::from_str_radix),
        visit_u128
    );
    deserialize_number!(deserialize_f64, TAG_FLOAT, parse_f64, visit_f64);

    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_i64(visitor)
    }

    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_i64(visitor)
    }

    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_i64(visitor)
    }

    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_u64(visitor)
    }

    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_u64(visitor)
    }

    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_u64(visitor)
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_f64(visitor)
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_str(visitor)
    }

    /// Any scalar gives its text: `42`, `true` and `0755` into a `String` are
    /// `"42"`, `"true"` and `"0755"`.
    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let node = classify(self.node)?;
        match &node {
            Node::Scalar(scalar) => visitor.visit_str(scalar.value),
            other => Err(invalid_type(other, &visitor)),
        }
        .map_err(|e| e.with_path(&self.path))
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value> {
        Err(Error::bytes_unsupported())
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value> {
        Err(Error::bytes_unsupported())
    }

    /// Null (`~`, `null`, an empty value or an empty document) is `None`;
    /// anything else, including the quoted string `"null"`, is `Some`.
    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let node = classify(self.node)?;
        let is_some = match &node {
            Node::Scalar(scalar) => {
                let tagged_already = self.current_enum.is_some();
                if scalar.style != ScalarStyle::Plain {
                    true
                } else if let (Some(tag), false) = (&scalar.tag, tagged_already) {
                    if tag == TAG_NULL {
                        if parse_null(scalar.value).is_some() {
                            false
                        } else {
                            return Err(de::Error::invalid_value(
                                Unexpected::Str(scalar.value),
                                &"null",
                            ));
                        }
                    } else {
                        true
                    }
                } else {
                    !scalar.value.is_empty() && parse_null(scalar.value).is_none()
                }
            }
            Node::Sequence(..) | Node::Mapping(..) => true,
            Node::Void => false,
        };
        if is_some {
            visitor.visit_some(self)
        } else {
            visitor.visit_none()
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let tagged_already = self.current_enum.is_some();
        let node = classify(self.node)?;
        match &node {
            Node::Scalar(scalar) => {
                let is_null = if scalar.style != ScalarStyle::Plain {
                    false
                } else if let (Some(tag), false) = (&scalar.tag, tagged_already) {
                    tag == TAG_NULL && parse_null(scalar.value).is_some()
                } else {
                    scalar.value.is_empty() || parse_null(scalar.value).is_some()
                };
                if is_null {
                    visitor.visit_unit()
                } else {
                    Err(de::Error::invalid_value(
                        Unexpected::Str(scalar.value),
                        &"null",
                    ))
                }
            }
            Node::Void => visitor.visit_unit(),
            other => Err(invalid_type(other, &visitor)),
        }
        .map_err(|e| e.with_path(&self.path))
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        let previous_depth = self.remaining_depth;
        self.remaining_depth = previous_depth
            .checked_sub(1)
            .ok_or_else(Error::recursion_limit_exceeded)?;
        let result = visitor.visit_newtype_struct(&mut *self);
        self.remaining_depth = previous_depth;
        result
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let node = classify(self.node)?;
        match &node {
            Node::Sequence(items, _) => self.visit_sequence(visitor, items),
            other if is_empty_plain(other) => self.empty_seq(visitor),
            other => Err(invalid_type(other, &visitor)),
        }
        .map_err(|e| e.with_path(&self.path))
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let node = classify(self.node)?;
        match &node {
            Node::Mapping(entries, _) => self.visit_mapping(visitor, entries),
            other if is_empty_plain(other) => self.empty_map(visitor),
            other => Err(invalid_type(other, &visitor)),
        }
        .map_err(|e| e.with_path(&self.path))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_map(visitor)
    }

    /// An enum is a plain scalar naming a unit variant, or a node tagged
    /// `!Variant`. The untagged single-key-map form is rejected, as in
    /// `serde_yaml` 0.9.
    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        let node = classify(self.node)?;
        let current_enum = self.current_enum.clone();
        let result = if let Some(current_enum) = current_enum {
            match &node {
                Node::Scalar(scalar) if !scalar.value.is_empty() => {
                    visitor.visit_enum(UnitVariantAccess { de: self })
                }
                _ => {
                    let message = match current_enum.name {
                        Some(outer) => format!(
                            "deserializing nested enum in {}::{} from YAML is not supported yet",
                            outer, current_enum.tag,
                        ),
                        None => format!(
                            "deserializing nested enum in !{} from YAML is not supported yet",
                            current_enum.tag,
                        ),
                    };
                    Err(Error::new(message))
                }
            }
        } else {
            match &node {
                Node::Scalar(scalar) => match parse_tag(&scalar.tag).map(str::to_owned) {
                    Some(tag) => visitor.visit_enum(self.enum_access(Some(name), &tag)),
                    None => visitor.visit_enum(UnitVariantAccess { de: self }),
                },
                Node::Mapping(_, tag) => match parse_tag(tag).map(str::to_owned) {
                    Some(tag) => visitor.visit_enum(self.enum_access(Some(name), &tag)),
                    None => Err(de::Error::invalid_type(
                        Unexpected::Map,
                        &"a YAML tag starting with '!'",
                    )),
                },
                Node::Sequence(_, tag) => match parse_tag(tag).map(str::to_owned) {
                    Some(tag) => visitor.visit_enum(self.enum_access(Some(name), &tag)),
                    None => Err(de::Error::invalid_type(
                        Unexpected::Seq,
                        &"a YAML tag starting with '!'",
                    )),
                },
                Node::Void => Err(Error::end_of_stream()),
            }
        };
        result.map_err(|e| e.with_path(&self.path))
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        visitor.visit_unit()
    }
}

struct SeqAccess<'a, 'p> {
    items: std::slice::Iter<'a, Yaml<'a>>,
    path: Path<'p>,
    remaining_depth: u8,
    len: usize,
}

impl<'de> de::SeqAccess<'de> for SeqAccess<'_, '_> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>> {
        let Some(item) = self.items.next() else {
            return Ok(None);
        };
        let mut element = Deserializer {
            node: Some(item),
            path: Path::Seq {
                parent: &self.path,
                index: self.len,
            },
            remaining_depth: self.remaining_depth,
            current_enum: None,
        };
        self.len += 1;
        seed.deserialize(&mut element).map(Some)
    }
}

struct MapAccess<'a, 'p> {
    entries: std::vec::IntoIter<(&'a Yaml<'a>, &'a Yaml<'a>)>,
    path: Path<'p>,
    remaining_depth: u8,
    /// Keys are read with the mapping's own enum state, as `serde_yaml` does.
    key_enum: Option<CurrentEnum>,
    len: usize,
    value: Option<&'a Yaml<'a>>,
    key: Option<&'a str>,
}

impl<'de> de::MapAccess<'de> for MapAccess<'_, '_> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>> {
        let Some((key, value)) = self.entries.next() else {
            return Ok(None);
        };
        self.len += 1;
        self.value = Some(value);
        self.key = match key {
            Yaml::Representation(text, ..) => Some(text.as_ref()),
            _ => None,
        };
        let mut key_de = Deserializer {
            node: Some(key),
            path: self.path,
            remaining_depth: self.remaining_depth,
            current_enum: self.key_enum.clone(),
        };
        seed.deserialize(&mut key_de).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value> {
        let path = match self.key {
            Some(key) => Path::Map {
                parent: &self.path,
                key,
            },
            None => Path::Unknown { parent: &self.path },
        };
        let mut value_de = Deserializer {
            node: self.value.take(),
            path,
            remaining_depth: self.remaining_depth,
            current_enum: None,
        };
        seed.deserialize(&mut value_de)
    }
}

struct EnumAccess<'s, 'a, 'p> {
    de: &'s mut Deserializer<'a, 'p>,
    name: Option<&'static str>,
    tag: String,
}

impl<'de, 'a, 'p> de::EnumAccess<'de> for EnumAccess<'_, 'a, 'p> {
    type Error = Error;
    type Variant = Deserializer<'a, 'p>;

    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self::Variant)> {
        let variant = seed.deserialize(StrDeserializer::<Error>::new(&self.tag))?;
        let content = Deserializer {
            node: self.de.node,
            path: self.de.path,
            remaining_depth: self.de.remaining_depth,
            current_enum: Some(CurrentEnum {
                name: self.name,
                tag: self.tag,
            }),
        };
        Ok((variant, content))
    }
}

impl<'de> de::VariantAccess<'de> for Deserializer<'_, '_> {
    type Error = Error;

    fn unit_variant(mut self) -> Result<()> {
        <()>::deserialize(&mut self)
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(mut self, seed: T) -> Result<T::Value> {
        seed.deserialize(&mut self)
    }

    fn tuple_variant<V: Visitor<'de>>(mut self, _len: usize, visitor: V) -> Result<V::Value> {
        de::Deserializer::deserialize_seq(&mut self, visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        mut self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        de::Deserializer::deserialize_struct(&mut self, "", fields, visitor)
    }
}

struct UnitVariantAccess<'s, 'a, 'p> {
    de: &'s mut Deserializer<'a, 'p>,
}

impl<'de, 's, 'a, 'p> de::EnumAccess<'de> for UnitVariantAccess<'s, 'a, 'p> {
    type Error = Error;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self::Variant)> {
        Ok((seed.deserialize(&mut *self.de)?, self))
    }
}

impl<'de> de::VariantAccess<'de> for UnitVariantAccess<'_, '_, '_> {
    type Error = Error;

    fn unit_variant(self) -> Result<()> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, _seed: T) -> Result<T::Value> {
        Err(de::Error::invalid_type(
            Unexpected::UnitVariant,
            &"newtype variant",
        ))
    }

    fn tuple_variant<V: Visitor<'de>>(self, _len: usize, _visitor: V) -> Result<V::Value> {
        Err(de::Error::invalid_type(
            Unexpected::UnitVariant,
            &"tuple variant",
        ))
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value> {
        Err(de::Error::invalid_type(
            Unexpected::UnitVariant,
            &"struct variant",
        ))
    }
}
