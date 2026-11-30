//! Tools that need the file system, configuration, network or processes (`native`).

use std::path::PathBuf;
use std::sync::Arc;

use terraphim_config::ConfigState;
use terraphim_file_search::kg_scorer::KgPathScorer;
use terraphim_service::TerraphimService;
use terraphim_types::RoleName;

use crate::registry::ToolContext;
use crate::result::ToolError;

pub(crate) mod files;
pub(crate) mod rlm;
pub(crate) mod role;
pub(crate) mod sessions;

/// A protocol error raised inside a role or thesaurus tool, with the text the
/// MCP server sent for it.
///
/// The server's dispatcher passed those tools' errors through
/// `TerraphimMcpError::Mcp` and back into `ErrorData::internal_error`, whose
/// `Display` prefixed the inner `ErrorData` (`"{code}: {message}"`), so a
/// client read `MCP error: -32603: <message>` (terraphim-clients 10765b3,
/// `crates/terraphim_mcp_server/src/lib.rs:167-178` and the
/// `.map_err(TerraphimMcpError::Mcp)` arms of `call_tool`, lib.rs:2986-3294).
/// The file-search and RLM tools were not wrapped and use
/// [`ToolError::Internal`] directly.
pub(crate) fn dispatcher_internal(message: impl std::fmt::Display) -> ToolError {
    ToolError::Internal(format!("MCP error: -32603: {message}"))
}

/// The native part of a [`ToolContext`].
#[derive(Clone, Default)]
pub(crate) struct NativeContext {
    config_state: Option<Arc<ConfigState>>,
    kg_scorer: Option<Arc<KgPathScorer>>,
    rlm_binary: Option<PathBuf>,
    sessions_path: Option<PathBuf>,
}

impl ToolContext {
    /// Attach the Terraphim configuration the role tools run against.
    pub fn with_config_state(mut self, config_state: Arc<ConfigState>) -> Self {
        self.native.config_state = Some(config_state);
        self
    }

    /// Attach a scorer so that `terraphim_find_files` boosts results whose
    /// path matches knowledge-graph concepts.
    pub fn with_kg_scorer(mut self, scorer: Arc<KgPathScorer>) -> Self {
        self.native.kg_scorer = Some(scorer);
        self
    }

    /// Run this `terraphim_rlm` binary for the `rlm_*` tools instead of
    /// searching `TERRAPHIM_RLM_BIN`, `~/.cargo/bin`, `~/.local/bin` and `PATH`.
    pub fn with_rlm_binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.native.rlm_binary = Some(binary.into());
        self
    }

    /// The attached configuration, if any.
    pub fn config_state(&self) -> Option<&Arc<ConfigState>> {
        self.native.config_state.as_ref()
    }

    pub(crate) fn require_config_state(&self) -> Result<&Arc<ConfigState>, ToolError> {
        self.config_state().ok_or_else(|| {
            ToolError::Internal(
                "No Terraphim configuration is attached to this ToolContext; \
                 build it with ToolContext::with_config_state"
                    .to_owned(),
            )
        })
    }

    pub(crate) fn kg_scorer(&self) -> Option<&Arc<KgPathScorer>> {
        self.native.kg_scorer.as_ref()
    }

    pub(crate) fn rlm_binary(&self) -> Option<&PathBuf> {
        self.native.rlm_binary.as_ref()
    }

    /// A service over a fresh `ConfigState` built from the current config, as
    /// the MCP server did, so roles changed by `update_config_tool` are seen.
    pub(crate) async fn terraphim_service(&self) -> Result<TerraphimService, ToolError> {
        let config_state = self.require_config_state()?;
        let mut fresh_config = config_state.config.lock().await.clone();
        let fresh_state = ConfigState::new(&mut fresh_config)
            .await
            .map_err(|e| dispatcher_internal(format!("Failed to create fresh ConfigState: {e}")))?;
        Ok(TerraphimService::new(fresh_state))
    }

    /// The role a call names, or the selected role.
    pub(crate) async fn role_or_selected(
        &self,
        role: Option<String>,
    ) -> Result<RoleName, ToolError> {
        match role {
            Some(role) => Ok(RoleName::from(role)),
            None => Ok(self.require_config_state()?.get_selected_role().await),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_tool_internal_errors_carry_the_dispatcher_prefix() {
        assert_eq!(
            dispatcher_internal("Failed to create fresh ConfigState: boom"),
            ToolError::Internal(
                "MCP error: -32603: Failed to create fresh ConfigState: boom".to_owned()
            )
        );
    }
}
