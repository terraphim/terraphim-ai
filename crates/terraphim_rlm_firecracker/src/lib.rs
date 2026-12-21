//! Firecracker microVM execution backend for `terraphim_rlm`.
//!
//! [`FirecrackerExecutor`] implements `terraphim_rlm`'s
//! [`ExecutionEnvironment`](terraphim_rlm::executor::ExecutionEnvironment)
//! trait with full VM isolation. It lives in its own crate because its
//! `fcctl-core` and `terraphim-firecracker` dependencies are published only to
//! the private `terraphim` registry, while `terraphim_rlm` is published to
//! crates.io (terraphim-ai#3720).
//!
//! `terraphim_rlm::executor::select_executor` (and so `TerraphimRlm::new`) no
//! longer selects Firecracker. Construct the executor here and inject it:
//!
//! ```rust,no_run
//! use terraphim_rlm::executor::{ExecutionEnvironment, build_validator_for_executor};
//! use terraphim_rlm::{RlmConfig, TerraphimRlm};
//! use terraphim_rlm_firecracker::FirecrackerExecutor;
//!
//! # async fn run() -> Result<(), terraphim_rlm::RlmError> {
//! let config = RlmConfig::default();
//! let executor =
//!     FirecrackerExecutor::new(config.clone(), build_validator_for_executor(&config))?;
//! executor.initialize().await?;
//! let rlm = TerraphimRlm::with_executor(config, executor)?;
//! # let _ = rlm;
//! # Ok(())
//! # }
//! ```
//!
//! ## Requirements
//!
//! - Linux with KVM support (`/dev/kvm` must exist)
//! - Firecracker binary installed
//! - VM kernel and rootfs images

mod executor;

pub use executor::FirecrackerExecutor;
