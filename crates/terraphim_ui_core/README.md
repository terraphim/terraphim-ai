# terraphim_ui_core

The behaviour core of the Terraphim UI SDK: no DOM, no browser, no async
runtime. It holds the document model of a Terraphim editor, the edits over it,
the wire format of a token, the detection of knowledge-graph terms and the
policy that decides when a term is pinned. It builds for
`wasm32-unknown-unknown` and for native targets alike, so a browser editor, a
desktop shell and a server share one implementation.

## The model

A `Value` is a sequence of segments: typed text and pinned `Token`s. Text
counts its UTF-16 code units towards the length of the value, and every token
counts as one unit, so a host can put the caret on a token as if it were one
character.

```rust
use terraphim_ui_core::{Segment, Token, Value};

let value: Value = vec![
    Segment::Text("a decision ".to_string()),
    Segment::Token(Token::new("t1", "concept", "decision", "decision")),
];
assert_eq!(terraphim_ui_core::utf16_len_of(&value), 12);
```

A token is `{type, value, label, data}` plus a session `id`. In Rust the
type is the field `token_type`, because `type` is a keyword; its serde form
is `type`, as is the `type` of a `TokenUpdate` and of the `update_token`
change record:

```json
{"id": "t1", "type": "concept", "value": "decision", "label": "decision", "data": null}
```

`type`, `value` and `label` are required; `id` and `data` may be absent. An
unknown field is an error on `Token`, `TokenUpdate` and `Change`, so a
misspelt or renamed field (`kind`, say) is rejected rather than read as an
empty string. The old name `kind` is not accepted as an alias: nothing has
shipped with it.

## The pieces

- `edit`: insert at a range, update a token, revert a token to its label text,
  remove, and pin a token over a range. Each edit returns the new value and a
  `Change` record.
- `codec`: the `[@label](type:value)` wire format.
- `detect`: the knowledge-graph hits of a value, split into token candidates
  and decorations, over `terraphim_lsp_core::KgEngine`.
- `pin`: the auto-pin policy, a pure state machine over the value, the caret,
  the last character typed, the composing flag and the clock.
- `action`: the manifest of the user-visible actions (insert token, pin,
  revert, update, remove, submit). Each names the capability the #3589
  capability plane checks, under the `terraphim.ui.` prefix, and says whether
  it is destructive. The manifest declares; it does not decide. #3589 has not
  confirmed the capability names yet.

Detection analyses each text segment on its own: a token is a hard boundary,
so no hit crosses one, and a hit after a token is placed past it.

## The wire format

A token is written as `[@label](type:value)`. Each field escapes the
delimiter that would otherwise end it, and the backslash itself:

| Field | Escaped |
|---|---|
| label | `\` and `]` |
| type | `\` and `:` |
| value | `\` and `)` |
| text outside a token | `\` and `[` |

The escaping is lossless for every string, including labels with brackets,
parentheses, non-ASCII text and characters outside the Basic Multilingual
Plane. The token's id and payload are not part of the wire form: they belong
to the session, not to the text. A host that must keep them uses the serde
form of `Value`, which carries every field.

## The auto-pin policy

- A concept match is pinned when one or two non-letter characters follow it
  at the caret. The limit counts characters (Unicode scalar values), not
  UTF-16 units: an emoji outside the Basic Multilingual Plane is one
  character, though it spans two units of the value. The match, those
  characters and the caret must lie in one text segment: a pinned token
  between them ends the word.
- Nothing is pinned while an input method editor is composing.
- A pin can be taken back within the revert window (2500 milliseconds by
  default) with the Escape key, or at any time by undoing. Either way the
  label becomes plain text again and the concept joins the reverted set.
- A concept in the reverted set is not pinned again while its text remains in
  the value. Once the text is gone, the concept may be pinned again.
- A pin offers a token with a generated id of the form `pin-N` that no token
  of the value carries yet. A host with its own ids may replace it before
  applying the pin and report the new id with
  `AutoPinPolicy::set_last_pin_id`, so Escape and undo still find the token.

Token ids name exactly one token of a value. `edit::pin` refuses an id that a
token outside the pinned range already carries, and `edit::update_token` and
`edit::revert_token` report an id carried by more than one token rather than
pick one by position. The empty id, which tokens decoded from the wire form
carry, names no token and may repeat.

## Building and testing

```bash
cargo build -p terraphim_ui_core
cargo build -p terraphim_ui_core --target wasm32-unknown-unknown
cargo test -p terraphim_ui_core
cargo clippy -p terraphim_ui_core --all-targets -- -D warnings
```

The tests read the real Engineering role thesaurus of this repository,
`terraphim_server/fixtures/thesaurus_Default.json`. Nothing is mocked.
