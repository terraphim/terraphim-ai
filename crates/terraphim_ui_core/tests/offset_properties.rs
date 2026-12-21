//! Totality properties of every public function that takes or returns an
//! offset or a range.
//!
//! The values generated here include tokens at the start and at the end,
//! adjacent tokens, empty text segments, neighbouring text segments that were
//! never merged, astral characters, and terms of the real Engineering role
//! thesaurus of this repository, so detection and the auto-pin policy have
//! something to find. The model allows empty text segments (a [`Value`] is a
//! plain vector), so every function must accept them.
//!
//! Each property is checked against an independent model of the value: the
//! sequence of its UTF-16 units, where a token is one unit of its own. Every
//! function is called at every offset from zero to past the end of the value,
//! and must neither panic nor leave the value's bounds.
//!
//! Each property runs 2048 cases. The seed is proptest's default: a fresh
//! random seed per run, fixed with `PROPTEST_RNG_SEED`; a failing case is
//! saved under `proptest-regressions/` and replayed first on the next run.

use std::sync::OnceLock;

use proptest::prelude::*;
use terraphim_lsp_core::KgEngine;
use terraphim_ui_core::edit::{self, Change, EditError};
use terraphim_ui_core::pin::{AutoPinPolicy, PinAction, PinInput};
use terraphim_ui_core::{
    Segment, Token, Utf16Range, Value, detect, hits, segment_ranges, typed_view, utf16_len,
    utf16_len_of, utf16_to_byte,
};

const CASES: u32 = 2048;

const THESAURUS_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../terraphim_server/fixtures/thesaurus_Default.json"
);

fn thesaurus_json() -> &'static str {
    static JSON: OnceLock<String> = OnceLock::new();
    JSON.get_or_init(|| {
        std::fs::read_to_string(THESAURUS_PATH)
            .expect("the role thesaurus of this repository must be readable")
    })
}

fn engine() -> &'static KgEngine {
    static ENGINE: OnceLock<KgEngine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        KgEngine::from_json(thesaurus_json()).expect("the role thesaurus must compile")
    })
}

/// The shorter terms of the real thesaurus, so a value stays small enough to
/// be checked at every offset.
fn terms() -> &'static Vec<String> {
    static TERMS: OnceLock<Vec<String>> = OnceLock::new();
    TERMS.get_or_init(|| {
        let json: serde_json::Value =
            serde_json::from_str(thesaurus_json()).expect("the thesaurus must be valid JSON");
        let data = json["data"].as_object().expect("the thesaurus has data");
        let mut terms: Vec<String> = data
            .keys()
            .filter(|term| utf16_len(term) <= 16)
            .cloned()
            .collect();
        terms.sort();
        assert!(terms.len() > 100, "the thesaurus must hold short terms");
        terms
    })
}

/// One piece of typed text: a thesaurus term, a delimiter, a letter, or an
/// astral character that spans two UTF-16 units.
fn piece() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => proptest::sample::select(terms().clone()),
        1 => Just(" ".to_string()),
        1 => Just(", ".to_string()),
        1 => Just("a".to_string()),
        1 => Just("\u{e9}".to_string()),
        1 => Just("\u{1F600}".to_string()),
        1 => Just("\u{1D400}x".to_string()),
    ]
}

/// A text segment of zero to three pieces; zero pieces is the empty text.
fn text_segment() -> impl Strategy<Value = Segment> {
    proptest::collection::vec(piece(), 0..4).prop_map(|pieces| Segment::Text(pieces.concat()))
}

/// A token whose label may be empty, plain or astral.
fn token_segment() -> impl Strategy<Value = Segment> {
    prop_oneof![
        Just(String::new()),
        Just("label".to_string()),
        Just("\u{1F600}".to_string()),
    ]
    .prop_map(|label| Segment::Token(Token::new("", "concept", "value", label)))
}

/// A value of up to eight segments in any order. Tokens get unique ids, as
/// edits by id require.
fn value() -> impl Strategy<Value = Value> {
    proptest::collection::vec(prop_oneof![text_segment(), token_segment()], 0..8).prop_map(
        |mut segments| {
            let mut next = 0;
            for segment in &mut segments {
                if let Segment::Token(token) = segment {
                    token.id = format!("t{next}");
                    next += 1;
                }
            }
            segments
        },
    )
}

/// One unit of the value model: a UTF-16 code unit of text, or a token.
#[derive(Debug, Clone, PartialEq)]
enum Unit {
    Text(u16),
    Token(Token),
}

/// The value as a sequence of units, which is the independent model every
/// property is checked against.
fn units(value: &Value) -> Vec<Unit> {
    let mut out = Vec::new();
    for segment in value {
        match segment {
            Segment::Text(text) => out.extend(text.encode_utf16().map(Unit::Text)),
            Segment::Token(token) => out.push(Unit::Token(token.clone())),
        }
    }
    out
}

fn text_units(text: &str) -> Vec<Unit> {
    text.encode_utf16().map(Unit::Text).collect()
}

/// The typed text units of a slice of the model: its tokens left out.
fn typed_units(units: &[Unit]) -> Vec<u16> {
    units
        .iter()
        .filter_map(|unit| match unit {
            Unit::Text(code) => Some(*code),
            Unit::Token(_) => None,
        })
        .collect()
}

/// Whether `offset` falls between the two halves of a surrogate pair.
fn splits_a_pair(units: &[Unit], offset: usize) -> bool {
    offset > 0
        && offset < units.len()
        && matches!(units[offset - 1], Unit::Text(code) if (0xD800..0xDC00).contains(&code))
        && matches!(units[offset], Unit::Text(code) if (0xDC00..0xE000).contains(&code))
}

/// The ranges of the text segments of `value`, empty ones included.
fn text_ranges(value: &Value) -> Vec<Utf16Range> {
    value
        .iter()
        .zip(segment_ranges(value))
        .filter(|(segment, _)| segment.text().is_some())
        .map(|(_, range)| range)
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Segment ranges tile the value: they start at zero, meet end to start,
    /// each is as long as its segment, and the last ends at the value's
    /// length.
    #[test]
    fn segment_ranges_tile_the_value(value in value()) {
        let ranges = segment_ranges(&value);
        prop_assert_eq!(ranges.len(), value.len());
        let mut at = 0;
        for (segment, range) in value.iter().zip(&ranges) {
            prop_assert_eq!(range.start, at);
            prop_assert_eq!(range.len(), segment.utf16_len());
            at = range.end;
        }
        prop_assert_eq!(at, utf16_len_of(&value));
        prop_assert_eq!(at, units(&value).len());
    }

    /// `utf16_to_byte` answers for every offset, past the end included: it
    /// gives a character boundary with exactly `offset` units before it, or
    /// `None` past the end and between the halves of a surrogate pair.
    #[test]
    fn utf16_to_byte_is_total(value in value()) {
        for text in value.iter().filter_map(Segment::text) {
            let model = text_units(text);
            let len = model.len();
            for offset in 0..=len + 2 {
                let byte = utf16_to_byte(text, offset);
                let expected_some = offset <= len && !splits_a_pair(&model, offset);
                prop_assert_eq!(byte.is_some(), expected_some, "offset {} of {:?}", offset, text);
                if let Some(byte) = byte {
                    prop_assert!(text.is_char_boundary(byte));
                    prop_assert_eq!(utf16_len(&text[..byte]), offset);
                }
            }
        }
    }

    /// `typed_offset` is the number of typed units before the value offset,
    /// clamped at the end of the value. So an offset inside a token, leading
    /// tokens included, maps to the end of the typed text before it.
    #[test]
    fn typed_offset_counts_the_typed_units_before_it(value in value()) {
        let view = typed_view(&value);
        let model = units(&value);
        prop_assert_eq!(view.typed_len(), utf16_len(view.text()));
        for offset in 0..=model.len() + 2 {
            let expected = typed_units(&model[..offset.min(model.len())]).len();
            prop_assert_eq!(view.typed_offset(offset), expected, "value offset {}", offset);
            prop_assert!(view.typed_offset(offset) <= view.typed_len());
        }
    }

    /// `value_offset` is the first value offset at or inside a text segment
    /// with that many typed units before it; past the typed text it clamps
    /// to the end of the last text segment, and a value without text maps
    /// every offset to zero. Round trip: `typed_offset(value_offset(t))` is
    /// `t` for every `t` up to the typed length.
    #[test]
    fn value_offset_is_the_first_text_position(value in value()) {
        let view = typed_view(&value);
        let len = utf16_len_of(&value);
        let texts = text_ranges(&value);
        let at_text = |offset: usize| texts.iter().any(|range| range.touches(offset));
        for typed in 0..=view.typed_len() + 2 {
            let offset = view.value_offset(typed);
            prop_assert!(offset <= len);
            if texts.is_empty() {
                prop_assert_eq!(offset, 0);
                continue;
            }
            let clamped = typed.min(view.typed_len());
            prop_assert_eq!(view.typed_offset(offset), clamped, "typed offset {}", typed);
            prop_assert!(at_text(offset));
            if typed > view.typed_len() {
                prop_assert_eq!(Some(offset), texts.last().map(|text| text.end));
                continue;
            }
            let first = (0..=len)
                .find(|&candidate| at_text(candidate) && view.typed_offset(candidate) == typed);
            prop_assert_eq!(Some(offset), first, "typed offset {}", typed);
        }
    }

    /// `value_range` answers for every typed range: `None` when inverted or
    /// past the typed text, otherwise a range inside the value. A caret maps
    /// as `value_offset` does; a non-empty range covers exactly the typed
    /// units it names, and starts and ends on text, never on a token.
    #[test]
    fn value_range_covers_exactly_the_typed_units(value in value()) {
        let view = typed_view(&value);
        let model = units(&value);
        let typed: Vec<u16> = view.text().encode_utf16().collect();
        let typed_len = view.typed_len();
        for start in 0..=typed_len + 1 {
            for end in start.saturating_sub(1)..=typed_len + 1 {
                let asked = Utf16Range::new(start, end);
                let mapped = view.value_range(asked);
                if start > end || end > typed_len {
                    prop_assert_eq!(mapped, None, "{:?}", asked);
                    continue;
                }
                let Some(mapped) = mapped else {
                    prop_assert!(false, "{:?} must map", asked);
                    continue;
                };
                prop_assert!(mapped.start <= mapped.end && mapped.end <= model.len());
                if asked.is_empty() {
                    prop_assert_eq!(mapped, Utf16Range::empty(view.value_offset(start)));
                    continue;
                }
                let covered = &model[mapped.start..mapped.end];
                prop_assert_eq!(typed_units(covered), typed[start..end].to_vec(), "{:?}", asked);
                prop_assert!(matches!(covered.first(), Some(Unit::Text(_))));
                prop_assert!(matches!(covered.last(), Some(Unit::Text(_))));
            }
        }
    }

    /// `Utf16Range`'s own methods never panic, inverted ranges included.
    #[test]
    fn range_methods_are_total(
        start in any::<usize>(),
        end in any::<usize>(),
        delta in any::<isize>(),
        probe in any::<usize>(),
    ) {
        let range = Utf16Range::new(start, end);
        prop_assert_eq!(range.len(), end.saturating_sub(start));
        prop_assert_eq!(range.is_empty(), start >= end);
        prop_assert_eq!(range.is_inverted(), start > end);
        prop_assert_eq!(range.contains(probe), start <= probe && probe < end);
        prop_assert_eq!(range.touches(probe), start <= probe && probe <= end);
        let shifted = range.shifted(delta);
        prop_assert_eq!(shifted.start, start.saturating_add_signed(delta));
        prop_assert_eq!(shifted.end, end.saturating_add_signed(delta));
    }

    /// Insert, remove and pin answer for every range with ends from zero to
    /// past the value, inverted ones included. They fail exactly when the
    /// range is inverted, reaches past the value, or splits a surrogate pair;
    /// otherwise the new value is the old one with the range replaced, and
    /// the change names where the replacement sits.
    #[test]
    fn edits_answer_at_every_range(value in value()) {
        let model = units(&value);
        let len = model.len();
        let inserted = "z\u{1F600}";
        let fresh = Token::new("fresh", "concept", "value", "fresh");
        for start in 0..=len + 1 {
            for end in start.saturating_sub(1)..=len + 1 {
                let range = Utf16Range::new(start, end);
                let expected_error = if start > end {
                    Some(EditError::Inverted(range))
                } else if end > len {
                    Some(EditError::OutOfBounds { range, len })
                } else if splits_a_pair(&model, start) || splits_a_pair(&model, end) {
                    Some(EditError::NotOnBoundary(Utf16Range::default()))
                } else {
                    None
                };
                let replaced = |middle: Vec<Unit>| {
                    let mut out = model[..start].to_vec();
                    out.extend(middle);
                    out.extend_from_slice(&model[end..]);
                    out
                };
                let outcomes = [
                    (
                        edit::insert(&value, range, inserted),
                        text_units(inserted),
                        Change::Insert {
                            range: Utf16Range::new(start, start + utf16_len(inserted)),
                            text: inserted.to_string(),
                        },
                    ),
                    (
                        edit::remove(&value, range),
                        Vec::new(),
                        Change::Remove { range },
                    ),
                    (
                        edit::pin(&value, range, fresh.clone()),
                        vec![Unit::Token(fresh.clone())],
                        Change::Pin {
                            range: Utf16Range::new(start, start + 1),
                            token_id: "fresh".to_string(),
                        },
                    ),
                ];
                for (outcome, middle, change) in outcomes {
                    match (outcome, &expected_error) {
                        (Ok(outcome), None) => {
                            prop_assert_eq!(units(&outcome.value), replaced(middle));
                            prop_assert_eq!(outcome.change, change);
                        }
                        (Err(EditError::NotOnBoundary(_)), Some(EditError::NotOnBoundary(_))) => {}
                        (Err(error), Some(expected)) => prop_assert_eq!(&error, expected),
                        (outcome, expected) => {
                            prop_assert!(false, "{:?}: got {:?}, expected {:?}", range, outcome, expected);
                        }
                    }
                }
            }
        }
    }

    /// Reverting and updating every token by id never panics; a revert puts
    /// the label's units where the token was and reports that range.
    #[test]
    fn token_edits_answer_for_every_token(value in value()) {
        let model = units(&value);
        for (index, unit) in model.iter().enumerate() {
            let Unit::Token(token) = unit else { continue };
            let reverted = edit::revert_token(&value, &token.id).expect("a unique id must revert");
            let label = text_units(&token.label);
            let mut expected = model[..index].to_vec();
            expected.extend(label.clone());
            expected.extend_from_slice(&model[index + 1..]);
            prop_assert_eq!(units(&reverted.value), expected);
            prop_assert_eq!(
                reverted.change,
                Change::RevertToken {
                    token_id: token.id.clone(),
                    range: Utf16Range::new(index, index + label.len()),
                    text: token.label.clone(),
                }
            );
            let update = edit::TokenUpdate {
                label: Some("updated".to_string()),
                ..edit::TokenUpdate::default()
            };
            let updated = edit::update_token(&value, &token.id, &update)
                .expect("a unique id must update");
            prop_assert_eq!(units(&updated.value).len(), model.len());
        }
    }

    /// Detection over the real thesaurus places every hit inside one text
    /// segment, covering exactly the matched text. Its typed range maps back
    /// to its value range, in both directions, and the candidates and
    /// decorations together are exactly the hits.
    #[test]
    fn detection_places_every_hit_in_one_text_segment(value in value()) {
        let engine = engine();
        let model = units(&value);
        let view = typed_view(&value);
        let texts = text_ranges(&value);
        let found = hits(engine, &value);
        for hit in &found {
            prop_assert!(hit.range.start < hit.range.end && hit.range.end <= model.len());
            prop_assert!(hit.typed.start < hit.typed.end && hit.typed.end <= view.typed_len());
            prop_assert!(
                texts.iter().any(|text| text.start <= hit.range.start && hit.range.end <= text.end),
                "{:?} crosses a segment", hit.range
            );
            let covered = typed_units(&model[hit.range.start..hit.range.end]);
            prop_assert_eq!(covered.len(), hit.range.len(), "a token inside {:?}", hit.range);
            prop_assert_eq!(String::from_utf16(&covered).ok(), Some(hit.text.clone()));
            prop_assert_eq!(view.value_range(hit.typed), Some(hit.range));
            prop_assert_eq!(view.typed_offset(hit.range.start), hit.typed.start);
            prop_assert_eq!(view.typed_offset(hit.range.end), hit.typed.end);
        }
        let detection = detect(engine, &value);
        let mut detected: Vec<Utf16Range> = detection
            .tokens
            .iter()
            .map(|token| token.range)
            .chain(detection.decorations.iter().map(|decoration| decoration.range))
            .collect();
        let mut expected: Vec<Utf16Range> = found.iter().map(|hit| hit.range).collect();
        detected.sort();
        expected.sort();
        prop_assert_eq!(detected, expected);
    }

    /// The auto-pin policy answers at every caret from zero to past the
    /// value. A pin it offers covers text of the caret's own text segment,
    /// ends one to four units before the caret, carries an id the value does
    /// not hold, and applies. Round trip: undoing that pin gives the token's
    /// range back, and reverting it restores the value's units exactly.
    #[test]
    fn auto_pin_answers_at_every_caret(value in value()) {
        let engine = engine();
        let model = units(&value);
        let texts = text_ranges(&value);
        for caret in 0..=model.len() + 1 {
            for last_char in [Some(' '), Some(','), None] {
                let mut policy = AutoPinPolicy::new(engine);
                let action = policy.on_input(PinInput {
                    value: &value,
                    caret,
                    last_char,
                    composing: false,
                    now_ms: 0,
                });
                let Some(action) = action else { continue };
                let PinAction::Pin { range, token, .. } = action else {
                    prop_assert!(false, "typing offers a pin, not {:?}", action);
                    continue;
                };
                prop_assert!(caret <= model.len());
                prop_assert!(range.start < range.end && range.end < caret);
                prop_assert!(caret - range.end <= 4);
                prop_assert!(
                    texts.iter().any(|text| text.start <= range.start && caret <= text.end),
                    "{:?} and caret {} are not in one text segment", range, caret
                );
                prop_assert!(terraphim_ui_core::token_by_id(&value, &token.id).is_none());
                let label = token.label.clone();
                prop_assert_eq!(
                    String::from_utf16(&typed_units(&model[range.start..range.end])).ok(),
                    Some(label)
                );
                let pinned = edit::pin(&value, range, token).expect("an offered pin applies");
                let Some(PinAction::Revert { range: token_range, token_id, .. }) =
                    policy.on_undo(&pinned.value)
                else {
                    prop_assert!(false, "the pin must be taken back");
                    continue;
                };
                prop_assert_eq!(token_range, Utf16Range::new(range.start, range.start + 1));
                let reverted = edit::revert_token(&pinned.value, &token_id)
                    .expect("the revert applies");
                prop_assert_eq!(units(&reverted.value), model.clone());
            }
        }
    }
}

/// The values of the round-4 probe and its neighbours, named so a failure
/// reads as the shape that broke.
#[test]
fn leading_trailing_and_adjacent_tokens_map_without_panicking() {
    let token = |id: &str| Segment::Token(Token::new(id, "concept", "one", "one"));
    let text = |text: &str| Segment::Text(text.to_string());
    let shapes: Vec<Value> = vec![
        vec![token("a"), text("x")],
        vec![text("x"), token("a")],
        vec![token("a"), token("b")],
        vec![token("a"), text(""), token("b")],
        vec![text(""), text("")],
        vec![token("a")],
        vec![],
    ];
    for value in shapes {
        let view = typed_view(&value);
        let len = utf16_len_of(&value);
        for offset in 0..=len + 1 {
            assert!(view.typed_offset(offset) <= view.typed_len());
        }
        for typed in 0..=view.typed_len() + 1 {
            assert!(view.value_offset(typed) <= len);
        }
    }
}
