//! Detection tests over a real role thesaurus of this repository.
//!
//! The thesaurus is `terraphim_server/fixtures/thesaurus_Default.json`, the
//! Engineering role thesaurus the server ships with. Nothing here is mocked:
//! the file is read from disk and the matcher is compiled from it.

use std::sync::OnceLock;

use terraphim_lsp_core::KgEngine;
use terraphim_ui_core::{Segment, Value, detect, utf16_len};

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

/// The terms of the thesaurus, sorted.
fn terms() -> &'static Vec<String> {
    static TERMS: OnceLock<Vec<String>> = OnceLock::new();
    TERMS.get_or_init(|| {
        let json: serde_json::Value =
            serde_json::from_str(thesaurus_json()).expect("the thesaurus must be valid JSON");
        let data = json["data"].as_object().expect("the thesaurus has data");
        let mut terms: Vec<String> = data.keys().cloned().collect();
        terms.sort();
        terms
    })
}

fn text_value(text: &str) -> Value {
    vec![Segment::Text(text.to_string())]
}

#[test]
fn the_thesaurus_of_the_repository_holds_thousands_of_terms() {
    assert!(
        terms().len() > 1000,
        "the role thesaurus must be a real one"
    );
}

#[test]
fn most_real_terms_are_detected_at_their_own_place() {
    let engine = engine();
    let mut detected = 0;
    let mut total = 0;
    for term in terms().iter().take(300) {
        total += 1;
        let value = text_value(term);
        let detection = detect::detect(engine, &value);
        let Some(candidate) = detection.tokens.first() else {
            continue;
        };
        assert_eq!(candidate.range.start, 0, "{term}");
        assert!(
            candidate.range.end <= utf16_len(term),
            "{term}: {:?}",
            candidate.range
        );
        assert!(term.contains(&candidate.text), "{term}");
        detected += 1;
    }
    assert!(
        detected * 2 >= total,
        "only {detected} of {total} real terms were detected"
    );
}

#[test]
fn a_second_hit_of_a_concept_is_a_decoration() {
    let engine = engine();
    let terms = terms();
    let term = terms
        .iter()
        .find(|term| term.chars().count() > 8 && term.contains(' '))
        .expect("the thesaurus holds phrases");
    let value = text_value(&format!("{term} and {term}"));
    let detection = detect::detect(engine, &value);
    assert_eq!(detection.tokens.len(), 1, "one candidate per concept");
    assert_eq!(
        detection.tokens[0].concept_id,
        detection.decorations[0].concept_id
    );
    assert!(detection.decorations[0].range.start > detection.tokens[0].range.end);
}

#[test]
fn tokens_are_opaque_to_the_detection() {
    let engine = engine();
    let term = terms()
        .iter()
        .find(|term| term.chars().count() > 8)
        .expect("the thesaurus holds terms");
    let value: Value = vec![
        Segment::Text(format!("before {term}")),
        Segment::Token(terraphim_ui_core::Token::new(
            "t1",
            "concept",
            "value",
            term.clone(),
        )),
    ];
    let detection = detect::detect(engine, &value);
    assert_eq!(detection.tokens.len(), 1);
    // The token's label is not typed text, so the hit is the one in the text.
    assert!(detection.tokens[0].range.end <= utf16_len(&format!("before {term}")));
}

#[test]
fn a_real_term_after_a_token_is_placed_past_the_token() {
    let engine = engine();
    let term = terms()
        .iter()
        .find(|term| {
            term.chars().count() > 8
                && detect::detect(engine, &text_value(term))
                    .tokens
                    .first()
                    .is_some_and(|candidate| candidate.range.start == 0)
        })
        .expect("the thesaurus holds a term detected at its own place");
    let value: Value = vec![
        Segment::Text("x ".to_string()),
        Segment::Token(terraphim_ui_core::Token::new(
            "t1", "concept", "opaque", "opaque",
        )),
        Segment::Text(term.clone()),
    ];
    let detection = detect::detect(engine, &value);
    let candidate = detection.tokens.first().expect("the term is detected");
    // "x " is two units and the token one, so the term starts at three.
    assert_eq!(candidate.range.start, 3, "{term}");
    let removed = terraphim_ui_core::edit::remove(&value, candidate.range)
        .expect("the range lies inside the value");
    // Removing the hit leaves the token in place.
    assert_eq!(removed.value[1], value[1], "{term}");
}
