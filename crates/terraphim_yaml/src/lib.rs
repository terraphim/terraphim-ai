//! YAML for Terraphim: the semantics of `serde_yaml` 0.9 on top of the
//! `saphyr` parser and emitter, with no unsafe code (#3678).
//!
//! `serde_yaml` is deprecated and pulls in `unsafe-libyaml`, a C-to-Rust
//! translation of libyaml that is unmaintained (RUSTSEC-2024-0449). This crate keeps the
//! behaviour that Terraphim's workflow, action and configuration readers
//! were written against, so those readers can move off `serde_yaml` with no
//! change in what they accept:
//!
//! - Scalars are resolved the way `serde_yaml` resolves them: YAML 1.2 core
//!   schema words only (`yes`, `on` and `y` stay strings), `0755` stays the
//!   string `"0755"`, `0o17` and `0x1A` are integers.
//! - Resolution depends on the target type, as in `serde_yaml`: deserialising
//!   into a `String` gives the scalar's text whatever it looks like, while a
//!   `bool` target accepts only `true`/`True`/`TRUE`/`false`/`False`/`FALSE`.
//! - A non-core tag such as `!Custom value` is an enum variant or a
//!   [`Value::Tagged`], never a plain scalar.
//! - Duplicate mapping keys are rejected.
//!
//! The scalar resolution and the deserialiser are ported from `serde_yaml`
//! 0.9.34 by David Tolnay (MIT OR Apache-2.0); the parser and emitter are
//! `saphyr` 0.4. Every place where behaviour is known to differ from
//! `serde_yaml` is listed in the crate's differential tests.

#![forbid(unsafe_code)]

mod de;
mod error;
mod load;
mod path;
mod scalar;
mod ser;
mod value;

pub use de::from_str;
pub use error::{Error, Result};
pub use ser::to_string;
pub use value::{Index, Mapping, Number, Sequence, Tag, TaggedValue, Value};
