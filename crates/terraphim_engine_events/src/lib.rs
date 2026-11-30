//! Deprecated compatibility facade for the TACP `EngineEvent` contract.
//!
//! Use [`protocol_engine_events`] directly in new code. This crate remains
//! for one release so existing consumers can retain their crate dependency
//! while receiving the canonical payload types and unchanged serde wire form.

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
