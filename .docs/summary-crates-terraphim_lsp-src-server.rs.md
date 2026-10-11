# crates/terraphim_lsp/src/server.rs

Versioned export replacement, persistent Trim Done, unique operation ownership and monotonic document notifications.

Verification: 412 server/core tests and all-target Clippy with warnings denied pass. Native acceptance remains incomplete; see verification-alternative-control-output-fixes-20261011.md.

Save-race follow-up: same-revision automatic reanchor deduplication with document-owned reservation and unique acknowledgement ownership; real overlapping-save/rejected-retry/new-revision/reopen regressions. Native corruption acceptance remains unqualified.
