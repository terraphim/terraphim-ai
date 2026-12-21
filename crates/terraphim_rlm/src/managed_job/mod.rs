//! Managed trusted remote jobs over a single pinned OpenSSH route.
//!
//! This API is deliberately separate from [`crate::executor::ExecutionEnvironment`].
//! It has no raw command operation and no local or alternate-backend fallback.

pub mod archive;
pub mod client;
pub mod config;
pub mod endpoint;
pub mod owned_dir;
pub mod protocol;
pub mod state;
pub mod supervisor;

pub use client::{ManagedJobClient, VerifiedCollection};
pub use config::{Authentication, LocalManagedConfig, RemoteManagedConfig};
pub use protocol::*;
