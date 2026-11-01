# Design Note: `learn correction add` CLI Accuracy (terraphim-ai#3544)

Date: 2026-11-01

## Problem

The how-to pages for learning capture documented `terraphim-agent learn correction` as an
executable invocation. The actual CLI exposes a subcommand structure:

```
terraphim-agent learn correction <COMMAND>
Commands: add, list, help
```

So the documented commands fail at runtime: clap rejects `--original` as an
unexpected argument (exit 2), because `--original` / `--corrected` /
`--correction-type` are only accepted by the `add` subcommand.

## Change

Insert the required `add` subcommand after `learn correction` in every executable
invocation in:

- `docs/src/howto/learning-capture-claude-code.md` (3 invocations)
- `docs/src/howto/learning-capture-opencode.md` (2 invocations)

Total corrected invocations: 5.

No explanatory prose was changed; only the command lines themselves.

## Verification

A script asserts that:

1. Zero `terraphim-agent learn correction` invocations without `add` remain in the two
   files.
2. Exactly five corrected `terraphim-agent learn correction add` invocations exist across
   the two files.

## Docs build

`mdbook` was not installed in this environment, and the configured Cargo registry mirror
does not carry the `mdbook` crate, so `cargo install mdbook` fails. A prebuilt upstream
release binary (`mdbook v0.4.52`, x86_64-unknown-linux-gnu) was fetched instead and the
repository's existing md-book build was run:

```
mdbook build docs -d <tmpdir>
```

The build succeeded. The only warnings are pre-existing and unrelated to this change:
an invalid `paths` field in `docs/book.toml`, and the optional `linkcheck` backend
(`mdbook-linkcheck`) not being installed.

The rendered HTML was checked and contains exactly 3 corrected invocations in
`howto/learning-capture-claude-code.html` and 2 in `howto/learning-capture-opencode.html`,
with no uncorrected invocations.
