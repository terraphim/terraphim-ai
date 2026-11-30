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
//!   it at the caret: the user has finished the word and moved on.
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
use crate::offset::{Utf16Range, utf16_to_byte};
use crate::value::{Token, Value, typed_view};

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
        let view = typed_view(input.value);
        let caret = view.typed_offset(input.caret);
        let mut best: Option<crate::detect::Hit> = None;
        for hit in hits(self.engine, input.value) {
            if hit.typed.end > caret {
                continue;
            }
            let gap = caret - hit.typed.end;
            // One or two delimiter characters must stand between the match
            // and the caret: the word is finished and the user has moved on.
            if !(1..=2).contains(&gap) {
                continue;
            }
            let Some(between) = slice_utf16(&view.text, hit.typed.end, caret) else {
                continue;
            };
            if !between.chars().all(|ch| !ch.is_alphabetic()) {
                continue;
            }
            let closer = best
                .as_ref()
                .is_none_or(|current| hit.typed.end > current.typed.end);
            if closer {
                best = Some(hit);
            }
        }
        let hit = best?;
        if self.reverted.contains_key(&hit.concept_id) {
            return None;
        }
        let token = Token {
            id: format!("pin-{}", self.pins),
            kind: "concept".to_string(),
            value: hit.nterm.clone(),
            label: hit.text.clone(),
            data: serde_json::json!({
                "concept_id": hit.concept_id,
                "nterm": hit.nterm,
                "term": hit.term,
                "display": hit.label,
            }),
        };
        self.pins += 1;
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
        let (range, text) = crate::value::token_by_id(value, &pin.token_id).and_then(|token| {
            let ranges = crate::value::segment_ranges(value);
            ranges
                .iter()
                .zip(value.iter())
                .find(|(_, segment)| segment.token().is_some_and(|t| t.id == pin.token_id))
                .map(|(range, _)| (*range, token.label.clone()))
        })?;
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
    fn prune_reverted(&mut self, value: &Value) {
        let text = typed_view(value).text;
        self.reverted
            .retain(|_, reverted| !reverted.is_empty() && text.contains(reverted.as_str()));
    }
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
    use crate::value::Segment;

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
                assert_eq!(token.kind, "concept");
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

    #[test]
    fn three_delimiters_offer_nothing() {
        let engine = engine();
        let mut policy = AutoPinPolicy::new(&engine);
        let value = text_value("a decision,  ");
        assert!(policy.on_input(input(&value, 14, 0)).is_none());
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
