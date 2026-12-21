//! Detection of knowledge-graph terms in a value.
//!
//! The detection runs over the typed text of a value, one text segment at a
//! time; a pinned token is opaque here, because it already carries the
//! concept it stands for, and no hit crosses one. Every hit is reported with
//! a range in the value's own coordinates, where a token counts as one unit.
//!
//! # Candidates and decorations
//!
//! A hit that resolves to a concept known to the concept index is a
//! **candidate**: the first hit of a concept is the place where the user may
//! pin that concept. Every other hit is a **decoration**: a further hit on a
//! concept that has already been surfaced, or a hit on a term whose concept
//! the index does not know, which cannot be pinned at all.
//!
//! Both lists carry the concept id, the concept name and the matched text,
//! so a host can render a candidate as a pin offer and a decoration as a
//! plain highlight.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use terraphim_lsp_core::KgEngine;

use crate::offset::Utf16Range;
use crate::value::{Segment, Value, typed_view};

/// What the detection found in a value.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Detection {
    /// The hits that resolve to a concept, one per concept, in document
    /// order.
    pub tokens: Vec<TokenCandidate>,
    /// The weaker hits: further hits on a concept already surfaced, and hits
    /// on terms whose concept the index does not know.
    pub decorations: Vec<Decoration>,
}

/// A hit that resolves to a concept and may be pinned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCandidate {
    /// The id of the concept. Every synonym of a concept shares it.
    pub concept_id: u64,
    /// The normalised name of the concept.
    pub nterm: String,
    /// The thesaurus key that matched.
    pub term: String,
    /// The matched text, as it appears in the value.
    pub text: String,
    /// The display form of the concept, when the thesaurus has one.
    pub label: String,
    /// Where the hit is, in the value's coordinates.
    pub range: Utf16Range,
}

/// A weaker hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decoration {
    /// The id of the concept the hit belongs to.
    pub concept_id: u64,
    /// The normalised name of the concept.
    pub nterm: String,
    /// The thesaurus key that matched.
    pub term: String,
    /// The matched text, as it appears in the value.
    pub text: String,
    /// The display form of the concept, when the thesaurus has one.
    pub label: String,
    /// Where the hit is, in the value's coordinates.
    pub range: Utf16Range,
}

/// Find the knowledge-graph terms of `value`.
///
/// The engine decides which terms exist; this function only maps the hits
/// into the value's coordinates and sorts them into candidates and
/// decorations.
pub fn detect(engine: &KgEngine, value: &Value) -> Detection {
    let mut detection = Detection::default();
    let mut seen: HashSet<u64> = HashSet::new();
    for hit in hits(engine, value) {
        let known = !engine
            .concept_index()
            .synonyms_of(hit.concept_id)
            .is_empty();
        if known && seen.insert(hit.concept_id) {
            detection.tokens.push(TokenCandidate {
                concept_id: hit.concept_id,
                nterm: hit.nterm,
                term: hit.term,
                text: hit.text,
                label: hit.label,
                range: hit.range,
            });
        } else {
            detection.decorations.push(Decoration {
                concept_id: hit.concept_id,
                nterm: hit.nterm,
                term: hit.term,
                text: hit.text,
                label: hit.label,
                range: hit.range,
            });
        }
    }
    detection
}

/// Every hit of `value`, in document order, without the candidate and
/// decoration split.
///
/// The auto-pin policy uses this, because a user may pin any occurrence of
/// a concept, not only the first one.
///
/// Each text segment is analysed on its own. A token is a hard boundary, so
/// no hit spans one, and each hit is placed by the span it was found in,
/// never by a typed offset that two spans share.
pub fn hits(engine: &KgEngine, value: &Value) -> Vec<Hit> {
    let view = typed_view(value);
    let texts = value.iter().filter_map(Segment::text);
    let mut found = Vec::new();
    // `typed_view` makes one span per text segment, in order.
    for (text, span) in texts.zip(view.spans()) {
        for hit in engine.analyse(text).matches {
            let (start, end) = (hit.range.start.utf16, hit.range.end.utf16);
            found.push(Hit {
                concept_id: hit.concept_id,
                label: hit.description.unwrap_or_else(|| hit.nterm.clone()),
                nterm: hit.nterm,
                term: hit.term,
                text: hit.text,
                typed: Utf16Range::new(span.typed.start + start, span.typed.start + end),
                range: Utf16Range::new(span.value.start + start, span.value.start + end),
            });
        }
    }
    found
}

/// One knowledge-graph hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
    /// The id of the concept.
    pub concept_id: u64,
    /// The normalised name of the concept.
    pub nterm: String,
    /// The thesaurus key that matched.
    pub term: String,
    /// The matched text, as it appears in the value.
    pub text: String,
    /// The display form of the concept, when the thesaurus has one.
    pub label: String,
    /// Where the hit is, in the typed text.
    pub typed: Utf16Range,
    /// Where the hit is, in the value's coordinates.
    pub range: Utf16Range,
}

#[cfg(test)]
mod tests {
    use super::*;

    const THESAURUS: &str = r#"{"name": "demo", "data": {
        "decision": {"id": 1, "nterm": "decision"},
        "choice": {"id": 1, "nterm": "decision"},
        "eraser": {"id": 2, "nterm": "eraser"}
    }}"#;

    fn engine() -> KgEngine {
        KgEngine::from_json(THESAURUS).unwrap()
    }

    #[test]
    fn the_first_hit_of_a_concept_is_a_candidate() {
        let value = vec![crate::value::Segment::Text(
            "a choice and a choice".to_string(),
        )];
        let detection = detect(&engine(), &value);
        assert_eq!(detection.tokens.len(), 1);
        assert_eq!(detection.tokens[0].concept_id, 1);
        assert_eq!(detection.tokens[0].text, "choice");
        assert_eq!(detection.tokens[0].range, Utf16Range::new(2, 8));
        assert_eq!(detection.decorations.len(), 1);
        assert_eq!(detection.decorations[0].range, Utf16Range::new(15, 21));
    }

    fn opaque(id: &str) -> Segment {
        Segment::Token(crate::value::Token::new(id, "concept", "opaque", "opaque"))
    }

    #[test]
    fn a_hit_after_a_token_starts_past_the_token() {
        let value = vec![
            Segment::Text("x ".to_string()),
            opaque("t1"),
            Segment::Text("decision".to_string()),
        ];
        let detection = detect(&engine(), &value);
        assert_eq!(detection.tokens.len(), 1);
        assert_eq!(detection.tokens[0].range, Utf16Range::new(3, 11));
        let found = hits(&engine(), &value);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].typed, Utf16Range::new(2, 10));
        assert_eq!(found[0].range, Utf16Range::new(3, 11));
    }

    #[test]
    fn a_term_split_by_a_token_does_not_match() {
        let value = vec![
            Segment::Text("deci".to_string()),
            opaque("t1"),
            Segment::Text("sion".to_string()),
        ];
        assert_eq!(detect(&engine(), &value), Detection::default());
        assert!(hits(&engine(), &value).is_empty());
    }

    #[test]
    fn ranges_count_utf16_units() {
        let value = vec![crate::value::Segment::Text("😀 choice".to_string())];
        let detection = detect(&engine(), &value);
        assert_eq!(detection.tokens[0].range, Utf16Range::new(3, 9));
    }
}
