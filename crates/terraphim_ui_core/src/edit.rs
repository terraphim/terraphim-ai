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
    /// More than one token would carry that id.
    #[error("more than one token carries id {0:?}")]
    DuplicateTokenId(String),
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
///
/// The token's id must not be carried by any token left outside the range,
/// because an id names exactly one token of a value. The empty id is exempt:
/// tokens decoded from the wire form carry it, and it names no token.
pub fn pin(value: &Value, range: Utf16Range, token: Token) -> Result<EditOutcome, EditError> {
    let token_id = token.id.clone();
    let new_value = replace_range(value, range, &[Segment::Token(token)])?;
    // A token the range covered is gone, so its id may be reused; any other
    // token with the same id would make the id ambiguous. The empty id claims
    // no identity: it is what the wire form decodes to.
    if !token_id.is_empty() && tokens_with_id(&new_value, &token_id) > 1 {
        return Err(EditError::DuplicateTokenId(token_id));
    }
    Ok(EditOutcome {
        value: new_value,
        change: Change::Pin {
            range: Utf16Range::new(range.start, range.start + 1),
            token_id,
        },
    })
}

/// Change the fields of the token with the given id.
///
/// The id must name exactly one token; an id carried by more than one token
/// is reported rather than resolved by position.
pub fn update_token(
    value: &Value,
    id: &str,
    update: &TokenUpdate,
) -> Result<EditOutcome, EditError> {
    let (index, _) = locate_token(value, id)?;
    let mut segments = value.clone();
    let Segment::Token(token) = &mut segments[index] else {
        unreachable!("locate_token returns the index of a token");
    };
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
///
/// The id must name exactly one token, as for [`update_token`].
pub fn revert_token(value: &Value, id: &str) -> Result<EditOutcome, EditError> {
    let (index, range) = locate_token(value, id)?;
    let mut segments = value.clone();
    let text = match &segments[index] {
        Segment::Token(token) => token.label.clone(),
        Segment::Text(_) => unreachable!("locate_token returns the index of a token"),
    };
    segments[index] = Segment::Text(text.clone());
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

/// The index and the range of the one token with the given id.
///
/// An id that no token carries, or that more than one token carries, is an
/// error: an edit by id must not pick a token by position.
pub(crate) fn locate_token(value: &Value, id: &str) -> Result<(usize, Utf16Range), EditError> {
    let mut found = None;
    for (index, (segment, range)) in value.iter().zip(segment_ranges(value)).enumerate() {
        if segment.token().is_some_and(|token| token.id == id) {
            if found.is_some() {
                return Err(EditError::DuplicateTokenId(id.to_string()));
            }
            found = Some((index, range));
        }
    }
    found.ok_or_else(|| EditError::UnknownToken(id.to_string()))
}

/// How many tokens of `value` carry the given id.
fn tokens_with_id(value: &Value, id: &str) -> usize {
    value
        .iter()
        .filter_map(Segment::token)
        .filter(|token| token.id == id)
        .count()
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
    // Each segment is either inside the range and dropped, or kept in front
    // of the replacement or behind it. The three cases are decided together:
    // an empty text segment at the start of the range is both inside it and
    // ends at its start, and counting it twice would misplace the
    // replacement.
    let mut head: Vec<Segment> = Vec::with_capacity(split.len() + replacement.len());
    let mut tail: Vec<Segment> = Vec::new();
    for (segment, segment_range) in split.into_iter().zip(ranges) {
        let inside = segment_range.start >= range.start && segment_range.end <= range.end;
        if inside {
            continue;
        }
        if segment_range.end <= range.start {
            head.push(segment);
        } else {
            tail.push(segment);
        }
    }
    head.extend_from_slice(replacement);
    head.extend(tail);
    Ok(merge_text(head))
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
    fn pin_rejects_an_id_already_in_the_value() {
        let outcome = pin(
            &value(),
            Utf16Range::new(0, 5),
            Token::new("t1", "concept", "greeting", "Hello"),
        );
        assert_eq!(
            outcome.unwrap_err(),
            EditError::DuplicateTokenId("t1".to_string())
        );
    }

    #[test]
    fn pin_may_reuse_the_id_of_a_token_it_replaces() {
        let outcome = pin(
            &value(),
            Utf16Range::new(6, 7),
            Token::new("t1", "concept", "choice", "Choice"),
        )
        .unwrap();
        assert_eq!(
            outcome.value[1],
            Segment::Token(Token::new("t1", "concept", "choice", "Choice"))
        );
    }

    #[test]
    fn pin_accepts_the_empty_id_of_decoded_tokens() {
        let value = vec![
            Segment::Token(Token::new("", "concept", "first", "First")),
            Segment::Text(" and more".to_string()),
        ];
        let outcome = pin(
            &value,
            Utf16Range::new(6, 10),
            Token::new("", "concept", "more", "more"),
        )
        .unwrap();
        assert_eq!(outcome.value.len(), 3);
    }

    #[test]
    fn an_ambiguous_id_is_reported() {
        let value = vec![
            Segment::Token(Token::new("t1", "concept", "first", "First")),
            Segment::Text(" ".to_string()),
            Segment::Token(Token::new("t1", "concept", "second", "Second")),
        ];
        let duplicate = EditError::DuplicateTokenId("t1".to_string());
        assert_eq!(revert_token(&value, "t1").unwrap_err(), duplicate);
        assert_eq!(
            update_token(&value, "t1", &TokenUpdate::default()).unwrap_err(),
            duplicate
        );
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
    fn an_insert_into_a_lone_empty_text_segment_does_not_panic() {
        // Found by the totality properties: the empty segment at the start
        // of the range was counted as kept and as dropped.
        let value = vec![Segment::Text(String::new())];
        let outcome = insert(&value, Utf16Range::new(0, 0), "x").unwrap();
        assert_eq!(outcome.value, vec![Segment::Text("x".to_string())]);
        let outcome = remove(&value, Utf16Range::new(0, 0)).unwrap();
        assert_eq!(outcome.value, Vec::<Segment>::new());
    }

    #[test]
    fn a_pin_after_an_empty_text_segment_stays_at_its_range() {
        // Found by the totality properties: the token was placed after the
        // rest of the text instead of over the range it replaces.
        let value = vec![
            Segment::Text(String::new()),
            Segment::Text("8d\u{1F600}".to_string()),
        ];
        let token = Token::new("p", "concept", "8d", "8d");
        let outcome = pin(&value, Utf16Range::new(0, 2), token.clone()).unwrap();
        assert_eq!(
            outcome.value,
            vec![
                Segment::Token(token),
                Segment::Text("\u{1F600}".to_string()),
            ]
        );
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
