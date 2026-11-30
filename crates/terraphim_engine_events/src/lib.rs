//! Deprecated compatibility facade for the TACP `EngineEvent` contract.
//!
//! Use [`protocol_engine_events`] directly in new code. This crate remains
//! for one release so existing consumers can retain their crate dependency
//! while receiving the canonical payload types and unchanged serde wire form.
//!
//! # API breaks from 0.1.0
//!
//! - [`TrustLevel`] is now [`protocol_engine_events::TrustLevel`], rather
//!   than `terraphim_types::shared_learning::TrustLevel`. Variants and serde
//!   form are unchanged, but the protocol type has no inherent methods and
//!   fewer traits. Lost: `as_str`, `weight`, `allows_wiki_sync`,
//!   `display_name`, `Default` (was `L1`), `Display`, `FromStr` and
//!   `PartialOrd` (ordered by weight). Gained: `Hash`.
//! - [`EngineEvent::message_type`] now returns `protocol_core::MessageType`,
//!   rather than `&str`.
//! - [`EngineEvent`] has additional protocol event variants. Exhaustive
//!   matches written for the four 0.1.0 evolution variants must add a wildcard
//!   arm or handle the new variants.
//! - The legacy `EVO_*_TYPE` constants are deprecated. Use `MessageType`
//!   values instead.
//!
//! Stable Rust does not permit deprecating a glob re-export. The crate-level
//! documentation and the shim-owned `EVO_*_TYPE` constants provide the
//! migration notice; new code should depend on `protocol-engine-events`.

/// Wire name of the `evo.propose` message type (TACP specification 5.1).
#[deprecated(note = "use protocol_engine_events::EngineEvent and MessageType instead")]
pub const EVO_PROPOSE_TYPE: &str = "evo.propose";
/// Wire name of the `evo.approve` message type (TACP specification 5.1).
#[deprecated(note = "use protocol_engine_events::EngineEvent and MessageType instead")]
pub const EVO_APPROVE_TYPE: &str = "evo.approve";
/// Wire name of the `evo.reject` message type (TACP specification 5.1).
#[deprecated(note = "use protocol_engine_events::EngineEvent and MessageType instead")]
pub const EVO_REJECT_TYPE: &str = "evo.reject";
/// Wire name of the `evo.applied` message type (TACP specification 5.1).
#[deprecated(note = "use protocol_engine_events::EngineEvent and MessageType instead")]
pub const EVO_APPLIED_TYPE: &str = "evo.applied";

/// The canonical engine-event types, retained under this deprecated crate
/// name for a single compatibility release.
#[deprecated(note = "use protocol_engine_events directly")]
pub use protocol_engine_events::*;
