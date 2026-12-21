//! `terraphim_bot_team` - the bot-team capability surface for Terraphim.
//!
//! This crate carries three things, in dependency order:
//!
//! 1. **The contract** - [`manifest`] holds the 21-tool surface as
//!    machine-readable tool specs, so the tool inventory is checkable without a
//!    running server.
//! 2. **The authority** - [`server::authority`] holds the unforgeable
//!    capability-token layer: the A1 gate. No side-effecting tool runs without
//!    a token that proves the caller's grants.
//! 3. **The controls** - the six Grok Bot-inspired cues.
//!
//! The crate is deliberately usable as a **library only**. The server assembly
//! and the reference binary are a later step; the manifest and the authority
//! layer are what the structural parity gate needs, and they need no binary.

pub mod manifest;
pub mod server;

pub use manifest::{
    BOT_TEAM_CAPABILITIES, TOOL_MANIFEST, TOOL_MANIFEST_NAMES, TOOL_NAMES, ToolClass, capability,
    tool_class,
};
pub use server::authority::{
    AuthorisedTool, AuthorityError, CapabilityAuthority, CapabilityPolicyGate, Clock, RootIssuer,
    SignedToken, SystemClock, TokenClaims, VerifiedPrincipal,
};
