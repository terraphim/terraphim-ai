//! The token value model.
//!
//! A value is a sequence of segments: typed text and pinned tokens. Text
//! counts its UTF-16 code units towards the value's length, and every token
//! counts as exactly one unit, so a host can address a token as a single
//! caret position.

use serde::{Deserialize, Serialize};

use crate::offset::{Utf16Range, utf16_len};

/// A document value: typed text interleaved with pinned tokens.
pub type Value = Vec<Segment>;

/// One segment of a [`Value`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Segment {
    /// Typed text.
    Text(String),
    /// A pinned token.
    Token(Token),
}

impl Segment {
    /// The typed text of this segment, if it is text.
    pub fn text(&self) -> Option<&str> {
        match self {
            Segment::Text(text) => Some(text),
            Segment::Token(_) => None,
        }
    }

    /// The token of this segment, if it is one.
    pub fn token(&self) -> Option<&Token> {
        match self {
            Segment::Text(_) => None,
            Segment::Token(token) => Some(token),
        }
    }

    /// The length of this segment in UTF-16 units: the code units of its
    /// text, or one for a token.
    pub fn utf16_len(&self) -> usize {
        match self {
            Segment::Text(text) => utf16_len(text),
            Segment::Token(_) => 1,
        }
    }
}

/// A pinned token: a span of the value that stands for a concept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Token {
    /// The token's identifier, unique within one value.
    #[serde(default)]
    pub id: String,
    /// What the token stands for, for example `concept`.
    #[serde(default)]
    pub kind: String,
    /// The concept value the token carries.
    #[serde(default)]
    pub value: String,
    /// The text shown for the token.
    #[serde(default)]
    pub label: String,
    /// Free-form payload, for example the concept id and its display name.
    #[serde(default)]
    pub data: serde_json::Value,
}

impl Token {
    /// A token with the given identity and no payload.
    pub fn new(
        id: impl Into<String>,
        kind: impl Into<String>,
        value: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
            value: value.into(),
            label: label.into(),
            data: serde_json::Value::Null,
        }
    }
}

/// The length of `value` in UTF-16 units: every token counts as one unit.
pub fn utf16_len_of(value: &Value) -> usize {
    value.iter().map(Segment::utf16_len).sum()
}

/// The range of every segment of `value`, in UTF-16 units.
pub fn segment_ranges(value: &Value) -> Vec<Utf16Range> {
    let mut ranges = Vec::with_capacity(value.len());
    let mut at = 0;
    for segment in value {
        let end = at + segment.utf16_len();
        ranges.push(Utf16Range::new(at, end));
        at = end;
    }
    ranges
}

/// The plain text of `value`: typed text as written, and every token as its
/// label.
pub fn plain_text(value: &Value) -> String {
    let mut out = String::new();
    for segment in value {
        match segment {
            Segment::Text(text) => out.push_str(text),
            Segment::Token(token) => out.push_str(&token.label),
        }
    }
    out
}

/// The token with the given id, if the value holds one.
pub fn token_by_id<'a>(value: &'a Value, id: &str) -> Option<&'a Token> {
    value
        .iter()
        .filter_map(Segment::token)
        .find(|token| token.id == id)
}

/// The typed text of `value`, with the mapping back into the value.
#[derive(Debug, Clone, PartialEq)]
pub struct TypedView {
    /// The typed text: the text segments of the value, joined.
    pub text: String,
    /// One span per text segment, mapping typed text to value offsets.
    pub spans: Vec<TypedSpan>,
}

/// One text segment, in typed-text coordinates and in value coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypedSpan {
    /// The span in the typed text.
    pub typed: Utf16Range,
    /// The span in the value.
    pub value: Utf16Range,
}

impl TypedView {
    /// The value offset of a typed-text offset.
    ///
    /// An offset at the end of a span maps to the end of that span, so a
    /// caret between two spans keeps its place. An offset past the typed
    /// text maps to the end of the value's typed part.
    pub fn value_offset(&self, typed_offset: usize) -> usize {
        for span in &self.spans {
            if typed_offset <= span.typed.end {
                return span.value.start + (typed_offset - span.typed.start);
            }
        }
        self.spans.last().map_or(0, |span| span.value.end)
    }

    /// The typed-text offset of a value offset.
    ///
    /// A value offset inside a token maps to the end of the typed text
    /// before that token, because a token holds no typed text.
    pub fn typed_offset(&self, value_offset: usize) -> usize {
        for span in &self.spans {
            if value_offset < span.value.end {
                return span.typed.start + (value_offset - span.value.start);
            }
            if value_offset == span.value.end {
                return span.typed.end;
            }
        }
        self.spans.last().map_or(0, |span| span.typed.end)
    }

    /// The value range of a typed-text range.
    ///
    /// Where two spans meet, one typed offset stands for two value offsets:
    /// the end of the span before a token and the start of the span after
    /// it. A non-empty range covers text, so its start belongs to the span
    /// that holds its first unit and its end to the span that holds its last
    /// unit. An empty range is a caret and maps as [`Self::value_offset`]
    /// does.
    pub fn value_range(&self, typed: Utf16Range) -> Utf16Range {
        if typed.is_empty() {
            return Utf16Range::empty(self.value_offset(typed.start));
        }
        let start = self
            .spans
            .iter()
            .find(|span| typed.start < span.typed.end)
            .map_or_else(
                || self.value_offset(typed.start),
                |span| span.value.start + (typed.start - span.typed.start),
            );
        Utf16Range::new(start, self.value_offset(typed.end))
    }
}

/// The typed text of `value`, with the mapping back into the value.
///
/// Tokens are opaque here: they hold no typed text, so the typed text of a
/// value is the text of its text segments only.
pub fn typed_view(value: &Value) -> TypedView {
    let mut text = String::new();
    let mut spans = Vec::new();
    let mut typed_at = 0;
    let mut value_at = 0;
    for segment in value {
        match segment {
            Segment::Text(segment_text) => {
                let len = utf16_len(segment_text);
                text.push_str(segment_text);
                spans.push(TypedSpan {
                    typed: Utf16Range::new(typed_at, typed_at + len),
                    value: Utf16Range::new(value_at, value_at + len),
                });
                typed_at += len;
                value_at += len;
            }
            Segment::Token(_) => {
                value_at += 1;
            }
        }
    }
    TypedView { text, spans }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        vec![
            Segment::Text("hello ".to_string()),
            Segment::Token(Token::new("t1", "concept", "decision", "Decision")),
            Segment::Text("!".to_string()),
        ]
    }

    #[test]
    fn tokens_count_as_one_unit() {
        // "hello " is six units, the token one, "!" one.
        assert_eq!(utf16_len_of(&sample()), 8);
        let ranges = segment_ranges(&sample());
        assert_eq!(ranges[1], Utf16Range::new(6, 7));
    }

    #[test]
    fn plain_text_uses_token_labels() {
        assert_eq!(plain_text(&sample()), "hello Decision!");
    }

    #[test]
    fn typed_view_skips_tokens() {
        let view = typed_view(&sample());
        assert_eq!(view.text, "hello !");
        assert_eq!(view.spans.len(), 2);
        // The typed text is seven units long, so offset seven is its end,
        // which is the end of the value too.
        assert_eq!(view.value_offset(0), 0);
        assert_eq!(view.value_offset(6), 6);
        assert_eq!(view.value_offset(7), 8);
        // Value offset six is the token, which holds no typed text.
        assert_eq!(view.typed_offset(6), 6);
        assert_eq!(view.typed_offset(7), 6);
        assert_eq!(view.typed_offset(8), 7);
    }

    #[test]
    fn token_lookup_by_id() {
        let value = sample();
        assert_eq!(
            token_by_id(&value, "t1").map(|t| t.value.as_str()),
            Some("decision")
        );
        assert!(token_by_id(&value, "missing").is_none());
    }

    #[test]
    fn token_lookup_finds_a_token_after_the_first() {
        let mut value = sample();
        value.push(Segment::Token(Token::new(
            "t2", "concept", "eraser", "Eraser",
        )));
        assert_eq!(
            token_by_id(&value, "t2").map(|t| t.value.as_str()),
            Some("eraser")
        );
    }

    #[test]
    fn a_range_starting_after_a_token_maps_past_the_token() {
        // "x " is two units, the token one, so "decision" starts at three.
        let value = vec![
            Segment::Text("x ".to_string()),
            Segment::Token(Token::new("t1", "concept", "opaque", "opaque")),
            Segment::Text("decision".to_string()),
        ];
        let view = typed_view(&value);
        assert_eq!(view.text, "x decision");
        assert_eq!(
            view.value_range(Utf16Range::new(2, 10)),
            Utf16Range::new(3, 11)
        );
        // A range ending at the boundary stays before the token.
        assert_eq!(
            view.value_range(Utf16Range::new(0, 2)),
            Utf16Range::new(0, 2)
        );
        // An empty range keeps the caret mapping.
        assert_eq!(
            view.value_range(Utf16Range::new(2, 2)),
            Utf16Range::new(2, 2)
        );
    }
}
