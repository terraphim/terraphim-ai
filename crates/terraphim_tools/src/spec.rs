//! Tool descriptions: what a tool is called, what it accepts and what it may do.

use schemars::Schema;
use serde::Serialize;

/// Behavioural hints a host projects onto its wire protocol.
///
/// They mirror the MCP `ToolAnnotations` hints, but carry no protocol type:
/// the MCP and ACP edge crates map them. All four are plain booleans because
/// every tool in this registry states each of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ToolAnnotations {
    /// The tool does not modify its environment.
    pub read_only: bool,
    /// The tool may perform destructive updates (only meaningful when not read-only).
    pub destructive: bool,
    /// Calling the tool repeatedly with the same arguments has no additional effect.
    pub idempotent: bool,
    /// The tool interacts with an open world of external entities
    /// (the network, arbitrary files, spawned processes).
    pub open_world: bool,
}

impl ToolAnnotations {
    /// Reads only the state this registry holds or the caller passed in.
    pub const READ_ONLY_CLOSED: Self = Self {
        read_only: true,
        destructive: false,
        idempotent: true,
        open_world: false,
    };

    /// Reads from the file system or the network.
    pub const READ_ONLY_OPEN: Self = Self {
        read_only: true,
        destructive: false,
        idempotent: true,
        open_world: true,
    };
}

/// Capability strings checked by the capability plane (terraphim-ai#3589).
///
/// Each [`ToolSpec`] records the capability its tool needs and
/// [`crate::ToolRegistry::call`] refuses a call whose
/// [`crate::ToolContext`] does not grant it. Granting is the host's
/// decision; a new context grants [`capability::BUILTIN`](crate::capability::BUILTIN).
pub mod capability {
    /// Read the knowledge graph, thesauri and autocomplete indices.
    pub const KG_READ: &str = "terraphim.kg.read";
    /// Replace in-memory knowledge-graph state (for example the active autocomplete index).
    pub const KG_WRITE: &str = "terraphim.kg.write";
    /// Search the documents of a role's haystacks.
    pub const DOCUMENTS_SEARCH: &str = "terraphim.documents.search";
    /// Replace the running Terraphim configuration.
    pub const CONFIG_WRITE: &str = "terraphim.config.write";
    /// Read files under a caller-chosen directory.
    pub const FS_READ: &str = "terraphim.fs.read";
    /// Read a local file or fetch a remote URL.
    pub const NET_FETCH: &str = "terraphim.net.fetch";
    /// Search a catalogue of MCP tools.
    pub const TOOLS_SEARCH: &str = "terraphim.tools.search";
    /// Read the history of AI coding sessions (Claude Code and others).
    pub const SESSIONS_READ: &str = "terraphim.sessions.read";
    /// Run code or commands in the terraphim_rlm execution environment.
    pub const RLM_EXECUTE: &str = "terraphim.rlm.execute";

    /// Every capability above: what the built-in tools need, and what a new
    /// [`crate::ToolContext`] grants.
    pub const BUILTIN: &[&str] = &[
        KG_READ,
        KG_WRITE,
        DOCUMENTS_SEARCH,
        CONFIG_WRITE,
        FS_READ,
        NET_FETCH,
        TOOLS_SEARCH,
        SESSIONS_READ,
        RLM_EXECUTE,
    ];
}

/// Everything a host needs to advertise a tool.
///
/// `input_schema` is a JSON Schema held as a [`schemars::Schema`], and so is
/// the optional `output_schema` of a tool whose results carry
/// [`structured_content`](crate::ToolOutput::structured_content). The schemas
/// of the tools ported from terraphim-clients' `terraphim_mcp_server` are the
/// server's literal JSON, so a host that advertises them is byte-compatible
/// with that server's `tools/list`.
#[derive(Debug, Clone, Serialize)]
pub struct ToolSpec {
    /// Unique tool name, the key clients call.
    pub name: String,
    /// Optional human-readable title.
    pub title: Option<String>,
    /// What the tool does, for the model and the user.
    pub description: String,
    /// JSON Schema of the `arguments` object.
    pub input_schema: Schema,
    /// JSON Schema of the result's
    /// [`structured_content`](crate::ToolOutput::structured_content), for a
    /// tool that returns structured results. `None` for the built-in tools.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Schema>,
    /// Behavioural hints.
    pub annotations: ToolAnnotations,
    /// The capability (see [`capability`]) a caller needs to run the tool.
    /// [`crate::ToolRegistry::call`] enforces it.
    pub required_capability: String,
}

impl ToolSpec {
    /// Build a spec from a JSON Schema literal.
    ///
    /// # Panics
    ///
    /// Panics if `input_schema` is neither a JSON object nor a boolean, which
    /// is a programming error in the tool definition rather than a runtime
    /// condition.
    pub fn new(
        name: &str,
        title: &str,
        description: &str,
        input_schema: serde_json::Value,
        annotations: ToolAnnotations,
        required_capability: &str,
    ) -> Self {
        let input_schema = Schema::try_from(input_schema)
            .unwrap_or_else(|e| panic!("tool `{name}` has an invalid input schema: {e}"));
        Self {
            name: name.to_owned(),
            title: Some(title.to_owned()),
            description: description.to_owned(),
            input_schema,
            output_schema: None,
            annotations,
            required_capability: required_capability.to_owned(),
        }
    }

    /// Set the output schema, the JSON Schema of the result's
    /// [`structured_content`](crate::ToolOutput::structured_content).
    ///
    /// # Panics
    ///
    /// Panics if `output_schema` is neither a JSON object nor a boolean, as
    /// [`ToolSpec::new`] does for the input schema.
    pub fn with_output_schema(mut self, output_schema: serde_json::Value) -> Self {
        let output_schema = Schema::try_from(output_schema)
            .unwrap_or_else(|e| panic!("tool `{}` has an invalid output schema: {e}", self.name));
        self.output_schema = Some(output_schema);
        self
    }

    /// Clear the title, for a tool listed without one.
    pub fn without_title(mut self) -> Self {
        self.title = None;
        self
    }

    /// The input schema as a JSON value.
    pub fn input_schema_json(&self) -> &serde_json::Value {
        self.input_schema.as_value()
    }

    /// The output schema as a JSON value, if the tool has one.
    pub fn output_schema_json(&self) -> Option<&serde_json::Value> {
        self.output_schema.as_ref().map(Schema::as_value)
    }
}
