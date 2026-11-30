//! Detection of knowledge-graph terms in a value.
//!
//! The detection runs over the typed text of a value, that is over its text
//! segments; a pinned token is opaque here, because it already carries the
//! concept it stands for. Every hit is reported with a range in the value's
//! own coordinates, where a token counts as one unit.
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
use crate::value::{Value, typed_view};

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
    let view = typed_view(value);
    let analysis = engine.analyse(&view.text);
    let mut detection = Detection::default();
    let mut seen: HashSet<u64> = HashSet::new();
    for hit in &analysis.matches {
        let typed = Utf16Range::new(hit.range.start.utf16, hit.range.end.utf16);
        let range = view.value_range(typed);
        let label = hit.description.clone().unwrap_or_else(|| hit.nterm.clone());
        let known = !engine
            .concept_index()
            .synonyms_of(hit.concept_id)
            .is_empty();
        if known && seen.insert(hit.concept_id) {
            detection.tokens.push(TokenCandidate {
                concept_id: hit.concept_id,
                nterm: hit.nterm.clone(),
                term: hit.term.clone(),
                text: hit.text.clone(),
                label,
                range,
            });
        } else {
            detection.decorations.push(Decoration {
                concept_id: hit.concept_id,
                nterm: hit.nterm.clone(),
                term: hit.term.clone(),
                text: hit.text.clone(),
                label,
                range,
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
pub fn hits(engine: &KgEngine, value: &Value) -> Vec<Hit> {
    let view = typed_view(value);
    let analysis = engine.analyse(&view.text);
    analysis
        .matches
        .iter()
        .map(|hit| {
            let typed = Utf16Range::new(hit.range.start.utf16, hit.range.end.utf16);
            Hit {
                concept_id: hit.concept_id,
                nterm: hit.nterm.clone(),
                term: hit.term.clone(),
                text: hit.text.clone(),
                label: hit.description.clone().unwrap_or_else(|| hit.nterm.clone()),
                typed,
                range: view.value_range(typed),
            }
        })
        .collect()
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

    #[test]
    fn ranges_count_utf16_units() {
        let value = vec![crate::value::Segment::Text("😀 choice".to_string())];
        let detection = detect(&engine(), &value);
        assert_eq!(detection.tokens[0].range, Utf16Range::new(3, 9));
    }
}
