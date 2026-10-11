# crates/terraphim_lsp/tests/save_export_tests.rs

Real LSP export replacement, dirty-target refusal, Unicode/CRLF replacement and stale-notification regressions.

Verification: 412 server/core tests and all-target Clippy with warnings denied pass. Native acceptance remains incomplete; see verification-alternative-control-output-fixes-20261011.md.
