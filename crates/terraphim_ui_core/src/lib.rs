//! The behaviour core of the Terraphim UI SDK.
//!
//! This crate is the part of the UI SDK that needs no DOM and no browser: it
//! holds the document model, the edits over it, the wire format of a token,
//! the detection of knowledge-graph terms and the policy that decides when a
//! term is pinned. It builds for `wasm32-unknown-unknown` and for native
//! targets alike, so a browser editor, a desktop shell and a server share one
//! implementation.
//!
//! # The model
//!
//! A [`Value`] is a sequence of segments: typed text and pinned [`Token`]s.
//! Text counts its UTF-16 code units towards the length of the value, and
//! every token counts as one unit, so a host can put the caret on a token as
//! if it were one character.
//!
//! ```
//! use terraphim_ui_core::{Segment, Token, Value};
//!
//! let value: Value = vec![
//!     Segment::Text("a decision ".to_string()),
//!     Segment::Token(Token::new("t1", "concept", "decision", "decision")),
//! ];
//! assert_eq!(terraphim_ui_core::utf16_len_of(&value), 12);
//! ```
//!
//! # The pieces
//!
//! - [`edit`]: insert at a range, update a token, revert a token to its label
//!   text, remove, and pin a token over a range. Each edit returns the new
//!   value and a [`Change`](edit::Change) record.
//! - [`codec`]: the `[@label](type:value)` wire format, with the escaping
//!   rules that keep it lossless.
//! - [`detect`]: the knowledge-graph hits of a value, split into token
//!   candidates and decorations.
//! - [`pin`]: the auto-pin policy, a pure state machine over the value, the
//!   caret, the last character typed, the composing flag and the clock.
//! - [`action`]: the manifest of the user-visible actions, each with the
//!   capability the #3589 capability plane checks. It declares; it does not
//!   decide.
//!
//! # Example
//!
//! ```
//! use terraphim_ui_core::{PinInput, Segment, AutoPinPolicy, Value};
//!
//! let thesaurus = r#"{"name": "demo", "data": {
//!     "decision": {"id": 1, "nterm": "decision"},
//!     "choice": {"id": 1, "nterm": "decision"}
//! }}"#;
//! let engine = terraphim_lsp_core::KgEngine::from_json(thesaurus)?;
//!
//! let value: Value = vec![Segment::Text("a decision ".to_string())];
//! let mut policy = AutoPinPolicy::new(&engine);
//! let action = policy.on_input(PinInput {
//!     value: &value,
//!     caret: 11,
//!     last_char: Some(' '),
//!     composing: false,
//!     now_ms: 0,
//! });
//! assert!(action.is_some());
//! # Ok::<(), terraphim_lsp_core::CoreError>(())
//! ```

#![forbid(unsafe_code)]

pub mod action;
pub mod codec;
pub mod detect;
pub mod edit;
pub mod offset;
pub mod pin;
pub mod value;

pub use action::{ActionSpec, manifest};
pub use codec::{CodecError, decode_token, decode_value, encode_token, encode_value};
pub use detect::{Decoration, Detection, Hit, TokenCandidate, detect, hits};
pub use edit::{
    Change, EditError, EditOutcome, TokenUpdate, pin as pin_token, remove, revert_token,
    update_token,
};
pub use offset::{Utf16Range, utf16_len, utf16_to_byte};
pub use pin::{AutoPinPolicy, DEFAULT_REVERT_WINDOW_MS, PinAction, PinInput};
pub use value::{
    Segment, Token, TypedSpan, TypedView, Value, plain_text, segment_ranges, token_by_id,
    typed_view, utf16_len_of,
};
