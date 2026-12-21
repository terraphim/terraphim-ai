# S1 findings - the substrate contract, recorded

> **Update 2026-12-20 (terraphim-ai#3823).** The crate moved from
> `terraphim-agents` to `terraphim-ai`, where it is a member of the root
> workspace. Its Terraphim dependencies are now `=3.0.0` from crates.io, which
> resolve to one copy of each type, so the separate workspace and the
> `[patch.crates-io]` block that section 1 describes are gone. The text below
> records the state on 2026-12-17.
>
> Against 3.0.0: the group search in section 3 still returns nothing, and
> `AgentHandle::kill` in section 4 still consumes the handle.
> `terraphim_persistence` 3.0.0 removed the `compression` module, so the test
> that pinned it and the dependency are gone. Section 5's finding holds: no
> substrate crate owns conversation compaction.

Step 1 of the implementation plan. Every line below is established by the
compile-checked assertions in `tests/contract.rs` or by a search whose command
is given. Nothing here is read off the prose.

## 1. The plan's dependency pins do not resolve in `terraphim-agents`

**Finding: the pinned set cannot be built inside the target workspace.**

`terraphim_tools` 0.3.1 and `terraphim_mcp` 0.3.1 both require
`terraphim_automata >= 1.21.0` and `terraphim_types >= 1.21.0` from the
Terraphim registry. The `terraphim-agents` workspace carries a load-bearing
`[patch.terraphim]` block that pins those two to `= 1.20.4` on crates.io, so
the patch cannot satisfy the requirement. Cargo then resolves **two copies** of
`terraphim_types` and the build fails with `E0308` inside
`terraphim_alternatives`:

```
error[E0308]: mismatched types
  --> terraphim_alternatives-0.2.0/src/synonyms.rs:61:50
note: there are multiple different versions of crate `terraphim_types`
```

The workspace's own comment records that this block is load-bearing: removing
or narrowing it produces 14, 4 and then 1 type-identity error as the failure
moves down the dependency chain. It was therefore not touched.

**Decision.** `terraphim_bot_team` is its **own workspace**, with its own
`[patch.crates-io]` that redirects the crates.io copies of the terraphim crates
onto the Terraphim registry, so every terraphim type in the graph is one type.
The crate keeps its directory inside `terraphim-agents/crates/` but is not a
member of the parent workspace. The cost is that the parent workspace cannot
depend on this crate without the same patch work; the benefit is that the
parent's thirteen crates are untouched.

**Versions actually resolved** (from `Cargo.lock`): `terraphim_tools` 0.3.1,
`terraphim_mcp` 0.3.1, `terraphim_orchestrator` 2.2.0, `terraphim_agent_*`
1.19.2, `terraphim_persistence` 1.23.1, `terraphim_spawner` 1.23.1.
`rmcp` resolves to **3.12**, not the 0.9.1 the plan's evidence cites: the
published `terraphim_mcp` 0.3.1 requires rmcp 3.12, and 0.9.1 cannot be
co-resolved with it.

## 2. The four orchestrator types bind - but not from one module

The plan names `DispatchTask`, `DispatchResult`, `BudgetVerdict` and
`Dispatcher`. All four bind. Their real homes are:

| Type | Module |
|---|---|
| `DispatchTask`, `Dispatcher` | `terraphim_orchestrator::dispatcher` |
| `DispatchResult` | `terraphim_orchestrator::meta_coordinator` |
| `BudgetVerdict` | `terraphim_orchestrator::cost_tracker` |

**Consequence.** A reader who writes `dispatcher::DispatchResult` will not
compile. The contract test pins each type at its real path.

`BudgetVerdict` carries five variants - `Uncapped`, `WithinBudget`,
`NearExhaustion`, `Exhausted`, `NotApplicable` - and only `Exhausted` pauses
(`should_pause`), only `NearExhaustion` warns (`should_warn`). The cost ceiling
in Step 5 leans on exactly that distinction, so the test asserts it.

## 3. The group gap is confirmed as a search result

`terraphim_agent_messaging` 1.19.2 exposes **no** chat-group roster type, no
group id and no group routing function:

```
grep -rniE 'pub (struct|enum) (group|roster)|GroupId|route_to_group' \
  ~/.cargo/registry/src/git.terraphim.cloud-*/terraphim_agent_messaging-1.19.2/src/
```

returns nothing. The crate's routing surface is `RouterConfig`, `RouterStats`,
`MessageRouter`, `DefaultMessageRouter` and `MessageSystem` - a message router,
not a group.

**Finding.** The group surface is a **confirmed gap**: the bot-team layer must
build it, and the plan's Step 2 (S6) is funded. Note that the plan's evidence
recorded this as "found by name" rather than as absence; this is the same
result, and it is what a re-runnable search can support.

## 4. The cancellation surface is agent-scoped, not batch-scoped

`terraphim_spawner` 1.23.1's `AgentHandle` identifies a spawned **process**:
it carries a `process_id`, and `kill` consumes the handle. There is no
task-owned execution handle, and no per-batch one.

**Finding.** The S7 probe's answer is **negative**: the substrate exposes
agent-scoped cancellation only. Therefore:

- `cancel_batch` is **blocked** - a batch cannot be addressed without taking the
  agent's other work with it.
- `TaskBatch`, `BatchState`, dispatch and status are **not** blocked. They are
  ordinary batch state over the dispatch surface, and they ship in Step 6.

This is the resolution of the defect the deep lane named in the Revision 79
panel round: the plan had said a negative probe withholds `TaskBatch` and
`BatchState`, while its own dependency graph said batch dispatch and status
proceed. Only the cancellation is withheld.

## 5. No crate owns conversation compaction

`terraphim_persistence::compression` exposes exactly two functions,
`maybe_compress` and `maybe_decompress`, and they are **byte-level**
compression, not a conversation compaction or summarisation entry point. No
other substrate crate offers one.

**Finding.** The bot-team layer **owns** the conversation size cue, and the
parity matrix records that single owner. The alternative - two owners - is
refused.

## 6. The clock and the handoff ledger bind as the plan assumes

`terraphim_orchestrator::clock` exposes `Clock`, `SharedClock`, `SystemClock`
and `ManualClock`; `ManualClock::advance` moves time forward and `elapsed`
reports the offset, so expiry and cost ceilings are testable without sleeping.
`terraphim_orchestrator::handoff` exposes `HandoffContext`, `HandoffBuffer` and
`HandoffLedger`, and the ledger round-trips one lineage record through a file.

**Finding.** The plan's reuse assumption holds. The bot-team layer delegates
both, so there is one owner per behaviour.

## 7. The MCP edge contract binds as the plan assumes

- `ToolContext::authorise` takes **only** a spec - no args, no request context.
  The L1 gate stays coarse, which is why the authority layer exists.
- `RequestMetadata::bearer_token()` exists and is reachable from a context.
- `ToolError::PermissionDenied { tool, capability }` still carries both.

**Finding.** The authority design's dependencies hold against the published
`terraphim_tools` 0.3.1.

## What this changes in the plan

| Plan text | Change |
|---|---|
| Step 4's funded deliverable | Only `cancel_batch` is blocked by a negative S7 probe; `TaskBatch`, `BatchState`, dispatch and status still ship in Step 6. |
| The dependency pins | The crate builds in its own workspace; the pins are provisional until the workspace's patch block moves. `rmcp` is 3.12, not 0.9.1. |
| Step 2 (S6) | Confirmed gap: the group surface must be built, so S6's two days are spent. |
| Step 5's conversation size cue | The bot-team layer is the single owner. |
