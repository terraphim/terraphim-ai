//! The server layer.
//!
//! The authority lives here, and only here. A module outside `server` cannot
//! name a privileged constructor, because the constructors that mint or verify
//! a capability token are private to this module.

pub mod authority;

pub use authority::{
    AuthorisedTool, AuthorityError, CapabilityAuthority, CapabilityPolicyGate, Clock, RootIssuer,
    SignedToken, SystemClock, TokenClaims, VerifiedPrincipal,
};
