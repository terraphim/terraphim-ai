//! terraphim-clients' `terraphim_mcp_server` integration tests, replayed over
//! real stdio against `terraphim_tools_mcp_harness`.
//!
//! Each module mirrors one file of
//! `crates/terraphim_mcp_server/tests/` at terraphim-clients 10765b3 and keeps
//! that file's requests and expectations. Every test starts the harness as a
//! child process and talks JSON-RPC over its stdin and stdout (see
//! [`support`]); nothing is called in-process and nothing is mocked.
//!
//! Environment, not expectations, differs from the originals in one way: each
//! server runs in a hermetic root (its own `HOME` and an in-memory persistence
//! profile) rather than the developer's, so no test reads `~/.config/terraphim`.
//!
//! Not replayed, and why, is recorded in `NOT_REPLAYED.md` next to this file.
#![cfg(feature = "mcp-harness")]

mod support;

mod integration_test;
mod mcp_autocomplete_e2e_test;
mod mcp_rolegraph_validation_test;
mod test_advanced_automata_functions;
mod test_all_mcp_tools;
mod test_bug_report_extraction;
mod test_find_files;
mod test_kg_term_verification;
mod test_mcp_fixes_validation;
mod test_mcp_role_contract;
mod test_selected_role_usage;
mod test_tools_list;
mod test_working_advanced_functions;
