//! # Terraphim RLM
//!
//! Recursive Language Model (RLM) orchestration for Terraphim AI.
//!
//! This crate provides:
//! - Isolated code execution through pluggable backends (Docker, Apple
//!   Container, local; Firecracker VMs through `terraphim_rlm_firecracker`)
//! - Recursive LLM invocation from within VMs via HTTP bridge
//! - Knowledge graph validation of commands with configurable strictness
//! - Session management with VM affinity, snapshots, and extensions
//! - Dual budget system (tokens + time) for runaway prevention
//!
//! ## Architecture
//!
//! ```text
//! TerraphimRlm (public API)
//!     ├── SessionManager (VM affinity, context, snapshots, extensions)
//!     ├── QueryLoop (command parsing, execution, result handling)
//!     ├── BudgetTracker (token counting, time tracking, depth limits)
//!     └── KnowledgeGraphValidator (term matching, retry, strictness)
//!
//! ExecutionEnvironment trait
//!     ├── FirecrackerExecutor (full isolation; registry-only crate
//!     │                        terraphim_rlm_firecracker)
//!     ├── AppleContainerExecutor (macOS 26 / Apple silicon, one lightweight
//!     │                           Linux VM per container via the `container` CLI)
//!     ├── DockerExecutor (fallback, gVisor/runc)
//!     └── E2bExecutor (cloud option)
//! ```
//!
//! ## Example
//!
//! ```rust,no_run
//! use terraphim_rlm::{TerraphimRlm, RlmConfig};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let config = RlmConfig::default();
//!     let rlm = TerraphimRlm::new(config).await?;
//!
//!     // Create a session
//!     let session = rlm.create_session().await?;
//!
//!     // Execute Python code
//!     let result = rlm.execute_code(&session.id, "print('Hello, RLM!')").await?;
//!     println!("Output: {}", result.stdout);
//!
//!     // Execute bash command
//!     let result = rlm.execute_command(&session.id, "ls -la").await?;
//!     println!("Output: {}", result.stdout);
//!
//!     Ok(())
//! }
//! ```

// Core modules
pub mod config;
pub mod error;
pub mod native_diagnostics;
pub mod types;

/// Strict managed trusted remote jobs (not an execution backend).
#[cfg(feature = "managed-remote")]
pub mod managed_job;

// Execution environment abstraction
pub mod executor;

// Session and budget management (Phase 2)
pub mod budget;
pub mod llm_bridge;
pub mod session;

// Command parsing and query loop (Phase 4)
pub mod parser;
pub mod query_loop;

// RLM orchestration (Phase 5)
pub mod rlm;

// Trajectory logging (Phase 5)
pub mod logger;

// Event hooks for external agent capture (learning, security)
pub mod hooks;

// Knowledge graph validation (Phase 5)
#[cfg(feature = "kg-validation")]
pub mod validator;

// MCP tools (Phase 6)
#[cfg(feature = "mcp")]
pub mod mcp_tools;

// Remaining phases (to be implemented)
// pub mod preamble;
// pub mod autoscaler;
// pub mod dns_security;
// pub mod operations;
// pub mod mcp_errors;

// Re-exports for convenient access
pub use budget::BudgetTracker;
pub use config::{BackendType, KgStrictness, RlmConfig, SessionModel};
pub use error::RlmError;
pub use executor::{
    Capability, ExecutionContext, ExecutionEnvironment, ExecutionResult, LocalExecutor, SnapshotId,
    SshExecutor, ValidationResult,
};
pub use hooks::{ValidationEvent, emit_validation_event};
pub use llm_bridge::{LlmBridge, LlmBridgeConfig, QueryRequest, QueryResponse};
pub use logger::{TrajectoryEvent, TrajectoryLogger, TrajectoryLoggerConfig, read_trajectory_file};
#[cfg(feature = "mcp")]
pub use mcp_tools::{
    RlmBashResponse, RlmCodeResponse, RlmContextResponse, RlmMcpService, RlmQueryResponse,
    RlmSnapshotResponse,
};
pub use native_diagnostics::{
    Diagnosis, DiagnosisKind, MAX_NATIVE_FAILURE_EVIDENCE_BYTES, NativeFailureEvidence,
    NativeFailureEvidenceError, NativeFailureEvidenceInput, NativeVerdict, Probe, ProbeResult,
    RemediationSuggestion, StepName, StepNameError, ValidatedNativeFailureEvidence,
};
pub use parser::CommandParser;
pub use query_loop::{QueryLoop, QueryLoopConfig, QueryLoopResult, TerminationReason};
pub use rlm::{LlmQueryResult, SessionStatus, TerraphimRlm};
pub use session::{SessionManager, SessionStats};
pub use types::{
    BashCommand, BudgetStatus, Command, CommandHistory, LlmQuery, PythonCode, QueryMetadata,
    SessionId, SessionInfo, SessionState,
};
#[cfg(feature = "kg-validation")]
pub use validator::{
    KnowledgeGraphValidator, ValidationContext, ValidationResult as KgValidationResult,
    ValidatorConfig,
};

/// Crate version
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Default token budget (100K tokens)
pub const DEFAULT_TOKEN_BUDGET: u64 = 100_000;

/// Default time budget (5 minutes in milliseconds)
pub const DEFAULT_TIME_BUDGET_MS: u64 = 300_000;

/// Default max recursion depth
pub const DEFAULT_MAX_RECURSION_DEPTH: u32 = 10;

/// Default max snapshots per session
pub const DEFAULT_MAX_SNAPSHOTS_PER_SESSION: u32 = 10;

/// Default max inline output bytes before streaming to file (64KB)
pub const DEFAULT_MAX_INLINE_OUTPUT_BYTES: u64 = 65_536;

/// Default VM allocation timeout (500ms)
pub const VM_ALLOCATION_TIMEOUT_MS: u64 = 500;

/// Target boot time for VMs (2 seconds)
pub const TARGET_BOOT_TIME_MS: u64 = 2000;

/// Default DNS allowlist
pub const DEFAULT_DNS_ALLOWLIST: &[&str] = &["pypi.org", "github.com", "raw.githubusercontent.com"];
