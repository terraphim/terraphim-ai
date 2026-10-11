# Existing VS Code extension host integration

Refs terraphim/terraphim-editor#122; related server fixes #3480/#3481/#3482 remain independently qualified.

This extends vs-code-terraphim-it, not a new extension. Its opt-in Markdown view reuses the shared editor's122 verified local assets and instance-owned WASM host facade. The host owns exact text, revision, save/open/export/history and conflict recovery. No Zed fork changes.

Fourteen actual-WASM bridge tests PASS; TypeScript and focused ESLint PASS. Source review clears the reported admission/CRLF/history/export/rejection fixes. Real native r8 typing apple into a selected banana produced an apple, saved uniform CRLF with exact UTF16 annotations; native surface undo/redo restored the exact previous saved hash. r8 evidence does not qualify later r9 source. r9 actual native extension-host startup smoke passes four checks; no all41/runtime success inferred from compilation. Existing file CRLF diff check uses scoped core.whitespace=cr-at-eol.

VSIX /private/tmp/terraphim-it-0.0.4-output-fixes-r9.vsix contains runtime dependencies and all122 assets matched to host-assets.json. Earlier no-dependencies r9-final package is NOT the deliverable. No Marketplace publication. The detailed 41-row ledger/actual artifacts are in the editor repository docs/verification/output-fixes-20261011/. Remaining native UI, Safari trusted drag and Zed qualification remain open.

The initial commit hook rejected >1MB generated WASM. Generated media/editor is now gitignored, with checked importer scripts/editor_assets.py and tracked manifest media/editor-build.json. Six real filesystem regressions PASS; prepublish verifies every asset before compilation. No hook bypass used.
