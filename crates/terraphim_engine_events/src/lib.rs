//! Deprecated compatibility types for the TACP `EngineEvent` contract.
//!
//! New code should use [`protocol_engine_events`] directly. This crate keeps
//! legacy Terraphim type identities for one release and converts them without
//! changing the JSON wire format.

#![allow(deprecated)]

use serde::{Deserialize, Serialize};

/// The original shared-learning trust ladder, retained with its exact type identity.
#[deprecated(note = "use protocol_engine_events::TrustLevel directly")]
pub use terraphim_types::shared_learning::TrustLevel;

/// Convert the legacy shared-learning ladder to the protocol-owned ladder.
/// A trait implementation is impossible because both types are external.
#[deprecated(note = "use protocol_engine_events::TrustLevel directly")]
#[must_use]
pub const fn trust_level_into_protocol(value: TrustLevel) -> protocol_engine_events::TrustLevel {
    match value {
        TrustLevel::L0 => protocol_engine_events::TrustLevel::L0,
        TrustLevel::L1 => protocol_engine_events::TrustLevel::L1,
        TrustLevel::L2 => protocol_engine_events::TrustLevel::L2,
        TrustLevel::L3 => protocol_engine_events::TrustLevel::L3,
    }
}

/// Convert the protocol-owned ladder back to the legacy shared-learning ladder.
#[deprecated(note = "use protocol_engine_events::TrustLevel directly")]
#[must_use]
pub const fn trust_level_from_protocol(value: protocol_engine_events::TrustLevel) -> TrustLevel {
    match value {
        protocol_engine_events::TrustLevel::L0 => TrustLevel::L0,
        protocol_engine_events::TrustLevel::L1 => TrustLevel::L1,
        protocol_engine_events::TrustLevel::L2 => TrustLevel::L2,
        protocol_engine_events::TrustLevel::L3 => TrustLevel::L3,
    }
}

#[deprecated(note = "use protocol_engine_events::EngineEvent and MessageType instead")]
pub const EVO_PROPOSE_TYPE: &str = "evo.propose";
#[deprecated(note = "use protocol_engine_events::EngineEvent and MessageType instead")]
pub const EVO_APPROVE_TYPE: &str = "evo.approve";
#[deprecated(note = "use protocol_engine_events::EngineEvent and MessageType instead")]
pub const EVO_REJECT_TYPE: &str = "evo.reject";
#[deprecated(note = "use protocol_engine_events::EngineEvent and MessageType instead")]
pub const EVO_APPLIED_TYPE: &str = "evo.applied";

#[deprecated(note = "use protocol_engine_events::EngineEvent directly")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineEvent {
    Text {
        text: String,
    },
    Thought {
        text: String,
    },
    ToolCallStart {
        id: String,
        title: String,
        kind: ToolKind,
    },
    ToolCallOutput {
        id: String,
        output: String,
    },
    PermissionRequest {
        id: String,
        description: String,
        options: Vec<PermissionOption>,
    },
    PermissionResolved {
        id: String,
        decision: PermissionDecision,
    },
    Done {
        reason: StopReason,
    },
    Error {
        message: String,
    },
    MessageStart {
        id: String,
        role: String,
    },
    MessageDelta {
        id: String,
        text: String,
    },
    MessageEnd {
        id: String,
    },
    ReasoningDelta {
        text: String,
    },
    SystemNote {
        text: String,
    },
    SessionOpened {
        session_id: String,
    },
    SessionResumed {
        session_id: String,
    },
    ToolCallRequested {
        id: String,
        title: String,
    },
    ToolCallRunning {
        id: String,
    },
    ToolCallDone {
        id: String,
        output: String,
    },
    ToolCallFailed {
        id: String,
        message: String,
        stack: Option<String>,
    },
    ToolCallDenied {
        id: String,
        reason: String,
    },
    SubagentStart {
        id: String,
        title: String,
    },
    SubagentEnd {
        id: String,
        outcome: String,
    },
    TaskUpdate {
        id: String,
        status: String,
        title: String,
    },
    PlanUpdate {
        steps: Vec<String>,
    },
    SourceCited {
        uri: String,
        span: Option<SourceSpan>,
    },
    ArtifactCreated {
        uri: String,
        title: String,
        mime_type: Option<String>,
    },
    FilesChanged {
        paths: Vec<String>,
    },
    CommandOutputDelta {
        command_id: String,
        output: String,
    },
    SandboxRun {
        id: String,
        status: String,
    },
    TestRunSummary {
        command: String,
        passed: u32,
        failed: u32,
    },
    CommitCreated {
        id: String,
        summary: String,
    },
    DependencyChanged {
        name: String,
        version: String,
    },
    ImageGenerated {
        uri: String,
        prompt: String,
    },
    UsageUpdate {
        input_tokens: u64,
        output_tokens: u64,
    },
    CheckpointCreated {
        id: String,
    },
    CheckpointRestored {
        id: String,
    },
    MessageRegenerated {
        id: String,
    },
    #[serde(rename = "evo.propose")]
    EvolutionProposed(EvolutionPropose),
    #[serde(rename = "evo.approve")]
    EvolutionApproved(EvolutionApprove),
    #[serde(rename = "evo.reject")]
    EvolutionRejected(EvolutionReject),
    #[serde(rename = "evo.applied")]
    EvolutionApplied(EvolutionApplied),
}
impl EngineEvent {
    #[must_use]
    pub const fn message_type(&self) -> &'static str {
        match self {
            Self::EvolutionProposed(_) => EVO_PROPOSE_TYPE,
            Self::EvolutionApproved(_) => EVO_APPROVE_TYPE,
            Self::EvolutionRejected(_) => EVO_REJECT_TYPE,
            Self::EvolutionApplied(_) => EVO_APPLIED_TYPE,
            _ => "acp.session.update",
        }
    }
}

macro_rules! compat_type {
    ($item:item) => {
        #[deprecated(note = "use protocol_engine_events directly")]
        $item
    };
}
compat_type!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ToolKind {
        Read,
        Edit,
        Execute,
        Search,
        Other,
    }
);
compat_type!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum StopReason {
        EndTurn,
        Cancelled,
        MaxTokens,
        Refusal,
    }
);
compat_type!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum PermissionOptionKind {
        AllowOnce,
        AllowAlways,
        RejectOnce,
        RejectAlways,
    }
);
compat_type!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum PermissionDecision {
        Allowed,
        Rejected,
        Cancelled,
    }
);
compat_type!(
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PermissionOption {
        pub id: String,
        pub label: String,
        pub kind: PermissionOptionKind,
    }
);
compat_type!(
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SourceSpan {
        pub start: u32,
        pub end: u32,
    }
);
compat_type!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum TargetKind {
        Memory,
        Behaviour,
        Skill,
        Tool,
    }
);
compat_type!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Disposition {
        AllowOnce,
        AllowAlways,
        Reject,
        RejectAlways,
    }
);
compat_type!(
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct EvolutionPropose {
        pub signature: String,
        pub target_kind: TargetKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub target_ref: Option<String>,
        pub content: String,
        pub trust_level: TrustLevel,
    }
);
impl EvolutionPropose {
    #[must_use]
    pub const fn is_behaviour_governing(&self) -> bool {
        matches!(self.target_kind, TargetKind::Behaviour)
    }
}
compat_type!(
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct EvolutionApprove {
        pub signature: String,
        pub target_kind: TargetKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub target_ref: Option<String>,
        pub trust_level: TrustLevel,
        pub disposition: Disposition,
    }
);
compat_type!(
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct EvolutionReject {
        pub signature: String,
        pub target_kind: TargetKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub target_ref: Option<String>,
        pub trust_level: TrustLevel,
        pub disposition: Disposition,
    }
);
compat_type!(
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct EvolutionApplied {
        signature: String,
        target_kind: TargetKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        target_ref: Option<String>,
        trust_level: TrustLevel,
        #[serde(skip_serializing_if = "Option::is_none")]
        verify: Option<String>,
        audit_ref: String,
    }
);
impl EvolutionApplied {
    #[must_use]
    pub fn from_approval(
        approval: &EvolutionApprove,
        verify: Option<String>,
        audit_ref: String,
    ) -> Self {
        Self {
            signature: approval.signature.clone(),
            target_kind: approval.target_kind,
            target_ref: approval.target_ref.clone(),
            trust_level: approval.trust_level,
            verify,
            audit_ref,
        }
    }
    #[must_use]
    pub fn signature(&self) -> &str {
        &self.signature
    }
    #[must_use]
    pub const fn target_kind(&self) -> TargetKind {
        self.target_kind
    }
    #[must_use]
    pub fn target_ref(&self) -> Option<&str> {
        self.target_ref.as_deref()
    }
    #[must_use]
    pub const fn trust_level(&self) -> TrustLevel {
        self.trust_level
    }
    #[must_use]
    pub fn verify(&self) -> Option<&str> {
        self.verify.as_deref()
    }
    #[must_use]
    pub fn audit_ref(&self) -> &str {
        &self.audit_ref
    }
}

// Both contracts deliberately share a serde schema. This preserves every
// field and exact discriminator while retaining legacy `TrustLevel` identity.
macro_rules! serde_conversions {
    ($legacy:ty, $canonical:ty) => {
        impl From<$legacy> for $canonical {
            fn from(value: $legacy) -> Self {
                serde_json::from_value(
                    serde_json::to_value(value).expect("compatibility types always serialise"),
                )
                .expect("compatibility schemas are identical")
            }
        }
        impl From<$canonical> for $legacy {
            fn from(value: $canonical) -> Self {
                serde_json::from_value(
                    serde_json::to_value(value).expect("protocol types always serialise"),
                )
                .expect("compatibility schemas are identical")
            }
        }
    };
}
serde_conversions!(EngineEvent, protocol_engine_events::EngineEvent);
serde_conversions!(ToolKind, protocol_engine_events::ToolKind);
serde_conversions!(StopReason, protocol_engine_events::StopReason);
serde_conversions!(
    PermissionOptionKind,
    protocol_engine_events::PermissionOptionKind
);
serde_conversions!(
    PermissionDecision,
    protocol_engine_events::PermissionDecision
);
serde_conversions!(PermissionOption, protocol_engine_events::PermissionOption);
serde_conversions!(SourceSpan, protocol_engine_events::SourceSpan);
serde_conversions!(TargetKind, protocol_engine_events::TargetKind);
serde_conversions!(Disposition, protocol_engine_events::Disposition);
serde_conversions!(EvolutionPropose, protocol_engine_events::EvolutionPropose);
serde_conversions!(EvolutionApprove, protocol_engine_events::EvolutionApprove);
serde_conversions!(EvolutionReject, protocol_engine_events::EvolutionReject);
serde_conversions!(EvolutionApplied, protocol_engine_events::EvolutionApplied);
