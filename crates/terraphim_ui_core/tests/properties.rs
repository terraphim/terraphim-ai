//! Property tests over the token model, the codec and the auto-pin policy.
//!
//! The thesaurus used here is a real role thesaurus from this repository, not
//! a fixture written for the test.

use std::sync::OnceLock;

use proptest::prelude::*;
use terraphim_lsp_core::KgEngine;
use terraphim_ui_core::{Segment, Token, Value, codec, edit, offset, pin, value};

/// The input the policy is given for one keystroke.
fn input<'v>(value: &'v Value, caret: usize, now_ms: u64) -> pin::PinInput<'v> {
    pin::PinInput {
        value,
        caret,
        last_char: Some(' '),
        composing: false,
        now_ms,
    }
}

const THESAURUS_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../terraphim_server/fixtures/thesaurus_Default.json"
);

/// The real Engineering role thesaurus of this repository.
fn thesaurus_json() -> &'static str {
    static JSON: OnceLock<String> = OnceLock::new();
    JSON.get_or_init(|| {
        std::fs::read_to_string(THESAURUS_PATH)
            .expect("the role thesaurus of this repository must be readable")
    })
}

/// The engine over the real thesaurus, built once.
fn engine() -> &'static KgEngine {
    static ENGINE: OnceLock<KgEngine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        KgEngine::from_json(thesaurus_json()).expect("the role thesaurus must compile")
    })
}

/// Terms of the real thesaurus, as the user would type them.
fn terms() -> &'static Vec<String> {
    static TERMS: OnceLock<Vec<String>> = OnceLock::new();
    TERMS.get_or_init(|| {
        let json = thesaurus_json();
        let value: serde_json::Value =
            serde_json::from_str(json).expect("the role thesaurus must be valid JSON");
        let data = value["data"].as_object().expect("the thesaurus has data");
        let mut terms: Vec<String> = data.keys().cloned().collect();
        terms.sort();
        terms
    })
}

proptest! {
    /// Offsets count UTF-16 code units, never bytes and never characters.
    #[test]
    fn utf16_lengths_match_the_encoding(
        text in proptest::collection::vec(any::<char>(), 0..64),
    ) {
        let text: String = text.into_iter().collect();
        prop_assert_eq!(offset::utf16_len(&text), text.encode_utf16().count());
    }

    /// A value is as long as its text plus one unit per token.
    #[test]
    fn value_lengths_count_tokens_as_one_unit(
        parts in proptest::collection::vec((proptest::collection::vec(any::<char>(), 0..16), 0..3), 0..8),
    ) {
        let mut segments: Vec<Segment> = Vec::new();
        let mut expected = 0;
        for (chars, tokens) in parts {
            let text: String = chars.into_iter().collect();
            expected += offset::utf16_len(&text);
            segments.push(Segment::Text(text));
            for index in 0..tokens {
                expected += 1;
                segments.push(Segment::Token(Token::new(
                    format!("t{index}"),
                    "concept",
                    "value",
                    "label",
                )));
            }
        }
        prop_assert_eq!(value::utf16_len_of(&segments), expected);
    }

    /// The typed view maps typed text onto value offsets and back.
    #[test]
    fn the_typed_view_maps_offsets(
        parts in proptest::collection::vec(proptest::collection::vec(any::<char>(), 0..16), 0..8),
    ) {
        let mut segments: Vec<Segment> = Vec::new();
        let mut typed_expected = String::new();
        for chars in parts {
            let text: String = chars.into_iter().collect();
            typed_expected.push_str(&text);
            segments.push(Segment::Text(text));
            segments.push(Segment::Token(Token::new("t", "concept", "v", "l")));
        }
        let view = value::typed_view(&segments);
        prop_assert_eq!(view.text(), typed_expected.as_str());
        for typed in 0..=view.typed_len() {
            let value_offset = view.value_offset(typed);
            prop_assert!(value_offset <= value::utf16_len_of(&segments));
            prop_assert_eq!(view.typed_offset(value_offset), typed);
        }
    }

    /// A token survives the wire form, whatever its label holds.
    #[test]
    fn tokens_round_trip_through_the_codec(
        label in proptest::collection::vec(any::<char>(), 0..32),
        token_type in proptest::collection::vec(any::<char>(), 0..8),
        value in proptest::collection::vec(any::<char>(), 0..32),
    ) {
        let label: String = label.into_iter().collect();
        let token_type: String = token_type.into_iter().collect();
        let value: String = value.into_iter().collect();
        let token = Token::new("id", token_type.clone(), value.clone(), label.clone());
        let wire = codec::encode_token(&token);
        let read = codec::decode_token(&wire).expect("the wire form must parse");
        prop_assert_eq!(read.label, label);
        prop_assert_eq!(read.token_type, token_type);
        prop_assert_eq!(read.value, value);
    }

    /// A whole value survives the wire form.
    #[test]
    fn values_round_trip_through_the_codec(
        parts in proptest::collection::vec(proptest::collection::vec(any::<char>(), 0..16), 0..8),
    ) {
        let mut segments: Vec<Segment> = Vec::new();
        for chars in parts {
            let text: String = chars.into_iter().collect();
            if text.is_empty() {
                continue;
            }
            segments.push(Segment::Text(text.clone()));
            segments.push(Segment::Token(Token::new(
                "t",
                "concept",
                text.clone(),
                text.clone(),
            )));
        }
        let wire = codec::encode_value(&segments);
        let read = codec::decode_value(&wire).expect("the wire form must parse");
        prop_assert_eq!(read.len(), segments.len());
        for (read, original) in read.iter().zip(segments.iter()) {
            match (read, original) {
                (Segment::Text(read), Segment::Text(original)) => {
                    prop_assert_eq!(read, original);
                }
                (Segment::Token(read), Segment::Token(original)) => {
                    prop_assert_eq!(&read.label, &original.label);
                    prop_assert_eq!(&read.token_type, &original.token_type);
                    prop_assert_eq!(&read.value, &original.value);
                }
                _ => prop_assert!(false, "the shape of the value changed"),
            }
        }
    }

    /// A term that was taken back is not pinned again while its text remains,
    /// and may be pinned again once the text is gone.
    #[test]
    fn a_reverted_term_is_not_pinned_again(
        term in proptest::sample::select(terms().clone()),
    ) {
        let engine = engine();
        let mut policy = pin::AutoPinPolicy::new(engine);
        let typed = format!("{term} ");
        let value: Value = vec![Segment::Text(typed.clone())];
        let caret = offset::utf16_len(&typed);
        let Some(pin::PinAction::Pin { range, token, .. }) = policy.on_input(input(&value, caret, 0))
        else {
            // The thesaurus term is not matched on its own, so there is
            // nothing to take back.
            return Ok(());
        };
        let label = token.label.clone();
        let pinned = edit::pin(&value, range, token).expect("the pin must apply").value;

        let Some(pin::PinAction::Revert { token_id, .. }) = policy.on_escape(&pinned, 10) else {
            prop_assert!(false, "the pin must be taken back: {term}");
            return Ok(());
        };
        let reverted = edit::revert_token(&pinned, &token_id)
            .expect("the revert must apply")
            .value;

        // The text is still there, so the term is not pinned again.
        prop_assert!(policy.on_input(input(&reverted, caret, 20)).is_none());

        // Once the text is gone, the term may be pinned again.
        let plain = value::plain_text(&reverted);
        let shortened = plain.replacen(&label, "", 1);
        let shortened: Value = vec![Segment::Text(shortened)];
        prop_assert!(policy.on_input(input(&shortened, 0, 30)).is_none());
        let retyped: Value = vec![Segment::Text(typed.clone())];
        prop_assert!(policy.on_input(input(&retyped, caret, 40)).is_some());
    }
}
