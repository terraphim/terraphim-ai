//! Step 8a - the structural parity gate.
//!
//! Four rows, and they need no server binary: the manifest is enough. This is
//! what makes the gate runnable from the moment the manifest exists, and it is
//! the funded half of the parity harness - the tier-C behaviour gate needs the
//! tool bodies and the completed server, and is a later step.
//!
//! This target selects exactly four tests:
//!   cargo test -p terraphim_bot_team --test manifest -- --list

use terraphim_bot_team::TOOL_NAMES;
use terraphim_bot_team::manifest::{TOOL_MANIFEST, TOOL_MANIFEST_NAMES, ToolClass, capability};

/// Row 1: twenty-one specs are registered, and the names agree with the
/// contract's name list.
#[test]
fn the_manifest_registers_exactly_twenty_one_specs() {
    assert_eq!(TOOL_MANIFEST.len(), 21);
    assert_eq!(TOOL_MANIFEST_NAMES.len(), 21);
    assert_eq!(TOOL_MANIFEST_NAMES.as_slice(), &TOOL_NAMES[..]);
}

/// Row 2: the class split is five read, ten write, six admin, and sixteen
/// tools are side-effecting.
#[test]
fn the_manifest_class_split_is_five_read_ten_write_six_admin() {
    let read = TOOL_MANIFEST
        .iter()
        .filter(|e| e.class == ToolClass::Read)
        .count();
    let write = TOOL_MANIFEST
        .iter()
        .filter(|e| e.class == ToolClass::Write)
        .count();
    let admin = TOOL_MANIFEST
        .iter()
        .filter(|e| e.class == ToolClass::Admin)
        .count();
    assert_eq!((read, write, admin), (5, 10, 6));
    assert_eq!(read + write + admin, 21);

    let side_effecting = TOOL_MANIFEST
        .iter()
        .filter(|e| e.class.is_side_effecting())
        .count();
    assert_eq!(side_effecting, 16);
}

/// Row 3: the registry and the matrix agree - every tool carries the
/// capability of its class, a title, a description and an input schema, and
/// no two tools share a name.
#[test]
fn the_registry_and_the_matrix_agree() {
    let mut seen: Vec<&str> = Vec::new();
    for entry in TOOL_MANIFEST.iter() {
        assert_eq!(
            entry.required_capability(),
            entry.class.required_capability(),
            "tool {} disagrees with its class",
            entry.name()
        );
        assert!(
            !entry.spec.description.is_empty(),
            "{} has no description",
            entry.name()
        );
        assert!(entry.spec.title.is_some(), "{} has no title", entry.name());
        assert!(
            entry.spec.input_schema_json().is_object(),
            "{} has no object input schema",
            entry.name()
        );
        assert!(
            !entry.owning_module.is_empty(),
            "{} has no owning module",
            entry.name()
        );
        seen.push(entry.name());
    }
    seen.sort_unstable();
    let before = seen.len();
    seen.dedup();
    assert_eq!(before, seen.len(), "two tools share a name");
}

/// Row 4: the GAP rows are tier A. The rule is the RULE, not the COUNT - the
/// structural gate and the tier-C gate can both pass when a gap closes.
///
/// The five tools whose substrate binding is a candidate rather than an
/// established fact are the group surface and the batch cancellation:
/// cancel_tasks, post_group, create_group, update_group and delete_group.
/// A GAP tool is still a fully specified candidate - it has a capability
/// binding, a class and a module - so it must never be confused with a tool
/// that has no specification at all.
#[test]
fn the_gap_rows_are_specified_candidates_not_missing_specifications() {
    const GAP_TOOLS: [&str; 5] = [
        "cancel_tasks",
        "post_group",
        "create_group",
        "update_group",
        "delete_group",
    ];

    for name in GAP_TOOLS {
        let entry = TOOL_MANIFEST
            .iter()
            .find(|e| e.name() == name)
            .unwrap_or_else(|| panic!("{name} is not in the manifest"));

        // A gap is a substrate-binding question, not a missing specification.
        // The row must still be fully specified.
        assert!(
            !entry.spec.description.is_empty(),
            "{name} has no description"
        );
        assert!(
            entry.spec.input_schema_json().is_object(),
            "{name} has no input schema"
        );
        assert!(
            entry.required_capability().starts_with("bot_team."),
            "{name} has no bot-team capability"
        );
        assert!(
            !entry.owning_module.is_empty(),
            "{name} has no owning module"
        );
    }

    // Every capability the manifest uses is one the surface defines.
    for entry in TOOL_MANIFEST.iter() {
        assert!(
            capability::ALL.contains(&entry.required_capability()),
            "tool {} uses an unknown capability",
            entry.name()
        );
    }
}
