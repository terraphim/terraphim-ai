# vs-code-terraphim-it/tests/nativeHostSmoke.cjs

Actual VS Code extension-host startup smoke. Activation, command discovery, exact Unicode CRLF native document and custom provider open. Not a webview interaction/all41 test.

Validation: TypeScript and focused ESLint pass; 14 bundled real-WASM tests pass. Native r8 finite typing/save output is separately retained; r9 native acceptance and all41 remain pending. Zed fork excluded.
