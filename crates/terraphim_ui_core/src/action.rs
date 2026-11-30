//! The action manifest: the user-visible actions of the behaviour core.
//!
//! Each action names the capability a host must hold to perform it. The
//! capabilities feed the #3589 capability plane, which is the one approval
//! model of the estate. This manifest only declares; it does not decide.
//! Nothing here grants, denies or remembers a permission, and no function of
//! this crate checks one: the host asks the capability plane before it
//! applies an action.
//!
//! The capability strings use the `terraphim.ui.` prefix. #3589 has not
//! confirmed these names yet, so they may change when the capability plane
//! publishes its naming scheme.
//!
//! # Destructive actions
//!
//! An action is destructive when it discards something the user wrote or a
//! token's fields, and the result keeps no copy of it. Pinning is not
//! destructive: the token keeps the matched text as its label, and
//! reverting the token gives that text back. Reverting is destructive,
//! because the token's kind, value and payload are dropped.

use serde::Serialize;

/// One user-visible action of the behaviour core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ActionSpec {
    /// The action's name, unique within the manifest.
    pub name: &'static str,
    /// What the action does, for a person reading a permission prompt.
    pub description: &'static str,
    /// The capability a host must hold to perform the action.
    pub capability: &'static str,
    /// Whether the action discards content the result does not keep.
    pub destructive: bool,
}

/// Insert a token at the caret.
pub const INSERT_TOKEN: ActionSpec = ActionSpec {
    name: "insert_token",
    description: "Insert a token for a concept at the caret, adding to the value",
    capability: "terraphim.ui.token.insert",
    destructive: false,
};

/// Pin a token over a range of typed text.
pub const PIN: ActionSpec = ActionSpec {
    name: "pin",
    description: "Pin a concept over a range of typed text; the token keeps the text as its label",
    capability: "terraphim.ui.token.pin",
    destructive: false,
};

/// Turn a token back into its label as plain text.
pub const REVERT: ActionSpec = ActionSpec {
    name: "revert",
    description: "Turn a token back into its label as plain text, dropping its kind, value and payload",
    capability: "terraphim.ui.token.revert",
    destructive: true,
};

/// Change the fields of a token.
pub const UPDATE: ActionSpec = ActionSpec {
    name: "update",
    description: "Change the kind, value, label or payload of a token, replacing the old fields",
    capability: "terraphim.ui.token.update",
    destructive: true,
};

/// Remove a range of the value.
pub const REMOVE: ActionSpec = ActionSpec {
    name: "remove",
    description: "Remove a range of the value, text and tokens alike",
    capability: "terraphim.ui.value.remove",
    destructive: true,
};

/// Submit the value to the host.
pub const SUBMIT: ActionSpec = ActionSpec {
    name: "submit",
    description: "Submit the value, in its wire form, to the host that owns the editor",
    capability: "terraphim.ui.value.submit",
    destructive: false,
};

/// The user-visible actions of the behaviour core, in a stable order.
///
/// Every edit in [`crate::edit`] corresponds to one of them: [`INSERT_TOKEN`]
/// and [`PIN`] to [`crate::edit::pin`] at an empty and at a non-empty range,
/// [`REVERT`] to [`crate::edit::revert_token`], [`UPDATE`] to
/// [`crate::edit::update_token`] and [`REMOVE`] to [`crate::edit::remove`].
/// [`SUBMIT`] has no edit: the host performs it, with the value encoded by
/// [`crate::codec::encode_value`].
pub fn manifest() -> Vec<ActionSpec> {
    vec![INSERT_TOKEN, PIN, REVERT, UPDATE, REMOVE, SUBMIT]
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn the_manifest_lists_the_six_actions_in_order() {
        let names: Vec<&str> = manifest().iter().map(|action| action.name).collect();
        assert_eq!(
            names,
            [
                "insert_token",
                "pin",
                "revert",
                "update",
                "remove",
                "submit"
            ]
        );
    }

    #[test]
    fn names_and_capabilities_are_unique() {
        let actions = manifest();
        let names: HashSet<&str> = actions.iter().map(|action| action.name).collect();
        let capabilities: HashSet<&str> = actions.iter().map(|action| action.capability).collect();
        assert_eq!(names.len(), actions.len());
        assert_eq!(capabilities.len(), actions.len());
    }

    #[test]
    fn every_capability_sits_under_the_ui_prefix() {
        for action in manifest() {
            let rest = action
                .capability
                .strip_prefix("terraphim.ui.")
                .unwrap_or_else(|| panic!("{} has no terraphim.ui. prefix", action.name));
            assert!(
                !rest.is_empty()
                    && rest.split('.').all(|part| !part.is_empty()
                        && part.chars().all(|ch| ch.is_ascii_lowercase() || ch == '_')),
                "{}: {}",
                action.name,
                action.capability
            );
            assert!(!action.description.is_empty(), "{}", action.name);
        }
    }

    #[test]
    fn only_the_actions_that_discard_content_are_destructive() {
        let destructive: Vec<&str> = manifest()
            .iter()
            .filter(|action| action.destructive)
            .map(|action| action.name)
            .collect();
        assert_eq!(destructive, ["revert", "update", "remove"]);
    }

    #[test]
    fn pinning_keeps_the_text_so_it_is_not_destructive() {
        // The claim behind `PIN.destructive == false`: pin then revert gives
        // the typed text back.
        use crate::edit::{pin, revert_token};
        use crate::offset::Utf16Range;
        use crate::value::{Segment, Token, plain_text};

        let value = vec![Segment::Text("a choice here".to_string())];
        let pinned = pin(
            &value,
            Utf16Range::new(2, 8),
            Token::new("t1", "concept", "decision", "choice"),
        )
        .unwrap();
        let reverted = revert_token(&pinned.value, "t1").unwrap();
        assert_eq!(plain_text(&reverted.value), "a choice here");
        assert!(!PIN.destructive);
    }

    #[test]
    fn the_manifest_serialises_with_its_four_fields() {
        let json = serde_json::to_value(manifest()).unwrap();
        let first = json[0].as_object().unwrap();
        let mut keys: Vec<&str> = first.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["capability", "description", "destructive", "name"]);
        assert_eq!(json[5]["capability"], "terraphim.ui.value.submit");
    }
}
