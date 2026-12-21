//! The bot-team tool contract: the 21-tool surface, machine-readable.
//!
//! This module is the single authoritative list of the tools the bot-team
//! surface exposes. It carries no server, no transport and no state: a reader
//! can check the whole surface, its capability bindings and its class split
//! from the library alone. That is what makes the structural parity gate
//! possible before any binary exists.
//!
//! The twenty-one names, their classes and their required capabilities are the
//! MiniMax Bot surface. Each entry also records the module that will own the
//! tool's body, so a reader can see where a tool lands without reading the
//! implementation.

use std::sync::LazyLock;

use serde_json::json;
use terraphim_tools::ToolAnnotations;
use terraphim_tools::ToolSpec;

/// The capability vocabulary of the bot-team surface.
///
/// Three levels, and grants are **explicit, never implied**: `write` does not
/// imply `admin`, and `write` together with `admin` does not imply `read`. A
/// token carries exactly the capabilities listed in its claims.
pub mod capability {
    /// May call the five read tools.
    pub const READ: &str = "bot_team.read";
    /// May call the ten write tools that mutate task, helper, memory and
    /// schedule state, and that address agents.
    pub const WRITE: &str = "bot_team.write";
    /// May call the six roster tools.
    pub const ADMIN: &str = "bot_team.admin";

    /// Every capability the bot-team surface defines.
    pub const ALL: &[&str] = &[READ, WRITE, ADMIN];
}

/// What a tool does when it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolClass {
    /// Reads state and mutates nothing.
    Read,
    /// Mutates task, helper, memory or schedule state, or addresses agents.
    Write,
    /// Mutates the roster: bots and groups.
    Admin,
}

impl ToolClass {
    /// The class's lower-case name, as the parity matrix records it.
    pub const fn as_str(self) -> &'static str {
        match self {
            ToolClass::Read => "read",
            ToolClass::Write => "write",
            ToolClass::Admin => "admin",
        }
    }

    /// Whether a call to a tool of this class has an effect outside the
    /// caller. Sixteen of the twenty-one tools do; five do not.
    pub const fn is_side_effecting(self) -> bool {
        !matches!(self, ToolClass::Read)
    }

    /// The capability a tool of this class requires.
    pub const fn required_capability(self) -> &'static str {
        match self {
            ToolClass::Read => capability::READ,
            ToolClass::Write => capability::WRITE,
            ToolClass::Admin => capability::ADMIN,
        }
    }
}

/// The twenty-one tool names, in matrix order.
pub const TOOL_NAMES: [&str; 21] = [
    "list_team",
    "message_bot",
    "dispatch_tasks",
    "get_tasks",
    "cancel_tasks",
    "post_group",
    "start_helper",
    "list_helpers",
    "stop_helper",
    "create_bot",
    "update_bot",
    "delete_bot",
    "create_group",
    "update_group",
    "delete_group",
    "remember",
    "forget",
    "recall",
    "create_schedule",
    "list_schedules",
    "delete_schedule",
];

/// One tool of the surface: its spec, its class and its owning module.
#[derive(Debug, Clone)]
pub struct ToolEntry {
    /// The registry spec: name, description, input schema, annotations and the
    /// required capability.
    pub spec: ToolSpec,
    /// What the tool does.
    pub class: ToolClass,
    /// The module that will own the tool's body, as `module::file`.
    pub owning_module: &'static str,
}

impl ToolEntry {
    /// The tool's registry name.
    pub fn name(&self) -> &str {
        &self.spec.name
    }

    /// The capability the tool requires.
    pub fn required_capability(&self) -> &str {
        &self.spec.required_capability
    }
}

fn read_only() -> ToolAnnotations {
    ToolAnnotations {
        read_only: true,
        destructive: false,
        idempotent: true,
        open_world: false,
    }
}

fn mutating(destructive: bool, idempotent: bool) -> ToolAnnotations {
    ToolAnnotations {
        read_only: false,
        destructive,
        idempotent,
        open_world: false,
    }
}

fn spec(
    name: &str,
    title: &str,
    description: &str,
    input_schema: serde_json::Value,
    annotations: ToolAnnotations,
    required_capability: &str,
) -> ToolSpec {
    ToolSpec::new(
        name,
        title,
        description,
        input_schema,
        annotations,
        required_capability,
    )
}

fn entry(
    name: &str,
    title: &str,
    description: &str,
    input_schema: serde_json::Value,
    annotations: ToolAnnotations,
    class: ToolClass,
    owning_module: &'static str,
) -> ToolEntry {
    ToolEntry {
        spec: spec(
            name,
            title,
            description,
            input_schema,
            annotations,
            class.required_capability(),
        ),
        class,
        owning_module,
    }
}

fn build_manifest() -> Vec<ToolEntry> {
    vec![
        entry(
            "list_team",
            "List the team",
            "List every bot and group on the team, with their roles and membership.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            read_only(),
            ToolClass::Read,
            "tools::team",
        ),
        entry(
            "message_bot",
            "Message a bot",
            "Send a message to one bot on the team and wait for it to accept the work.",
            json!({
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": "The bot to address." },
                    "message": { "type": "string", "description": "The message to send." },
                    "request_id": { "type": "string", "description": "A stable operation id; reusing one deduplicates a retry." }
                },
                "required": ["to", "message"],
                "additionalProperties": false
            }),
            mutating(false, false),
            ToolClass::Write,
            "tools::team",
        ),
        entry(
            "dispatch_tasks",
            "Dispatch a batch of tasks",
            "Hand a batch of tasks to bots on the team and track the batch.",
            json!({
                "type": "object",
                "properties": {
                    "tasks": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "to": { "type": "string" },
                                "message": { "type": "string" },
                                "title": { "type": "string" }
                            },
                            "required": ["to", "message"],
                            "additionalProperties": false
                        }
                    },
                    "request_id": { "type": "string" }
                },
                "required": ["tasks"],
                "additionalProperties": false
            }),
            mutating(false, false),
            ToolClass::Write,
            "tools::dispatch",
        ),
        entry(
            "get_tasks",
            "Read task state",
            "Read the state of one dispatched batch or one task inside it.",
            json!({
                "type": "object",
                "properties": {
                    "batch_id": { "type": "string" },
                    "task_id": { "type": "string" }
                },
                "additionalProperties": false
            }),
            read_only(),
            ToolClass::Read,
            "tools::dispatch",
        ),
        entry(
            "cancel_tasks",
            "Cancel tasks",
            "Cancel a dispatched batch, or one task inside it, cooperatively first and by force after a grace period.",
            json!({
                "type": "object",
                "properties": {
                    "batch_id": { "type": "string" },
                    "task_id": { "type": "string" }
                },
                "additionalProperties": false
            }),
            mutating(true, false),
            ToolClass::Write,
            "tools::dispatch",
        ),
        entry(
            "post_group",
            "Post to a group",
            "Post a message to a group; the group's reply mode decides who answers.",
            json!({
                "type": "object",
                "properties": {
                    "group": { "type": "string" },
                    "message": { "type": "string" },
                    "request_id": { "type": "string" }
                },
                "required": ["group", "message"],
                "additionalProperties": false
            }),
            mutating(false, false),
            ToolClass::Write,
            "tools::group",
        ),
        entry(
            "start_helper",
            "Start a helper",
            "Start a background helper that runs work in an isolated context and reports back.",
            json!({
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "The self-contained task for the helper." },
                    "title": { "type": "string" }
                },
                "required": ["task"],
                "additionalProperties": false
            }),
            mutating(false, false),
            ToolClass::Write,
            "tools::dispatch",
        ),
        entry(
            "list_helpers",
            "List helpers",
            "List the background helpers this session started, with their state.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            read_only(),
            ToolClass::Read,
            "tools::dispatch",
        ),
        entry(
            "stop_helper",
            "Stop a helper",
            "Stop a running background helper and cancel its linked work.",
            json!({
                "type": "object",
                "properties": { "helper_id": { "type": "string" } },
                "required": ["helper_id"],
                "additionalProperties": false
            }),
            mutating(true, false),
            ToolClass::Write,
            "tools::dispatch",
        ),
        entry(
            "create_bot",
            "Create a bot",
            "Create a bot on the team with a role, its instructions and its look.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "maxLength": 24 },
                    "role": { "type": "string" },
                    "instructions": { "type": "string" },
                    "skin": { "type": "string" },
                    "color": { "type": "string" },
                    "model": { "type": "string" },
                    "effort": { "type": "string" },
                    "avatar": { "type": "string" },
                    "auto_helper": { "type": "boolean" },
                    "main": { "type": "boolean" }
                },
                "required": ["name", "role", "instructions"],
                "additionalProperties": false
            }),
            mutating(false, false),
            ToolClass::Admin,
            "tools::team",
        ),
        entry(
            "update_bot",
            "Update a bot",
            "Change a bot's name, role, instructions, look, model or reasoning effort.",
            json!({
                "type": "object",
                "properties": {
                    "bot": { "type": "string" },
                    "name": { "type": "string" },
                    "role": { "type": "string" },
                    "instructions": { "type": "string" },
                    "skin": { "type": "string" },
                    "color": { "type": "string" },
                    "model": { "type": "string" },
                    "effort": { "type": "string" },
                    "avatar": { "type": "string" },
                    "auto_helper": { "type": "boolean" },
                    "main": { "type": "boolean" }
                },
                "required": ["bot"],
                "additionalProperties": false
            }),
            mutating(false, false),
            ToolClass::Admin,
            "tools::team",
        ),
        entry(
            "delete_bot",
            "Delete a bot",
            "Delete a bot, revoke its tokens and archive its memory.",
            json!({
                "type": "object",
                "properties": { "bot": { "type": "string" } },
                "required": ["bot"],
                "additionalProperties": false
            }),
            mutating(true, false),
            ToolClass::Admin,
            "tools::team",
        ),
        entry(
            "create_group",
            "Create a group",
            "Create a group with its members, its admin, its notice and its reply mode.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "members": { "type": "array", "items": { "type": "string" } },
                    "admin": { "type": "string" },
                    "notice": { "type": "string" },
                    "reply_mode": { "type": "string", "enum": ["admin", "all"] }
                },
                "required": ["name", "members"],
                "additionalProperties": false
            }),
            mutating(false, false),
            ToolClass::Admin,
            "tools::group",
        ),
        entry(
            "update_group",
            "Update a group",
            "Change a group's name, notice, members, admin or reply mode.",
            json!({
                "type": "object",
                "properties": {
                    "group": { "type": "string" },
                    "name": { "type": "string" },
                    "notice": { "type": "string" },
                    "members": { "type": "array", "items": { "type": "string" } },
                    "admin": { "type": "string" },
                    "reply_mode": { "type": "string", "enum": ["admin", "all"] }
                },
                "required": ["group"],
                "additionalProperties": false
            }),
            mutating(false, false),
            ToolClass::Admin,
            "tools::group",
        ),
        entry(
            "delete_group",
            "Delete a group",
            "Delete a group and its chat history.",
            json!({
                "type": "object",
                "properties": { "group": { "type": "string" } },
                "required": ["group"],
                "additionalProperties": false
            }),
            mutating(true, false),
            ToolClass::Admin,
            "tools::group",
        ),
        entry(
            "remember",
            "Remember",
            "Save a durable preference or a confirmed decision under a stable key.",
            json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string" },
                    "text": { "type": "string" },
                    "replace_id": { "type": "string" },
                    "expected_revision": { "type": "string" },
                    "scope": { "type": "string", "enum": ["self", "team", "bot"] },
                    "target_bot": { "type": "string" }
                },
                "required": ["key"],
                "additionalProperties": false
            }),
            mutating(false, false),
            ToolClass::Write,
            "tools::memory",
        ),
        entry(
            "forget",
            "Forget",
            "Delete a stored memory entry.",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "scope": { "type": "string", "enum": ["self", "team", "bot"] },
                    "target_bot": { "type": "string" }
                },
                "required": ["id"],
                "additionalProperties": false
            }),
            mutating(true, false),
            ToolClass::Write,
            "tools::memory",
        ),
        entry(
            "recall",
            "Recall",
            "Search persistent memory in pages, by key, entry id or query.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "key": { "type": "string" },
                    "entry_id": { "type": "string" },
                    "offset": { "type": "integer" },
                    "limit": { "type": "integer" },
                    "text_offset": { "type": "integer" },
                    "scope": { "type": "string", "enum": ["self", "team", "bot"] },
                    "target_bot": { "type": "string" }
                },
                "additionalProperties": false
            }),
            read_only(),
            ToolClass::Read,
            "tools::memory",
        ),
        entry(
            "create_schedule",
            "Create a schedule",
            "Schedule a task to run later: daily at a time, at an interval, or once.",
            json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string" },
                    "name": { "type": "string" },
                    "kind": { "type": "string", "enum": ["daily", "interval", "once"] },
                    "time": { "type": "string", "description": "Local time for a daily schedule, HH:MM." },
                    "every_minutes": { "type": "integer", "minimum": 5 },
                    "in_minutes": { "type": "integer", "minimum": 1, "maximum": 10080 },
                    "target_bot": { "type": "string" }
                },
                "required": ["prompt", "kind"],
                "additionalProperties": false
            }),
            mutating(false, false),
            ToolClass::Write,
            "tools::schedule",
        ),
        entry(
            "list_schedules",
            "List schedules",
            "List the scheduled tasks, with their kind and their next run.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            read_only(),
            ToolClass::Read,
            "tools::schedule",
        ),
        entry(
            "delete_schedule",
            "Delete a schedule",
            "Delete a scheduled task.",
            json!({
                "type": "object",
                "properties": { "schedule_id": { "type": "string" } },
                "required": ["schedule_id"],
                "additionalProperties": false
            }),
            mutating(true, false),
            ToolClass::Write,
            "tools::schedule",
        ),
    ]
}

/// The full tool manifest: twenty-one tools with their specs, classes and
/// owning modules.
pub static TOOL_MANIFEST: LazyLock<Vec<ToolEntry>> = LazyLock::new(build_manifest);

/// The twenty-one tool names, taken from the manifest itself.
pub static TOOL_MANIFEST_NAMES: LazyLock<Vec<&'static str>> =
    LazyLock::new(|| TOOL_MANIFEST.iter().map(|e| e.name()).collect());

/// The capability constants the surface defines, as a public list.
pub static BOT_TEAM_CAPABILITIES: LazyLock<Vec<&'static str>> =
    LazyLock::new(|| capability::ALL.to_vec());

/// The class of the tool with this name, if the surface has one.
pub fn tool_class(name: &str) -> Option<ToolClass> {
    TOOL_MANIFEST
        .iter()
        .find(|e| e.name() == name)
        .map(|e| e.class)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_carries_exactly_twenty_one_tools() {
        assert_eq!(TOOL_MANIFEST.len(), 21);
    }

    #[test]
    fn the_manifest_names_match_the_name_list() {
        let names: Vec<&str> = TOOL_MANIFEST_NAMES.iter().copied().collect();
        assert_eq!(names, TOOL_NAMES.to_vec());
    }

    #[test]
    fn the_class_split_is_five_read_ten_write_six_admin() {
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
    }

    #[test]
    fn sixteen_tools_are_side_effecting() {
        let n = TOOL_MANIFEST
            .iter()
            .filter(|e| e.class.is_side_effecting())
            .count();
        assert_eq!(n, 16);
    }

    #[test]
    fn every_tool_requires_the_capability_of_its_class() {
        for e in TOOL_MANIFEST.iter() {
            assert_eq!(e.required_capability(), e.class.required_capability());
        }
    }

    #[test]
    fn every_tool_name_is_unique() {
        let mut names: Vec<&str> = TOOL_MANIFEST_NAMES.iter().copied().collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len());
    }

    #[test]
    fn read_tools_are_annotated_read_only_and_the_rest_are_not() {
        for e in TOOL_MANIFEST.iter() {
            assert_eq!(
                e.spec.annotations.read_only,
                e.class == ToolClass::Read,
                "tool {} disagrees with its class",
                e.name()
            );
        }
    }
}
