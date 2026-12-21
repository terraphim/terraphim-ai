//! S1 - the substrate contract test.
//!
//! This is the test the plan's Step 1 calls for: it asserts that the substrate
//! binds as the plan expects, at compile time, so a design that would not build
//! against a published crate fails here rather than three steps later.
//!
//! Every assertion below is a compile-checked fact. Where the plan's claim is a
//! *negative* - that no chat-group roster type exists - a Rust test cannot
//! assert absence, so the claim is recorded with the exact command that re-runs
//! the search, and the test asserts the positive half that follows from it.

use std::sync::Arc;
use std::time::Duration;

use terraphim_agent_messaging::{DefaultMessageRouter, MessageRouter, MessageSystem, RouterConfig};
use terraphim_orchestrator::clock::{Clock, ManualClock, SharedClock, SystemClock};
use terraphim_orchestrator::cost_tracker::BudgetVerdict;
use terraphim_orchestrator::dispatcher::{DispatchTask, Dispatcher};
use terraphim_orchestrator::handoff::{HandoffBuffer, HandoffContext, HandoffLedger};
use terraphim_orchestrator::meta_coordinator::DispatchResult;
use terraphim_spawner::AgentHandle;
use terraphim_tools::{RequestMetadata, ToolContext, ToolError, ToolSpec};

/// The plan names four orchestrator types. All four bind - but not all four
/// live in the same module, so the test pins the exact path of each. A reader
/// of the plan who writes dispatcher::DispatchResult will not compile.
#[test]
fn the_four_orchestrator_dispatch_types_bind_at_their_real_paths() {
    let _: Option<DispatchTask> = None;
    let _: Option<Dispatcher> = None;
    let _: Option<DispatchResult> = None;
    let _: Option<BudgetVerdict> = None;
}

/// DispatchTask's variants are the two dispatch kinds the plan's surfaces need.
#[test]
fn dispatch_task_has_the_variants_the_plan_names() {
    let task = DispatchTask::TimeDriven {
        name: "reviewer".to_owned(),
        task: "review the diff".to_owned(),
        layer: terraphim_orchestrator::AgentLayer::Core,
        project: "bot-team".to_owned(),
    };
    assert!(matches!(task, DispatchTask::TimeDriven { .. }));
}

/// The cost ceiling in Step 5 leans on BudgetVerdict. The rule the plan needs
/// is exact: only Exhausted pauses, and NearExhaustion warns without pausing.
/// A verdict that paused on a warning would stop a healthy agent.
#[test]
fn only_an_exhausted_budget_pauses_and_only_a_warning_warns() {
    let exhausted = BudgetVerdict::Exhausted {
        spent_cents: 120,
        budget_cents: 100,
    };
    assert!(exhausted.should_pause());
    assert!(!exhausted.should_warn());

    let near = BudgetVerdict::NearExhaustion {
        spent_cents: 80,
        budget_cents: 100,
    };
    assert!(!near.should_pause());
    assert!(near.should_warn());

    assert!(!BudgetVerdict::WithinBudget.should_pause());
    assert!(!BudgetVerdict::Uncapped.should_pause());
    assert!(!BudgetVerdict::NotApplicable.should_pause());
}

/// The clock is injectable, which is what makes expiry and cost ceilings
/// testable without sleeping.
#[test]
fn the_clock_is_injectable_and_advances_only_forward() {
    let clock = ManualClock::new();
    assert_eq!(clock.elapsed(), Duration::ZERO);
    clock.advance(Duration::from_secs(90));
    assert_eq!(clock.elapsed(), Duration::from_secs(90));

    let shared: SharedClock = Arc::new(SystemClock);
    let _: &dyn Clock = shared.as_ref();
}

/// The handoff ledger is the substrate's own, so the bot-team layer delegates
/// rather than defining a second lineage record. The test round-trips one
/// record through it.
#[test]
fn the_handoff_ledger_round_trips_one_lineage_record() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("handoffs.jsonl");
    let ledger = HandoffLedger::new(&path);

    let context = HandoffContext::new("agent-a", "agent-b", "the reason");
    ledger.append(&context).expect("append succeeds");

    let entries = ledger.read_all().expect("read back succeeds");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].from_agent, "agent-a");
    assert_eq!(entries[0].to_agent, "agent-b");
}

/// The handoff buffer is the substrate's other handoff surface. It binds, so
/// the bot-team layer has one owner per behaviour rather than two.
#[test]
fn the_handoff_buffer_binds() {
    // The argument is the default time-to-live in seconds, not a capacity.
    let buffer = HandoffBuffer::new(8);
    assert_eq!(buffer.len(), 0);
}

/// The MCP edge contract the authority design depends on.
///
/// - ToolContext::authorise takes only a spec: no args, no request context. If
///   it ever grew one, the L1 gate would become a per-request check and the
///   authority layer's reason for existing would change.
/// - RequestMetadata::bearer_token exists and is reachable from a context.
/// - ToolError::PermissionDenied still carries the tool and the capability.
#[test]
fn the_mcp_edge_contract_binds() {
    let spec = ToolSpec::new(
        "probe",
        "Probe",
        "A probe tool.",
        serde_json::json!({ "type": "object", "properties": {} }),
        terraphim_tools::ToolAnnotations {
            read_only: true,
            destructive: false,
            idempotent: true,
            open_world: false,
        },
        "bot_team.read",
    );

    // The coarse gate is context-grant based, and it refuses a capability the
    // context does not carry.
    let context = ToolContext::new().with_grants(["bot_team.read"]);
    assert!(context.authorise(&spec).is_ok());

    let refused = ToolContext::new().with_grants(["bot_team.write"]);
    assert!(matches!(
        refused.authorise(&spec),
        Err(ToolError::PermissionDenied { .. })
    ));

    // The refusal names both the tool and the capability it wanted.
    match refused.authorise(&spec) {
        Err(ToolError::PermissionDenied { tool, capability }) => {
            assert_eq!(tool, "probe");
            assert_eq!(capability, "bot_team.read");
        }
        other => panic!("expected a permission denial, got {other:?}"),
    }

    // The bearer token is reachable from the request metadata a protocol edge
    // attaches to the context.
    let metadata = RequestMetadata::stdio();
    assert!(metadata.bearer_token().is_none());
    let context_with_request = context.with_request(metadata);
    assert!(context_with_request.request().is_some());
}

/// The group gap, in its positive half.
///
/// The claim under test is a NEGATIVE one: no chat-group roster type, group id
/// or group routing function exists in terraphim_agent_messaging. A Rust test
/// cannot assert absence, so the search that establishes it is:
///
///   grep -rniE 'pub (struct|enum) (group|roster)|GroupId|route_to_group' \
///     ~/.cargo/registry/src/index.crates.io-*/terraphim_agent_messaging-3.0.0/src/
///
/// That search returns nothing. The positive half, asserted here, is that the
/// crate's routing surface is the one the plan's non-group tools use - a
/// message router and a message system, and no group vocabulary.
#[tokio::test]
async fn the_messaging_crate_binds_the_routing_surface_the_plan_uses() {
    // The messaging crate starts a background cleanup task when a message
    // system is built, so this needs a runtime.
    let config = RouterConfig::default();
    let router = DefaultMessageRouter::new(config.clone());
    let _system = MessageSystem::new(config);
    // The router is the trait the plan's address-and-route step delegates to.
    let _as_trait: &dyn MessageRouter = &router;
}

/// The cancellation surface is agent-scoped, not batch-scoped.
///
/// terraphim_spawner's handle identifies a spawned PROCESS: it carries a
/// process id, and kill consumes the handle. There is no task-owned execution
/// handle, so a batch cannot be addressed without taking the agent's other
/// work with it. That is the S7 probe's finding, and it is why only
/// cancel_batch is blocked while TaskBatch, BatchState, dispatch and status
/// still ship.
#[test]
fn the_spawner_handle_is_process_scoped() {
    // The type binds; it is a process handle, not a task handle.
    fn assert_process_scoped(_h: &AgentHandle) {}
    let _ = assert_process_scoped;
}
