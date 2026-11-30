# Claude Code session fixtures

Two real sessions recorded by the Claude Code CLI (version 2.1.332,
`claude-sonnet-5-5`) on 2026-11-30, for `sessions_search` in
`tests/crate_tools.rs`. Nothing here was written by hand.

How they were captured, from an empty working directory `/tmp/tt-session-capture`:

```sh
claude --model sonnet -p "In two sentences, what is an Aho-Corasick automaton used for in a knowledge graph thesaurus? Reply in British English, no tool use."
claude --model sonnet -p "In two sentences, how does the tokio runtime schedule async tasks? Reply in British English, no tool use."
```

The CLI wrote one JSONL file per session to
`~/.claude/projects/-tmp-tt-session-capture/<session id>.jsonl`; this
directory keeps that layout. Only the `user` and `assistant` lines were
kept, byte for byte. The other lines (account ownership, cached request
blobs, hook and memory attachments, cost state) were dropped because they
carry account details and local configuration, and the `terraphim_sessions`
Claude Code connector reads only `user` and `assistant` lines.

| File | First user message |
|------|--------------------|
| `4d1b7292-2792-43fb-b064-0f6cb87267e2.jsonl` | Aho-Corasick automaton in a knowledge graph thesaurus |
| `3a3dfb25-61ca-4abf-aa1e-cca5482ab757.jsonl` | How the tokio runtime schedules async tasks |
