//! The auto-pin policy: a pure state machine.
//!
//! The policy watches what the user types and offers to pin a knowledge-graph
//! term as a token. It holds no I/O and no clock of its own: the host passes
//! the value, the caret, the last character typed, whether an input method
//! editor is composing, and the current time in milliseconds.
//!
//! # The rules
//!
//! - A concept match is pinned when one or two non-letter characters follow
//!   it at the caret: the user has finished the word and moved on. The limit
//!   counts characters (Unicode scalar values), not UTF-16 units, so an emoji
//!   outside the Basic Multilingual Plane is one character. The
//!   match, the delimiters and the caret must lie in one text segment; a
//!   pinned token between them ends the word as surely as it ends detection.
//! - Nothing is pinned while an input method editor is composing, because the
//!   text is not final yet.
//! - A pin can be taken back within the revert window (2500 milliseconds by
//!   default) with the Escape key, or at any time by undoing. Either way the
//!   label becomes plain text again and the concept joins the reverted set.
//! - A concept in the reverted set is not pinned again while its text remains
//!   in the value. Once the text is gone, the concept may be pinned again.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use terraphim_lsp_core::KgEngine;

use crate::detect::hits;
use crate::edit::locate_token;
use crate::offset::{Utf16Range, utf16_to_byte};
use crate::value::{Segment, Token, Value, segment_ranges, token_by_id};

/// How long a pin may be taken back, in milliseconds.
pub const DEFAULT_REVERT_WINDOW_MS: u64 = 2500;

/// What the host tells the policy about the current input.
#[derive(Debug, Clone, Copy)]
pub struct PinInput<'v> {
    /// The value the user is editing.
    pub value: &'v Value,
    /// The caret, in the value's coordinates.
    pub caret: usize,
    /// The last character the user typed.
    pub last_char: Option<char>,
    /// Whether an input method editor is composing.
    pub composing: bool,
    /// The current time, in milliseconds since an arbitrary epoch.
    pub now_ms: u64,
}

/// What the policy wants the host to do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PinAction {
    /// Pin the concept over the range.
    Pin {
        /// The id of the concept.
        concept_id: u64,
        /// The range the token replaces, in the value's coordinates.
        range: Utf16Range,
        /// The token to put there.
        ///
        /// Its id is generated as `pin-N` and is absent from the value the
        /// policy was given. A host may replace it with an id of its own
        /// before applying the pin, and then reports the new id with
        /// [`AutoPinPolicy::set_last_pin_id`].
        token: Token,
    },
    /// Turn the token back into its label as plain text.
    Revert {
        /// The id of the concept.
        concept_id: u64,
        /// The id of the token to revert.
        token_id: String,
        /// The range of the token, in the value's coordinates.
        range: Utf16Range,
        /// The text the token becomes.
        text: String,
    },
}

/// The last pin the policy offered.
#[derive(Debug, Clone, PartialEq)]
struct PinRecord {
    concept_id: u64,
    token_id: String,
    at_ms: u64,
    text: String,
}

/// The auto-pin policy.
#[derive(Debug)]
pub struct AutoPinPolicy<'a> {
    engine: &'a KgEngine,
    revert_window_ms: u64,
    reverted: BTreeMap<u64, String>,
    last_pin: Option<PinRecord>,
    pins: u64,
}

impl<'a> AutoPinPolicy<'a> {
    /// A policy for one thesaurus, with the default revert window.
    pub fn new(engine: &'a KgEngine) -> Self {
        Self {
            engine,
            revert_window_ms: DEFAULT_REVERT_WINDOW_MS,
            reverted: BTreeMap::new(),
            last_pin: None,
            pins: 0,
        }
    }

    /// A policy with another revert window, in milliseconds.
    pub fn with_revert_window_ms(engine: &'a KgEngine, revert_window_ms: u64) -> Self {
        Self {
            revert_window_ms,
            ..Self::new(engine)
        }
    }

    /// The revert window, in milliseconds.
    pub fn revert_window_ms(&self) -> u64 {
        self.revert_window_ms
    }

    /// The concepts that were taken back, in ascending order.
    pub fn reverted_concepts(&self) -> Vec<u64> {
        self.reverted.keys().copied().collect()
    }

    /// Whether the concept was taken back and still stands.
    pub fn is_reverted(&self, concept_id: u64) -> bool {
        self.reverted.contains_key(&concept_id)
    }

    /// Forget a reverted concept, so it may be pinned again.
    pub fn clear_reverted(&mut self, concept_id: u64) {
        self.reverted.remove(&concept_id);
    }

    /// Offer a pin for the current input, if the rules allow one.
    pub fn on_input(&mut self, input: PinInput<'_>) -> Option<PinAction> {
        self.prune_reverted(input.value);
        if input.composing {
            return None;
        }
        if input.last_char.is_some_and(char::is_alphabetic) {
            return None;
        }
        // The caret must stand in a text segment with typed text before it.
        // Everything below is in value coordinates, inside that one segment,
        // so a token between a match and the caret is never stepped over.
        let (segment_text, segment) = caret_segment(input.value, input.caret)?;
        let mut best: Option<crate::detect::Hit> = None;
        for hit in hits(self.engine, input.value) {
            let in_segment = hit.range.start >= segment.start && hit.range.end <= input.caret;
            if !in_segment {
                continue;
            }
            // One or two non-letter characters must stand between the match
            // and the caret: the word is finished and the user has moved on.
            // The limit counts characters, not UTF-16 units, so a character
            // outside the Basic Multilingual Plane counts once. Two characters
            // span at most four units, which rules out distant matches cheaply.
            let gap_units = input.caret - hit.range.end;
            if !(1..=4).contains(&gap_units) {
                continue;
            }
            let between = slice_utf16(
                segment_text,
                hit.range.end - segment.start,
                input.caret - segment.start,
            );
            let Some(between) = between else {
                continue;
            };
            if !(1..=2).contains(&between.chars().count())
                || between.chars().any(char::is_alphabetic)
            {
                continue;
            }
            let closer = best
                .as_ref()
                .is_none_or(|current| hit.range.end > current.range.end);
            if closer {
                best = Some(hit);
            }
        }
        let hit = best?;
        if self.reverted.contains_key(&hit.concept_id) {
            return None;
        }
        let token = Token {
            id: self.next_id(input.value),
            token_type: "concept".to_string(),
            value: hit.nterm.clone(),
            label: hit.text.clone(),
            data: serde_json::json!({
                "concept_id": hit.concept_id,
                "nterm": hit.nterm,
                "term": hit.term,
                "display": hit.label,
            }),
        };
        self.last_pin = Some(PinRecord {
            concept_id: hit.concept_id,
            token_id: token.id.clone(),
            at_ms: input.now_ms,
            text: hit.text.clone(),
        });
        Some(PinAction::Pin {
            concept_id: hit.concept_id,
            range: hit.range,
            token,
        })
    }

    /// Record that the host gave the last offered pin another id.
    ///
    /// A host with its own id scheme may set `token.id` of a
    /// [`PinAction::Pin`] before applying it, and then calls this so that
    /// Escape and undo look for the token under its new id. The rename only
    /// applies when `from` is the id of the last pin offered; the return
    /// value says whether it did.
    pub fn set_last_pin_id(&mut self, from: &str, to: impl Into<String>) -> bool {
        match &mut self.last_pin {
            Some(pin) if pin.token_id == from => {
                pin.token_id = to.into();
                true
            }
            _ => false,
        }
    }

    /// The next generated id that no token of `value` carries.
    ///
    /// Ids have the form `pin-N`. The counter only moves forward, and skips
    /// every id the value already holds, so a new pin never shares an id with
    /// a token the host put there.
    fn next_id(&mut self, value: &Value) -> String {
        loop {
            let id = format!("pin-{}", self.pins);
            self.pins += 1;
            if token_by_id(value, &id).is_none() {
                return id;
            }
        }
    }

    /// Take the last pin back, if it is still within the revert window.
    ///
    /// This is the Escape key path.
    pub fn on_escape(&mut self, value: &Value, now_ms: u64) -> Option<PinAction> {
        let pin = self.last_pin.clone()?;
        if now_ms.saturating_sub(pin.at_ms) > self.revert_window_ms {
            return None;
        }
        self.revert(value, &pin)
    }

    /// Take the last pin back, whatever the time.
    ///
    /// This is the undo path: the host knows the user undid the pin.
    pub fn on_undo(&mut self, value: &Value) -> Option<PinAction> {
        let pin = self.last_pin.clone()?;
        self.revert(value, &pin)
    }

    /// Turn the pinned token back into its label as plain text.
    fn revert(&mut self, value: &Value, pin: &PinRecord) -> Option<PinAction> {
        // The id must name exactly one token: with two, the policy cannot
        // tell which one it pinned, so it offers nothing.
        let (index, range) = locate_token(value, &pin.token_id).ok()?;
        let text = value[index].token()?.label.clone();
        self.reverted.insert(pin.concept_id, text.clone());
        self.last_pin = None;
        Some(PinAction::Revert {
            concept_id: pin.concept_id,
            token_id: pin.token_id.clone(),
            range,
            text,
        })
    }

    /// Forget the reverted concepts whose text has left the value.
    ///
    /// Each text segment is searched on its own, as detection does, so text
    /// that reads as the term only when a token between its parts is ignored
    /// does not keep the concept reverted.
    fn prune_reverted(&mut self, value: &Value) {
        self.reverted.retain(|_, reverted| {
            !reverted.is_empty()
                && value
                    .iter()
                    .filter_map(Segment::text)
                    .any(|text| text.contains(reverted.as_str()))
        });
    }
}

/// The text segment the caret stands in, with its range in the value.
///
/// The caret belongs to the segment whose text lies before it: a caret at
/// the end of a text segment stands in that segment, and a caret right after
/// a token stands in no segment, because no typed text precedes it there.
fn caret_segment(value: &Value, caret: usize) -> Option<(&str, Utf16Range)> {
    value
        .iter()
        .zip(segment_ranges(value))
        .find_map(|(segment, range)| {
            let text = segment.text()?;
            (range.start < caret && caret <= range.end).then_some((text, range))
        })
}

/// The text between two UTF-16 offsets, when both fall on a character
/// boundary.
fn slice_utf16(text: &str, start: usize, end: usize) -> Option<&str> {
    let start = utf16_to_byte(text, start)?;
    let end = utf16_to_byte(text, end)?;
    text.get(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit;

    const THESAURUS: &str = r#"{"name": "demo", "data": {
        "decision": {"id": 1, "nterm": "decision"},
        "choice": {"id": 1, "nterm": "decision"},
        "eraser": {"id": 2, "nterm": "eraser"}
    }}"#;

    fn engine() -> KgEngine {
        KgEngine::from_json(THESAURUS).unwrap()
    }

    fn text_value(text: &str) -> Value {
        vec![Segment::Text(text.to_string())]
    }

    fn input<'v>(value: &'v Value, caret: usize, now_ms: u64) -> PinInput<'v> {
        PinInput {
            value,
            caret,
            last_char: Some(' '),
            composing: false,
            now_ms,
        }
    }

    #[test]
    fn a_delimiter_after_a_term_offers_a_pin() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision ");
        let action = policy.on_input(input(&value, 11, 0)).unwrap();
        match action {
            PinAction::Pin {
                concept_id,
                range,
                token,
            } => {
                assert_eq!(concept_id, 1);
                assert_eq!(range, Utf16Range::new(2, 10));
                assert_eq!(token.label, "decision");
                assert_eq!(token.value, "decision");
                assert_eq!(token.token_type, "concept");
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn two_delimiters_also_offer_a_pin() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision, ");
        assert!(policy.on_input(input(&value, 12, 0)).is_some());
    }

    #[test]
    fn a_letter_after_a_term_offers_nothing() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision");
        let mut input = input(&value, 10, 0);
        input.last_char = Some('n');
        assert!(policy.on_input(input).is_none());
    }

    #[test]
    fn a_term_without_a_delimiter_at_the_caret_offers_nothing() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision");
        // The caret sits right after the term, so no delimiter follows it.
        let mut input = input(&value, 10, 0);
        input.last_char = None;
        assert!(policy.on_input(input).is_none());
    }

    /// The caret at the end of a one-segment value.
    fn input_at_end<'v>(value: &'v Value) -> PinInput<'v> {
        let caret = crate::value::utf16_len_of(value);
        input(value, caret, 0)
    }

    #[test]
    fn three_delimiters_at_the_end_of_the_text_offer_nothing() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision,  ");
        assert!(policy.on_input(input_at_end(&value)).is_none());
    }

    #[test]
    fn an_astral_delimiter_and_a_space_are_two_characters_and_pin() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        // Two characters, three UTF-16 units.
        let value = text_value("decision\u{1F600} ");
        let action = policy.on_input(input_at_end(&value));
        match action {
            Some(PinAction::Pin { range, .. }) => assert_eq!(range, Utf16Range::new(0, 8)),
            other => panic!("expected a pin, got {other:?}"),
        }
    }

    #[test]
    fn one_astral_delimiter_pins() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("decision\u{1F600}");
        assert!(matches!(
            policy.on_input(input_at_end(&value)),
            Some(PinAction::Pin { .. })
        ));
    }

    #[test]
    fn two_astral_delimiters_are_two_characters_and_pin() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        // Two characters, four UTF-16 units.
        let value = text_value("decision\u{1F600}\u{1F600}");
        let mut at_end = input_at_end(&value);
        at_end.last_char = Some('\u{1F600}');
        assert!(matches!(
            policy.on_input(at_end),
            Some(PinAction::Pin { .. })
        ));
    }

    #[test]
    fn three_delimiter_characters_with_an_astral_one_offer_nothing() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        // Three characters, four UTF-16 units.
        let value = text_value("decision\u{1F600}, ");
        assert!(policy.on_input(input_at_end(&value)).is_none());
    }

    #[test]
    fn a_letter_in_the_delimiter_gap_offers_nothing() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        // The last character reported is not a letter, but a letter stands
        // between the term and the caret: once in the Basic Multilingual
        // Plane, once outside it.
        let value = text_value("decision\u{e9} ");
        assert!(policy.on_input(input_at_end(&value)).is_none());
        let value = text_value("decision\u{1D400}");
        let mut at_end = input_at_end(&value);
        at_end.last_char = Some(',');
        assert!(policy.on_input(at_end).is_none());
    }

    #[test]
    fn a_delimiter_inside_the_term_offers_nothing() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision, ");
        // The caret sits inside the word, so the delimiter follows the caret,
        // not the term.
        assert!(policy.on_input(input(&value, 5, 0)).is_none());
    }

    #[test]
    fn composing_never_pins() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision ");
        let mut input = input(&value, 11, 0);
        input.composing = true;
        assert!(policy.on_input(input).is_none());
    }

    #[test]
    fn a_revert_within_the_window_restores_the_text() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision ");
        let PinAction::Pin { range, token, .. } = policy.on_input(input(&value, 11, 1000)).unwrap()
        else {
            panic!("expected a pin");
        };
        let pinned = edit::pin(&value, range, token).unwrap().value;
        let action = policy.on_escape(&pinned, 2000).unwrap();
        match action {
            PinAction::Revert {
                concept_id,
                range,
                text,
                ..
            } => {
                assert_eq!(concept_id, 1);
                assert_eq!(range, Utf16Range::new(2, 3));
                assert_eq!(text, "decision");
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(policy.is_reverted(1));
    }

    #[test]
    fn a_revert_after_the_window_does_nothing() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision ");
        let PinAction::Pin { range, token, .. } = policy.on_input(input(&value, 11, 1000)).unwrap()
        else {
            panic!("expected a pin");
        };
        let pinned = edit::pin(&value, range, token).unwrap().value;
        assert!(policy.on_escape(&pinned, 1000 + 3000).is_none());
    }

    #[test]
    fn a_reverted_concept_is_not_pinned_again_while_its_text_remains() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision ");
        let PinAction::Pin { range, token, .. } = policy.on_input(input(&value, 11, 0)).unwrap()
        else {
            panic!("expected a pin");
        };
        let pinned = edit::pin(&value, range, token).unwrap().value;
        let action = policy.on_escape(&pinned, 10).unwrap();
        let PinAction::Revert { token_id, .. } = action else {
            panic!("expected a revert");
        };
        let reverted = edit::revert_token(&pinned, &token_id).unwrap().value;
        assert_eq!(reverted, value);
        assert!(policy.on_input(input(&reverted, 11, 20)).is_none());
    }

    #[test]
    fn a_reverted_concept_may_be_pinned_again_once_its_text_is_gone() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision ");
        let PinAction::Pin { range, token, .. } = policy.on_input(input(&value, 11, 0)).unwrap()
        else {
            panic!("expected a pin");
        };
        let pinned = edit::pin(&value, range, token).unwrap().value;
        let PinAction::Revert { token_id, .. } = policy.on_escape(&pinned, 10).unwrap() else {
            panic!("expected a revert");
        };
        let reverted = edit::revert_token(&pinned, &token_id).unwrap().value;
        // The user deletes the word.
        let shortened = edit::remove(&reverted, Utf16Range::new(2, 10))
            .unwrap()
            .value;
        assert!(policy.on_input(input(&shortened, 2, 20)).is_none());
        // And types it again.
        let retyped = text_value("a decision ");
        assert!(policy.on_input(input(&retyped, 11, 30)).is_some());
    }

    fn opaque(id: &str) -> Segment {
        Segment::Token(Token::new(id, "concept", "opaque", "opaque"))
    }

    #[test]
    fn a_term_before_a_token_is_not_pinned_from_after_the_token() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        // "decision" is eight units, the token one, the space one: the caret
        // after the space is ten, and the token stands between term and caret.
        let value = vec![
            Segment::Text("decision".to_string()),
            opaque("t1"),
            Segment::Text(" ".to_string()),
        ];
        assert!(policy.on_input(input(&value, 10, 0)).is_none());
    }

    #[test]
    fn a_term_and_its_delimiter_in_one_segment_still_pin() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let before = vec![Segment::Text("decision ".to_string()), opaque("t1")];
        let Some(PinAction::Pin { range, .. }) = policy.on_input(input(&before, 9, 0)) else {
            panic!("expected a pin before the token");
        };
        assert_eq!(range, Utf16Range::new(0, 8));
        let after = vec![
            Segment::Text("x ".to_string()),
            opaque("t1"),
            Segment::Text("decision ".to_string()),
        ];
        let Some(PinAction::Pin { range, .. }) = policy.on_input(input(&after, 12, 0)) else {
            panic!("expected a pin after the token");
        };
        assert_eq!(range, Utf16Range::new(3, 11));
    }

    #[test]
    fn a_caret_at_the_start_of_a_segment_after_a_token_offers_nothing() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = vec![
            Segment::Text("decision ".to_string()),
            opaque("t1"),
            Segment::Text("x".to_string()),
        ];
        // Offset ten is after the token and before "x".
        assert!(policy.on_input(input(&value, 10, 0)).is_none());
    }

    #[test]
    fn a_generated_id_avoids_the_ids_already_in_the_value() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let old = Token::new("pin-0", "concept", "old", "old");
        let value = vec![
            Segment::Token(old.clone()),
            Segment::Text(" a decision ".to_string()),
        ];
        let PinAction::Pin { range, token, .. } = policy.on_input(input(&value, 13, 0)).unwrap()
        else {
            panic!("expected a pin");
        };
        assert_eq!(range, Utf16Range::new(4, 12));
        assert_ne!(token.id, "pin-0");
        let new_id = token.id.clone();
        let pinned = edit::pin(&value, range, token).unwrap().value;
        let PinAction::Revert {
            token_id,
            range,
            text,
            ..
        } = policy.on_escape(&pinned, 10).unwrap()
        else {
            panic!("expected a revert");
        };
        assert_eq!(token_id, new_id);
        assert_eq!(range, Utf16Range::new(4, 5));
        assert_eq!(text, "decision");
        let reverted = edit::revert_token(&pinned, &token_id).unwrap().value;
        assert_eq!(reverted, value);
    }

    #[test]
    fn a_host_may_give_the_pin_its_own_id() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision ");
        let PinAction::Pin {
            range, mut token, ..
        } = policy.on_input(input(&value, 11, 0)).unwrap()
        else {
            panic!("expected a pin");
        };
        assert!(policy.set_last_pin_id(&token.id, "host-7"));
        token.id = "host-7".to_string();
        let pinned = edit::pin(&value, range, token).unwrap().value;
        let Some(PinAction::Revert { token_id, .. }) = policy.on_escape(&pinned, 10) else {
            panic!("expected a revert");
        };
        assert_eq!(token_id, "host-7");
        // A rename for an id the policy did not offer changes nothing.
        assert!(!policy.set_last_pin_id("other", "host-8"));
    }

    #[test]
    fn a_revert_of_an_ambiguous_id_offers_nothing() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision ");
        let PinAction::Pin { range, token, .. } = policy.on_input(input(&value, 11, 0)).unwrap()
        else {
            panic!("expected a pin");
        };
        let mut pinned = edit::pin(&value, range, token.clone()).unwrap().value;
        // The host breaks the uniqueness of ids after the pin.
        pinned.push(Segment::Token(token));
        assert!(policy.on_escape(&pinned, 10).is_none());
    }

    #[test]
    fn a_reverted_term_split_by_a_token_has_left_the_value() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision ");
        let PinAction::Pin { range, token, .. } = policy.on_input(input(&value, 11, 0)).unwrap()
        else {
            panic!("expected a pin");
        };
        let pinned = edit::pin(&value, range, token).unwrap().value;
        assert!(policy.on_escape(&pinned, 10).is_some());
        assert!(policy.is_reverted(1));
        // The typed text reads "a decision " only when the token is ignored.
        let split = vec![
            Segment::Text("a deci".to_string()),
            opaque("t1"),
            Segment::Text("sion ".to_string()),
        ];
        assert!(policy.on_input(input(&split, 12, 20)).is_none());
        assert!(!policy.is_reverted(1));
    }

    #[test]
    fn undo_takes_a_pin_back_outside_the_window() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision ");
        let PinAction::Pin { range, token, .. } = policy.on_input(input(&value, 11, 0)).unwrap()
        else {
            panic!("expected a pin");
        };
        let pinned = edit::pin(&value, range, token).unwrap().value;
        assert!(policy.on_undo(&pinned).is_some());
    }
}
