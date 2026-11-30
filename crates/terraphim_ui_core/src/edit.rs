//! Edit operations over a [`Value`].
//!
//! Every operation returns the new value and a [`Change`] record that says
//! what happened, so a host can undo the operation, mirror it to a peer or
//! record it in a transcript.

use serde::{Deserialize, Serialize};

use crate::offset::{Utf16Range, utf16_len};
use crate::value::{Segment, Token, Value, segment_ranges, utf16_len_of};

/// A problem with an edit.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EditError {
    /// The range starts after it ends.
    #[error("the range {0:?} starts after it ends")]
    Inverted(Utf16Range),
    /// The range reaches past the end of the value.
    #[error("the range {range:?} is outside the value, which is {len} UTF-16 units long")]
    OutOfBounds {
        /// The offending range.
        range: Utf16Range,
        /// The length of the value.
        len: usize,
    },
    /// The range does not fall on a character boundary.
    #[error("the range {0:?} does not fall on a character boundary")]
    NotOnBoundary(Utf16Range),
    /// The value holds no token with that id.
    #[error("the value holds no token with id {0:?}")]
    UnknownToken(String),
}

/// What an edit did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Change {
    /// Text was inserted. The range is where the text sits in the new value.
    Insert {
        /// The range of the inserted text in the new value.
        range: Utf16Range,
        /// The inserted text.
        text: String,
    },
    /// Content was removed. The range is where it was in the old value.
    Remove {
        /// The range that was removed.
        range: Utf16Range,
    },
    /// A token was pinned over a range. The range is where the token sits in
    /// the new value.
    Pin {
        /// The range of the token in the new value.
        range: Utf16Range,
        /// The id of the pinned token.
        token_id: String,
    },
    /// A token's fields changed.
    UpdateToken {
        /// The id of the token.
        token_id: String,
        /// The token's kind.
        kind: String,
        /// The token's value.
        value: String,
        /// The token's label.
        label: String,
    },
    /// A token became plain text again. The range is where the text sits in
    /// the new value.
    RevertToken {
        /// The id of the token.
        token_id: String,
        /// The range of the text in the new value.
        range: Utf16Range,
        /// The text the token became.
        text: String,
    },
}

/// The result of an edit.
#[derive(Debug, Clone, PartialEq)]
pub struct EditOutcome {
    /// The value after the edit.
    pub value: Value,
    /// What the edit did.
    pub change: Change,
}

/// The fields of a token that an edit may change.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TokenUpdate {
    /// A new kind, when set.
    pub kind: Option<String>,
    /// A new value, when set.
    pub value: Option<String>,
    /// A new label, when set.
    pub label: Option<String>,
    /// A new payload, when set.
    pub data: Option<serde_json::Value>,
}

/// Insert `text` over `range`, replacing whatever the range covered.
///
/// An empty range is a pure insertion at that point.
pub fn insert(value: &Value, range: Utf16Range, text: &str) -> Result<EditOutcome, EditError> {
    let new_value = replace_range(value, range, &[Segment::Text(text.to_string())])?;
    Ok(EditOutcome {
        value: new_value,
        change: Change::Insert {
            range: Utf16Range::new(range.start, range.start + utf16_len(text)),
            text: text.to_string(),
        },
    })
}

/// Remove everything `range` covers.
pub fn remove(value: &Value, range: Utf16Range) -> Result<EditOutcome, EditError> {
    let new_value = replace_range(value, range, &[])?;
    Ok(EditOutcome {
        value: new_value,
        change: Change::Remove { range },
    })
}

/// Replace everything `range` covers with a pinned token.
pub fn pin(value: &Value, range: Utf16Range, token: Token) -> Result<EditOutcome, EditError> {
    let token_id = token.id.clone();
    let new_value = replace_range(value, range, &[Segment::Token(token)])?;
    Ok(EditOutcome {
        value: new_value,
        change: Change::Pin {
            range: Utf16Range::new(range.start, range.start + 1),
            token_id,
        },
    })
}

/// Change the fields of the token with the given id.
pub fn update_token(
    value: &Value,
    id: &str,
    update: &TokenUpdate,
) -> Result<EditOutcome, EditError> {
    let mut segments = value.clone();
    let token = segments
        .iter_mut()
        .find_map(|segment| match segment {
            Segment::Token(token) if token.id == id => Some(token),
            _ => None,
        })
        .ok_or_else(|| EditError::UnknownToken(id.to_string()))?;
    if let Some(kind) = &update.kind {
        token.kind = kind.clone();
    }
    if let Some(new_value) = &update.value {
        token.value = new_value.clone();
    }
    if let Some(label) = &update.label {
        token.label = label.clone();
    }
    if let Some(data) = &update.data {
        token.data = data.clone();
    }
    // The change describes the token that was updated, read while it is
    // still borrowed, so it cannot pick up another token's fields.
    let change = Change::UpdateToken {
        token_id: token.id.clone(),
        kind: token.kind.clone(),
        value: token.value.clone(),
        label: token.label.clone(),
    };
    Ok(EditOutcome {
        value: segments,
        change,
    })
}

/// Turn the token with the given id back into its label as plain text.
pub fn revert_token(value: &Value, id: &str) -> Result<EditOutcome, EditError> {
    let ranges = segment_ranges(value);
    let mut segments: Vec<Segment> = Vec::with_capacity(value.len());
    let mut reverted = None;
    for (segment, range) in value.iter().zip(ranges.iter()) {
        match segment {
            Segment::Token(token) if token.id == id => {
                reverted = Some((token.label.clone(), *range));
                segments.push(Segment::Text(token.label.clone()));
            }
            other => segments.push(other.clone()),
        }
    }
    let Some((text, range)) = reverted else {
        return Err(EditError::UnknownToken(id.to_string()));
    };
    let segments = merge_text(segments);
    let new_range = Utf16Range::new(range.start, range.start + utf16_len(&text));
    Ok(EditOutcome {
        value: segments,
        change: Change::RevertToken {
            token_id: id.to_string(),
            range: new_range,
            text,
        },
    })
}

/// Replace the content of `range` with `replacement`, keeping the rest.
///
/// The range boundaries are moved onto segment boundaries first, so a range
/// may start or end inside a text segment.
fn replace_range(
    value: &Value,
    range: Utf16Range,
    replacement: &[Segment],
) -> Result<Value, EditError> {
    if range.start > range.end {
        return Err(EditError::Inverted(range));
    }
    let len = utf16_len_of(value);
    if range.end > len {
        return Err(EditError::OutOfBounds { range, len });
    }
    let split = split_at(value, range.start)?;
    let split = split_at(&split, range.end)?;
    let ranges = segment_ranges(&split);
    // Segments that end at or before the start of the range stay in front of
    // the replacement.
    let before = ranges.iter().filter(|r| r.end <= range.start).count();
    let mut kept: Vec<Segment> = Vec::with_capacity(split.len());
    for (segment, segment_range) in split.into_iter().zip(ranges.iter()) {
        let inside = segment_range.start >= range.start && segment_range.end <= range.end;
        if !inside {
            kept.push(segment);
        }
    }
    let mut output: Vec<Segment> = Vec::with_capacity(kept.len() + replacement.len());
    output.extend_from_slice(&kept[..before]);
    output.extend_from_slice(replacement);
    output.extend_from_slice(&kept[before..]);
    Ok(merge_text(output))
}

/// Split the value so that `offset` falls on a segment boundary.
fn split_at(value: &Value, offset: usize) -> Result<Vec<Segment>, EditError> {
    let mut segments = Vec::with_capacity(value.len());
    let mut at = 0;
    for segment in value {
        let len = segment.utf16_len();
        let end = at + len;
        if offset > at && offset < end {
            match segment {
                Segment::Text(text) => {
                    let (left, right) = split_text(text, offset - at, at)?;
                    segments.push(Segment::Text(left));
                    segments.push(Segment::Text(right));
                }
                Segment::Token(_) => {
                    return Err(EditError::NotOnBoundary(Utf16Range::new(at, end)));
                }
            }
        } else {
            segments.push(segment.clone());
        }
        at = end;
    }
    Ok(segments)
}

/// Split text at a UTF-16 offset, which must fall on a character boundary.
///
/// `base` is the offset of the text inside the value, so that an error names
/// the range the caller gave.
fn split_text(text: &str, offset: usize, base: usize) -> Result<(String, String), EditError> {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units == offset {
            return Ok((text[..byte].to_string(), text[byte..].to_string()));
        }
        units += ch.len_utf16();
        if units > offset {
            return Err(EditError::NotOnBoundary(Utf16Range::new(
                base,
                base + offset,
            )));
        }
    }
    if units == offset {
        return Ok((text.to_string(), String::new()));
    }
    Err(EditError::NotOnBoundary(Utf16Range::new(
        base,
        base + offset,
    )))
}

/// Join neighbouring text segments.
fn merge_text(segments: Vec<Segment>) -> Vec<Segment> {
    let mut merged: Vec<Segment> = Vec::with_capacity(segments.len());
    for segment in segments {
        match (merged.last_mut(), &segment) {
            (Some(Segment::Text(previous)), Segment::Text(text)) => {
                previous.push_str(text);
            }
            _ if matches!(&segment, Segment::Text(text) if text.is_empty()) => {}
            _ => merged.push(segment),
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value() -> Value {
        vec![
            Segment::Text("hello ".to_string()),
            Segment::Token(Token::new("t1", "concept", "decision", "Decision")),
            Segment::Text(" world".to_string()),
        ]
    }

    #[test]
    fn insert_replaces_the_range() {
        let outcome = insert(&value(), Utf16Range::new(0, 6), "goodbye").unwrap();
        assert_eq!(
            outcome.value,
            vec![
                Segment::Text("goodbye".to_string()),
                Segment::Token(Token::new("t1", "concept", "decision", "Decision")),
                Segment::Text(" world".to_string()),
            ]
        );
        assert_eq!(
            outcome.change,
            Change::Insert {
                range: Utf16Range::new(0, 7),
                text: "goodbye".to_string()
            }
        );
    }

    #[test]
    fn insert_at_an_empty_range_keeps_the_rest() {
        let outcome = insert(&value(), Utf16Range::new(6, 6), "!").unwrap();
        assert_eq!(
            outcome.value,
            vec![
                Segment::Text("hello !".to_string()),
                Segment::Token(Token::new("t1", "concept", "decision", "Decision")),
                Segment::Text(" world".to_string()),
            ]
        );
    }

    #[test]
    fn remove_drops_the_token() {
        let outcome = remove(&value(), Utf16Range::new(6, 7)).unwrap();
        assert_eq!(
            outcome.value,
            vec![Segment::Text("hello  world".to_string())]
        );
        assert_eq!(
            outcome.change,
            Change::Remove {
                range: Utf16Range::new(6, 7)
            }
        );
    }

    #[test]
    fn pin_replaces_the_range_with_a_token() {
        let outcome = pin(
            &value(),
            Utf16Range::new(0, 6),
            Token::new("t2", "concept", "greeting", "Hello"),
        )
        .unwrap();
        assert_eq!(
            outcome.value,
            vec![
                Segment::Token(Token::new("t2", "concept", "greeting", "Hello")),
                Segment::Token(Token::new("t1", "concept", "decision", "Decision")),
                Segment::Text(" world".to_string()),
            ]
        );
        assert_eq!(
            outcome.change,
            Change::Pin {
                range: Utf16Range::new(0, 1),
                token_id: "t2".to_string()
            }
        );
    }

    #[test]
    fn revert_turns_a_token_into_its_label() {
        let outcome = revert_token(&value(), "t1").unwrap();
        assert_eq!(
            outcome.value,
            vec![Segment::Text("hello Decision world".to_string())]
        );
        match outcome.change {
            Change::RevertToken { range, text, .. } => {
                assert_eq!(range, Utf16Range::new(6, 14));
                assert_eq!(text, "Decision");
            }
            other => panic!("unexpected change: {other:?}"),
        }
    }

    #[test]
    fn update_changes_a_token() {
        let update = TokenUpdate {
            label: Some("Choice".to_string()),
            ..TokenUpdate::default()
        };
        let outcome = update_token(&value(), "t1", &update).unwrap();
        match &outcome.change {
            Change::UpdateToken { label, .. } => assert_eq!(label, "Choice"),
            other => panic!("unexpected change: {other:?}"),
        }
        assert_eq!(
            outcome.value[1].token().map(|t| t.label.as_str()),
            Some("Choice")
        );
    }

    #[test]
    fn update_records_the_fields_of_the_token_it_changed() {
        let value = vec![
            Segment::Token(Token::new("first", "kind-1", "value-1", "label-1")),
            Segment::Text(" and ".to_string()),
            Segment::Token(Token::new("second", "kind-2", "value-2", "label-2")),
        ];
        let update = TokenUpdate {
            label: Some("updated-2".to_string()),
            ..TokenUpdate::default()
        };
        let outcome = update_token(&value, "second", &update).unwrap();
        assert_eq!(
            outcome.change,
            Change::UpdateToken {
                token_id: "second".to_string(),
                kind: "kind-2".to_string(),
                value: "value-2".to_string(),
                label: "updated-2".to_string(),
            }
        );
        assert_eq!(outcome.value[0], value[0]);
    }

    #[test]
    fn unknown_tokens_are_reported() {
        assert_eq!(
            revert_token(&value(), "missing").unwrap_err(),
            EditError::UnknownToken("missing".to_string())
        );
    }

    #[test]
    fn ranges_outside_the_value_are_reported() {
        assert!(matches!(
            insert(&value(), Utf16Range::new(0, 99), "x").unwrap_err(),
            EditError::OutOfBounds { .. }
        ));
        assert!(matches!(
            insert(&value(), Utf16Range::new(5, 1), "x").unwrap_err(),
            EditError::Inverted(_)
        ));
    }

    #[test]
    fn splitting_inside_a_surrogate_pair_is_reported() {
        let value = vec![Segment::Text("a😀b".to_string())];
        assert!(matches!(
            insert(&value, Utf16Range::new(2, 2), "x").unwrap_err(),
            EditError::NotOnBoundary(_)
        ));
    }
}
