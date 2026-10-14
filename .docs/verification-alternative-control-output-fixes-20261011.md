# Alternative Control output fixes — 2026-10-11

Status: implementation and protocol verification pass; native acceptance incomplete.

Base: aafcf6f5e212de55b5c5696f87bb7a7a463b80a8. Branch: codex/alternative-control-output-fixes.

## Changes and evidence

- Refs #3481: clean export replaces the entire existing open/closed target with one edit. An open target carries its current version. CreateFile is used only for an absent target, with overwrite disabled. An unconfirmed dirty open target is refused. Repeated export regression failed before the fix; tests apply actual UTF-16 LSP edits and compare exact output.
- Refs #3482: Trim Done persists independent ghosts in schema-v1 annotations without rewriting the body or Overflow. All active cuts are checked for crossings before containment projection. Manual ghost overlap refuses atomically. Pending Done and Make operations have unique tokens so old acknowledgements cannot consume a newer operation at the same document version.
- A stale/duplicate didChange regression exposed server snapshot rollback; non-increasing versions are now ignored. didOpen resets the version sequence. This is defensive hardening, not a proven fix for #3480's recorded native anchor corruption.

## Verification

Final offline cargo test for terraphim_lsp and terraphim_lsp_core: 412 passed, 0 failed, 0 ignored across 26 result groups, including doctests. Log: /private/tmp/output-fixes-all-tests-20261011-r5.log.

Clippy for both packages and all targets with -D warnings passed. Log: /private/tmp/output-fixes-clippy-r3.log. cargo fmt applied.

The acknowledgement-order regression refreshes Lab after the confirmed change. Restoring the old version-only matching rule fails that assertion (mutation log /private/tmp/output-fixes-ack-before-fix-r2.log); fixed implementation passes in the final suite.

Independent reviewer found hidden crossings and acknowledgement ownership gaps; both were corrected and re-reviewed. The reviewer did not operate UI or run tests. Source-only save-path review identified concurrent save/action edits as a hypothesis, not a root-cause finding.

## Native limitations and remaining work

Two immediate-save attempts against the original binary produced valid saved anchors. This does not invalidate the earlier video failure or resolve #3480. Ordered native protocol traces remain local and are not uploaded; initialization options are excluded from trace recording.

The fixed server was restarted in the existing trusted editor workspace. A clean public prose fixture displayed the native sharper Trim preview (479 to 335 words). Native pointer control rejected the visible Done target with window-position errors; the trace contains no Done selection, so persistence/reopen/undo and repeated native export have not passed. The attempted window-only recording is incomplete evidence. Inputs are not counted as outputs.

No Zed fork changes. No framework or VS Code implementation is claimed. All 41 requirements still require the existing acceptance ledger plus actual host outputs, including browser/Safari gaps.

## Save-race follow-up

Two overlapping didSave notifications originally emitted identical block rewrites at version 1. The real tower-lsp regression fails before the fix (`/private/tmp/output-save-race-before.log`). Reanchor snapshot/calculation/reservation now share the documents write lock. The reservation belongs to an OpenDocument and is reset on version advancement/open; unique operation IDs prevent older negative acknowledgements clearing a newer reservation. Rejected edits can be retried. Thirty save/export tests pass, including old ACK interleavings across newer revisions and close/reopen. Independent rereview cleared the reservation fix.

Installed Zed 1.23.2 source retrieves retained historical snapshots for versioned edits and returns applied:true even after logged workspace-edit deserialization failure. Therefore a version number alone is not a demonstrated stale-edit rejection guard. Source: https://github.com/zed-industries/zed/blob/v1.23.2/crates/project/src/lsp_store.rs#L3222 and #L3748. This explains why server-side duplicate suppression matters; it does not establish the cause or resolution of the recorded corruption. Native immediate-save, Done/reopen and repeated-export acceptance are still outstanding. The fork remains untouched.
