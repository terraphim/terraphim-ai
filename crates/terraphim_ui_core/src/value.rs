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
///
/// The serde form is the issue #3630 contract `{type, value, label, data}`
/// plus the session id: `{"id", "type", "value", "label", "data"}`. The
/// fields `type`, `value` and `label` are required and an unknown field is
/// an error, so a misspelt or renamed field (for example `kind`) is
/// rejected rather than read as an empty string. Only `id` (a decoded wire
/// form carries none) and `data` (no payload) may be absent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Token {
    /// The token's identifier, unique within one value. Empty for a token
    /// decoded from the wire form.
    #[serde(default)]
    pub id: String,
    /// What the token stands for, for example `concept`. Serialised as
    /// `type`, which Rust reserves as a keyword.
    #[serde(rename = "type")]
    pub token_type: String,
    /// The concept value the token carries.
    pub value: String,
    /// The text shown for the token.
    pub label: String,
    /// Free-form payload, for example the concept id and its display name.
    #[serde(default)]
    pub data: serde_json::Value,
}

impl Token {
    /// A token with the given identity and no payload.
    pub fn new(
        id: impl Into<String>,
        token_type: impl Into<String>,
        value: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            token_type: token_type.into(),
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
///
/// The fields are private so that the spans always come from
/// [`typed_view`]: they are in order, contiguous in typed coordinates from
/// zero, and each maps a text segment onto its place in the value. Every
/// mapping below relies on that, which is what makes it total.
pub struct TypedView {
    text: String,
    spans: Vec<TypedSpan>,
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
    /// The typed text: the text segments of the value, joined.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// One span per text segment, in order, empty text segments included.
    pub fn spans(&self) -> &[TypedSpan] {
        &self.spans
    }

    /// The length of the typed text, in UTF-16 units.
    pub fn typed_len(&self) -> usize {
        self.spans.last().map_or(0, |span| span.typed.end)
    }

    /// The value offset of a typed-text offset.
    ///
    /// The result is the first value offset, at or inside a text segment,
    /// that has `typed_offset` units of typed text before it. So an offset at
    /// the end of a span maps to the end of that span, and a caret between
    /// two spans keeps its place before any token that separates them. An
    /// offset past the typed text maps to the end of the value's typed part;
    /// a value without text segments maps every offset to zero.
    pub fn value_offset(&self, typed_offset: usize) -> usize {
        for span in &self.spans {
            if typed_offset <= span.typed.end {
                // The spans are contiguous from zero, so a span reached here
                // starts at or before the offset.
                return span.value.start + (typed_offset - span.typed.start);
            }
        }
        self.spans.last().map_or(0, |span| span.value.end)
    }

    /// The typed-text offset of a value offset.
    ///
    /// The result is the number of typed units before `value_offset`. A
    /// value offset inside a token, a leading token included, therefore maps
    /// to the end of the typed text before that token, because a token holds
    /// no typed text. An offset past the value maps to the end of the typed
    /// text.
    pub fn typed_offset(&self, value_offset: usize) -> usize {
        for span in &self.spans {
            if value_offset < span.value.start {
                // The offset lies in the tokens before this span.
                return span.typed.start;
            }
            if value_offset <= span.value.end {
                return span.typed.start + (value_offset - span.value.start);
            }
        }
        self.typed_len()
    }

    /// The value range of a typed-text range.
    ///
    /// Returns `None` when the range is inverted or reaches past the typed
    /// text.
    ///
    /// Where two spans meet, one typed offset stands for two value offsets:
    /// the end of the span before a token and the start of the span after
    /// it. A non-empty range covers text, so its start belongs to the span
    /// that holds its first unit and its end to the span that holds its last
    /// unit. An empty range is a caret and maps as [`Self::value_offset`]
    /// does.
    pub fn value_range(&self, typed: Utf16Range) -> Option<Utf16Range> {
        if typed.start > typed.end || typed.end > self.typed_len() {
            return None;
        }
        if typed.is_empty() {
            return Some(Utf16Range::empty(self.value_offset(typed.start)));
        }
        // The first span that ends after the start holds the first unit; the
        // spans are contiguous from zero, so it starts at or before it.
        let span = self
            .spans
            .iter()
            .find(|span| typed.start < span.typed.end)?;
        let start = span.value.start + (typed.start - span.typed.start);
        Some(Utf16Range::new(start, self.value_offset(typed.end)))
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
        assert_eq!(view.text(), "hello !");
        assert_eq!(view.spans().len(), 2);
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
        assert_eq!(view.text(), "x decision");
        assert_eq!(
            view.value_range(Utf16Range::new(2, 10)),
            Some(Utf16Range::new(3, 11))
        );
        // A range ending at the boundary stays before the token.
        assert_eq!(
            view.value_range(Utf16Range::new(0, 2)),
            Some(Utf16Range::new(0, 2))
        );
        // An empty range keeps the caret mapping.
        assert_eq!(
            view.value_range(Utf16Range::new(2, 2)),
            Some(Utf16Range::new(2, 2))
        );
        // An inverted range, or one past the typed text, has no value range.
        assert_eq!(view.value_range(Utf16Range::new(3, 2)), None);
        assert_eq!(view.value_range(Utf16Range::new(9, 11)), None);
    }

    #[test]
    fn an_offset_inside_a_leading_token_maps_to_typed_offset_zero() {
        // The round-4 probe: value offset zero is inside the leading token,
        // and the typed text before that token is empty.
        let value = vec![
            Segment::Token(Token::new("t1", "concept", "one", "one")),
            Segment::Text("x".to_string()),
        ];
        let view = typed_view(&value);
        assert_eq!(view.typed_offset(0), 0);
        assert_eq!(view.typed_offset(1), 0);
        assert_eq!(view.typed_offset(2), 1);
        assert_eq!(view.typed_offset(3), 1);
    }

    #[test]
    fn offsets_inside_adjacent_leading_tokens_map_to_typed_offset_zero() {
        let value = vec![
            Segment::Token(Token::new("t1", "concept", "one", "one")),
            Segment::Token(Token::new("t2", "concept", "two", "two")),
            Segment::Text(String::new()),
            Segment::Token(Token::new("t3", "concept", "three", "three")),
            Segment::Text("ab".to_string()),
        ];
        let view = typed_view(&value);
        assert_eq!(view.typed_len(), 2);
        // The tokens sit at value offsets zero, one and two, the empty text
        // at two, and "ab" from three to five. Value offsets zero to three
        // hold no typed text before them.
        for offset in 0..=3 {
            assert_eq!(view.typed_offset(offset), 0, "value offset {offset}");
        }
        assert_eq!(view.typed_offset(4), 1);
        assert_eq!(view.typed_offset(5), 2);
        // Typed offset zero stays at the empty text segment, before the
        // third token.
        assert_eq!(view.value_offset(0), 2);
        assert_eq!(view.value_offset(1), 4);
        assert_eq!(view.value_offset(2), 5);
    }

    #[test]
    fn a_token_in_the_issue_schema_deserialises_with_its_type() {
        let json = r#"{"type": "concept", "value": "decision", "label": "Decision", "data": {"concept_id": 7}}"#;
        let token: Token = serde_json::from_str(json).unwrap();
        assert_eq!(token.token_type, "concept");
        assert_eq!(token.value, "decision");
        assert_eq!(token.label, "Decision");
        assert_eq!(token.data, serde_json::json!({"concept_id": 7}));
        assert_eq!(token.id, "");
    }

    #[test]
    fn a_token_serialises_its_type_as_type_and_never_as_kind() {
        let token = Token::new("t1", "concept", "decision", "Decision");
        let json = serde_json::to_value(&token).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "id": "t1",
                "type": "concept",
                "value": "decision",
                "label": "Decision",
                "data": null,
            })
        );
        assert!(json.get("kind").is_none());
        let read: Token = serde_json::from_value(json).unwrap();
        assert_eq!(read, token);
    }

    #[test]
    fn a_token_with_kind_instead_of_type_is_rejected() {
        let json = r#"{"kind": "concept", "value": "decision", "label": "Decision"}"#;
        let error = serde_json::from_str::<Token>(json).unwrap_err().to_string();
        assert!(error.contains("kind"), "{error}");
    }

    #[test]
    fn a_token_without_its_type_value_or_label_is_rejected() {
        for missing in ["type", "value", "label"] {
            let mut json = serde_json::json!({
                "type": "concept",
                "value": "decision",
                "label": "Decision",
            });
            json.as_object_mut().unwrap().remove(missing);
            let error = serde_json::from_value::<Token>(json)
                .unwrap_err()
                .to_string();
            assert!(error.contains(missing), "{missing}: {error}");
        }
    }

    #[test]
    fn a_value_with_a_token_round_trips_through_serde() {
        let value: Value = vec![
            Segment::Text("ask about ".to_string()),
            Segment::Token(Token::new("t1", "concept", "decision", "Decision")),
        ];
        let json = serde_json::to_string(&value).unwrap();
        assert!(json.contains(r#""type":"concept""#), "{json}");
        assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), value);
    }
}
