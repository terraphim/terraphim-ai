# Replay ledger: terraphim-clients `terraphim_mcp_server` tests at 10765b3

Every integration test in `crates/terraphim_mcp_server/tests/` (59 tests in 16
files) and what became of it in this target. "Replayed" means the original's
requests and expectations run against `terraphim_tools_mcp_harness` as a child
process over real stdio. Running the unchanged tests against the switched
server itself remains in terraphim-ai#3633.

Totals: 49 replayed (46 run by default, 3 ignored), 10 not replayed.

| File | Test | Status | Reason or gate |
|------|------|--------|----------------|
| auto_route.rs | t10_auto_route_line_prepended_when_role_omitted | not replayed | Calls `McpService::search` in process with a hand-built `ConfigState` and injected role graph; no stdio. |
| integration_test.rs | test_mcp_server_integration | replayed | |
| integration_test.rs | test_search_with_different_roles | replayed | |
| integration_test.rs | test_resource_uri_mapping | not replayed | Uses `resources/list` and `resources/read`; the registry holds no resources. |
| integration_test.rs | test_simple_search_with_debug | replayed | |
| integration_test.rs | test_search_pagination | replayed | |
| integration_test.rs | test_search_invalid_pagination_params | replayed | |
| integration_test.rs | test_search_read_resource_round_trip | not replayed | Uses `resources/list` and `resources/read`. |
| mcp_autocomplete_e2e_test.rs | test_build_autocomplete_index_terraphim_engineer | replayed | |
| mcp_autocomplete_e2e_test.rs | test_fuzzy_autocomplete_search_kg_terms | replayed, ignored | Ignored in the original: "Test expects specific autocomplete results that may not be available". Passes with `--include-ignored`. |
| mcp_autocomplete_e2e_test.rs | test_levenshtein_autocomplete_search_kg_terms | replayed | |
| mcp_autocomplete_e2e_test.rs | test_autocomplete_algorithm_comparison | replayed | |
| mcp_autocomplete_e2e_test.rs | test_autocomplete_terms_tool | replayed, ignored | Ignored in the original, same reason. Passes with `--include-ignored`. |
| mcp_autocomplete_e2e_test.rs | test_autocomplete_with_snippets_tool | replayed, ignored | Slow (one call searches `docs/src` per suggestion, about 70 to 110 s on a debug build). Gate: `TERRAPHIM_TOOLS_REPLAY_SLOW=1`; fails without it. |
| mcp_autocomplete_e2e_test.rs | test_autocomplete_error_handling | replayed | |
| mcp_autocomplete_e2e_test.rs | test_role_specific_autocomplete | replayed | |
| mcp_rolegraph_validation_test.rs | test_mcp_server_terraphim_engineer_search | replayed | |
| mcp_rolegraph_validation_test.rs | test_mcp_role_switching_before_search | replayed | |
| mcp_rolegraph_validation_test.rs | test_mcp_resource_operations | not replayed | Uses `resources/list` and `resources/read`. |
| mcp_rolegraph_validation_test.rs | test_mcp_search_uses_selected_role | replayed | |
| test_advanced_automata_functions.rs | test_extract_paragraphs_with_terraphim_engineer | replayed | |
| test_advanced_automata_functions.rs | test_terms_connectivity_with_knowledge_graph | replayed | |
| test_advanced_automata_functions.rs | test_advanced_automata_integration | replayed | |
| test_advanced_automata_functions.rs | test_advanced_automata_edge_cases | replayed | |
| test_all_mcp_tools.rs | test_all_mcp_tools | replayed | |
| test_bug_report_extraction.rs | test_bug_report_extraction_with_kg_terms | replayed | |
| test_bug_report_extraction.rs | test_bug_report_extraction_edge_cases | replayed | |
| test_find_files.rs | find_files_no_scorer_returns_results | replayed | Over stdio through `terraphim_find_files` (the original called the service in process). |
| test_find_files.rs | find_files_with_kg_scorer_boosts_matching_paths | not replayed | Injects a `KgPathScorer` built in process; stdio cannot attach one. |
| test_find_files.rs | find_files_invalid_path_returns_error | replayed | Over stdio; `Err` is a JSON-RPC error. |
| test_find_files.rs | grep_files_returns_content_matches | replayed | Over stdio through `terraphim_grep`. |
| test_find_files.rs | grep_files_files_mode_returns_paths | replayed | Over stdio through `terraphim_grep`. |
| test_find_files.rs | grep_files_refuses_non_utf8_tree | replayed | Over stdio; checks the JSON-RPC error `message`. Ignored off Linux, as in the original. |
| test_initialize_capabilities.rs | initialize_declares_exactly_the_implemented_capabilities | not replayed | Expects exactly `{"tools":{},"resources":{}}`; the harness implements no resources, so it declares `{"tools":{}}`. |
| test_kg_term_verification.rs | test_kg_bug_reporting_terms_available | replayed | |
| test_mcp_agent_contract.rs | tools_are_opt_in_with_complete_contracts_and_stdio_scope | not replayed | Needs the `agent_*` tools, an `AgentStore`, `--agent-data-dir` and `--sse`. |
| test_mcp_agent_contract.rs | authored_memory_survives_restart_and_cli_interoperability | not replayed | Needs the `agent_*` tools, an `AgentStore` and the `terraphim-agent` CLI. |
| test_mcp_agent_contract.rs | invalid_arguments_corrupt_storage_and_busy_writer_never_acknowledge_success | not replayed | Needs the `agent_*` tools and an `AgentStore`. |
| test_mcp_agent_contract.rs | concurrent_mcp_captures_keep_every_acknowledged_record | not replayed | Needs the `agent_*` tools and an `AgentStore`. |
| test_mcp_fixes_validation.rs | test_mcp_log_separation_and_tools | replayed | |
| test_mcp_fixes_validation.rs | test_mcp_role_configuration | replayed | |
| test_mcp_fixes_validation.rs | test_mcp_text_processing_tools | replayed | |
| test_mcp_role_contract.rs | authored_synonym_retrieves_actual_canonical_documents | replayed | |
| test_mcp_role_contract.rs | autocomplete_refuses_unknown_roles | replayed | |
| test_mcp_role_contract.rs | autocomplete_retains_disjoint_role_indexes_and_selected_role | replayed | |
| test_mcp_role_contract.rs | synonym_union_deduplicates_before_pagination | replayed | |
| test_mcp_role_contract.rs | autocomplete_snippets_use_the_requested_role_haystack | replayed | |
| test_mcp_role_contract.rs | deserialised_index_cannot_impersonate_a_role_and_config_changes_invalidate_cache | replayed | |
| test_mcp_role_contract.rs | pagination_schema_is_enforced_without_integer_wrapping | replayed | |
| test_mcp_role_contract.rs | fuzzy_autocomplete_returns_authored_terms_from_the_real_index | replayed | |
| test_mcp_role_contract.rs | autocomplete_terms_deduplicates_authored_aliases_after_rebuild | replayed | |
| test_mcp_role_contract.rs | autocomplete_snippets_deduplicates_authored_aliases_after_rebuild | replayed | |
| test_mcp_role_contract.rs | autocomplete_terms_deduplicates_before_limit | replayed | |
| test_mcp_role_contract.rs | autocomplete_snippets_deduplicates_before_limit | replayed | |
| test_selected_role_usage.rs | test_mcp_server_uses_selected_role | replayed | |
| test_selected_role_usage.rs | test_role_parameter_overrides_selected_role | replayed | |
| test_tools_list.rs | test_tools_list_only | replayed | |
| test_working_advanced_functions.rs | test_advanced_functions_with_explicit_terraphim_engineer_role | replayed | |
| test_working_advanced_functions.rs | test_advanced_functions_realistic_scenarios | replayed | |

One test in `test_tools_list.rs` is not a replay and is not counted above:
`tools_list_includes_the_tools_over_the_newer_crates` checks that
`kg_analyse`, `sessions_search` and `mcp_tool_search` (which the server never
had) follow its 26 tools in `tools/list` and answer `tools/call` over stdio.

## Environmental differences (inputs and expectations unchanged)

- Every server runs in a hermetic root: its own `HOME`, `XDG_CONFIG_HOME`,
  `TERRAPHIM_SETTINGS_PATH` (an in-memory persistence profile) and
  `TERRAPHIM_DATA_PATH`, with the rest of the environment cleared and
  `RUST_LOG=warn`. Several originals inherited the developer's environment
  and so read `~/.config/terraphim`; `integration_test.rs` set
  `RUST_LOG=debug` and `test_mcp_fixes_validation.rs` set `RUST_LOG=info`.
- Tests that did not set a working directory ran the server in the
  terraphim-clients crate directory, where project discovery could find a
  repository `.terraphim/`. Here they run in the hermetic root, so the
  `--profile` configuration applies.
- `mcp_autocomplete_e2e_test.rs` passed `--features zlob --release` to the
  server binary when `CI` was set; the server's argument parser rejects those,
  so they are not passed. Its `#[serial]` and process-wide `set_env_var`
  calls are unnecessary with one hermetic root per test and are dropped.
- `mcp_rolegraph_validation_test.rs` wrote its thesaurus to the fixed path
  `$TMPDIR/terraphim_engineer_thesaurus.json`; here it goes to the test's
  own root.
- Paths that resolved to the terraphim-clients checkout (`docs/src`,
  `docs/src/kg`, the workspace searched by `test_find_files.rs`) resolve to
  this repository's.
- The six transport-only files are replayed verbatim through
  `support::rmcp_client`, an rmcp-client-shaped adapter over stdio, with
  their `println!` diagnostics removed.
