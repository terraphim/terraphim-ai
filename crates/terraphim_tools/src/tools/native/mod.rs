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

/// The native part of a [`ToolContext`].
#[derive(Clone, Default)]
pub(crate) struct NativeContext {
    config_state: Option<Arc<ConfigState>>,
    kg_scorer: Option<Arc<KgPathScorer>>,
    rlm_binary: Option<PathBuf>,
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
            .map_err(|e| ToolError::Internal(format!("Failed to create fresh ConfigState: {e}")))?;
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
