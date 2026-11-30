//! The built-in tools, ported from terraphim-clients' `terraphim_mcp_server`.

use std::sync::Arc;

use crate::registry::Tool;

pub(crate) mod autocomplete;
#[cfg(feature = "native")]
pub(crate) mod native;
pub(crate) mod thesaurus;

/// Every built-in tool this build supports, in the MCP server's `tools/list` order.
pub(crate) fn builtin_tools() -> Vec<Arc<dyn Tool>> {
    #[cfg(feature = "native")]
    use native::{files, rlm, role};

    let tools: Vec<Arc<dyn Tool>> = vec![
        #[cfg(feature = "native")]
        Arc::new(role::search_tool()),
        #[cfg(feature = "native")]
        Arc::new(role::update_config_tool()),
        #[cfg(feature = "native")]
        Arc::new(role::build_autocomplete_index_tool()),
        Arc::new(autocomplete::fuzzy_autocomplete_search_tool()),
        #[cfg(feature = "native")]
        Arc::new(role::autocomplete_terms_tool()),
        #[cfg(feature = "native")]
        Arc::new(role::autocomplete_with_snippets_tool()),
        Arc::new(autocomplete::fuzzy_autocomplete_search_levenshtein_tool()),
        Arc::new(autocomplete::fuzzy_autocomplete_search_jaro_winkler_tool()),
        Arc::new(autocomplete::serialize_autocomplete_index_tool()),
        Arc::new(autocomplete::deserialize_autocomplete_index_tool()),
        #[cfg(feature = "native")]
        Arc::new(role::find_matches_tool()),
        #[cfg(feature = "native")]
        Arc::new(role::replace_matches_tool()),
        #[cfg(feature = "native")]
        Arc::new(role::extract_paragraphs_from_automata_tool()),
        Arc::new(thesaurus::json_decode_tool()),
        #[cfg(feature = "native")]
        Arc::new(role::load_thesaurus_tool()),
        Arc::new(thesaurus::load_thesaurus_from_json_tool()),
        #[cfg(feature = "native")]
        Arc::new(role::is_all_terms_connected_by_path_tool()),
        #[cfg(feature = "native")]
        Arc::new(files::find_files_tool()),
        #[cfg(feature = "native")]
        Arc::new(files::grep_tool()),
        #[cfg(feature = "native")]
        Arc::new(files::multi_grep_tool()),
        #[cfg(feature = "native")]
        Arc::new(rlm::rlm_code_tool()),
        #[cfg(feature = "native")]
        Arc::new(rlm::rlm_bash_tool()),
        #[cfg(feature = "native")]
        Arc::new(rlm::rlm_query_tool()),
        #[cfg(feature = "native")]
        Arc::new(rlm::rlm_context_tool()),
        #[cfg(feature = "native")]
        Arc::new(rlm::rlm_snapshot_tool()),
        #[cfg(feature = "native")]
        Arc::new(rlm::rlm_status_tool()),
    ];
    tools
}
