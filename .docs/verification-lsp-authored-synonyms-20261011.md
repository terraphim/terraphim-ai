# Authored synonym registration in the existing Zed LSP path

The LSP now consumes the existing shared `terraphim_alternatives` crate pinned to editor commit `9a1b901` in Gitea. Current reanchored document spans register through its existing `synonyms::` parser and typed `Thesaurus`/`ConceptIndex`. Hover queries the actual registered group and displays the standard directive plus concept membership. Registration stays document/span scoped, with no global role mutation or independent graph cache.

The new real-server regression failed before this integration. It now calls the actual add-alternative command, verifies that the proposed edit publishes nothing, applies its exact versioned output through didChange, and reads the resulting hover. It exercises didClose/didOpen, a fresh server, source undo/redo and removal. Actual returned output is retained in `synonym-registration-20261011/zed-synonyms-actual-server-output-20261011.log`: `synonyms:: decision, Judgment`, with decision and judgment resolving to local concept1.

Full LSP/core suite:416 passed,0 failed,0 ignored. Focused strengthened hover suite:13 passed. Strict all-target Clippy and formatting pass. Independent source review found no definite new blocker. An initial disk-full compilation and subsequent damaged-incremental linker failure were followed by a passing focused build with incremental reuse disabled; they were operational failures, not passing tests.

Native Zed creation/hover/save/reopen/history and refreshed window recording remain to be qualified. Source-history notifications in the server test are not native Undo/Redo evidence. No visual parity or all41 acceptance is claimed. The Zed fork is untouched.

Final regression strengthening: the authored Markdown is now written to a real temporary `.md` file and read back before same-server close/open and fresh-server reopen. This proves actual filesystem bytes at the server boundary; it does not replace native Zed Save/reopen gestures. Focused 13-server tests and warnings-denied Clippy pass. The missing tempfile dev-dependency compile failure is retained separately before the corrected run.
