# Alternative Control in the existing Terraphim It extension

Version 0.0.4 adds an opt-in custom Markdown editor. Open a Markdown file and run **Terraphim: Open Alternative Control**, or use **Reopen Editor With → Terraphim Alternative Control**. Plain mode is the default; click the word counter for Write_On. Existing Terraphim search/autocomplete commands remain available in trusted workspaces.

The view bundles the shared terraphim-editor UI, WASM engine and host bridge. Each view has its own session; VS Code owns document revisions, persistence and undo/redo. Exact source/revision checks protect asynchronous proposals. External edits retain conflicting local drafts for explicit recovery. Save/open/export use native dialogs; clean export uses the acknowledged document snapshot. Browser persistence is disabled in this host.

Build assets with the editor repository's scripts/build-host-assets.py, import its verified output with `python3 scripts/editor_assets.py --from /absolute/bundle/path`, then run npm run compile, npm run test:assets and npm run test:host. Package with the official vsce tool. The build manifest records exact source hashes; local builds are not a Marketplace release.

Current evidence: 14 host Rust tests and 12 real-WASM bridge tests, native startup smoke, and actual native word-alternative typing/save with Unicode/CRLF anchors. All 41 original requirements are not accepted. Native reopen/export/split-view and final history fixes still need qualification; browser/Safari and stock-Zed gaps remain tracked separately. The Zed fork is outside this work.

Generated media/editor binaries are gitignored to comply with the repository size limit. The tracked media/editor-build.json records exact source/asset hashes. Packaging refuses missing, unlisted or corrupted assets and includes the generated directory in the VSIX. A fresh checkout must import an approved bundle first; the local r9 bundle source fingerprint includes earlier uncommitted editor work and is not claimed as a clean-HEAD reproducible release.
