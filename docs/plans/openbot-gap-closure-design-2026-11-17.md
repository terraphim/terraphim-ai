# Implementation Plan: Closing the OpenBot Capability Gap in Terraphim

> **Repository edition, 7 December 2026.** Kairo wrote the original November report. This edition corrects storage, routes and OpenBot product attribution and records [the owner’s grant decisions](https://git.terraphim.cloud/terraphim/terraphim-ai/issues/3590#issuecomment-128853). A separate explicit approval may permit one named task once in a denied repository. Other tasks remain denied, and the same task is denied after use. Without an underlying denial, an ordinary approval expires when its chat ends. Revoking a chat or repository grant ends permission inherited from that grant. An independently approved one-use task stays usable until consumed. No general precedence hierarchy or behaviour for already-running actions was decided.

**Status**: Design recorded on 17 November. The repository edition reconciles superseded SQL instructions with the recorded KV decision. See [the programme epic](https://git.terraphim.cloud/terraphim/terraphim-ai/issues/3585) for current delivery status.
**Research Doc**: [openbot-gap-closure-research-2026-11-17.md](openbot-gap-closure-research-2026-11-17.md)
**Author**: Kairo (Terraphim)
**Date**: 2026-11-17
**Phase**: 2 of disciplined development (disciplined-design)
**Estimated Effort**: 4 phases, ~14–18 engineer-weeks

---

## Decisions taken (2026-11-17)

Eight research questions were answered on 17 November. Q5 was recorded as an assumption pending confirmation.

| # | Decision |
|---|-----------|
| Q1 | The durable execution core is a **new crate `terraphim_execution` in `terraphim-ai`**, using the **OpenDAL KV one-document-per-execution idiom** (TinyClaw's `CronStore` pattern) plus **`terraphim_lockfile`'s flock lease**. One write commits an execution's state and its event log together — no SQL transaction, no new dependency, no schema. |
| Q2 | Workspace-domain entities are KV documents. The authentication service uses SQL. Create a non-authorising pending membership, confirm the authentication-side mutation, then publish the confirmed membership in KV under its version guard. For removal, mark the KV membership denied before removing it in authentication. Persist the intent, reconcile interrupted operations idempotently and never expose a pending or revoked membership to workspace reads. |
| Q3 | **Single-node for v1**, with the document shape carrying takeover from day one (`owner` + `generation`); only the lease changes when multi-node arrives. |
| Q4 | **ADF stays TOML.** The workspace projects bot documents → TOML and reads TOML back; the orchestrator's config loader is not rewritten. A hand-edited TOML wins over a stale projection. |
| Q5 | See [the owner’s grant decisions](https://git.terraphim.cloud/terraphim/terraphim-ai/issues/3590#issuecomment-128853). A separate explicit approval may permit one named task once in a denied repository. Other tasks remain denied, and the same task is denied after use. Without an underlying denial, an ordinary approval expires when its chat ends. Revoking a chat or repository grant ends permission inherited from that grant. An independently approved one-use task stays usable until consumed. No general precedence hierarchy or behaviour for already-running actions was decided. |
| Q6 | **Terraphim-native `/workspace/...` paths**, not OpenBot's `/v1`. Terraphim uses its own paths and the grant behaviour recorded in Q5. |
| Q7 | **No Redis.** A SQLite/in-memory session-store shim lives in `terraphim_server`; the upstream `SessionStore` trait is better-auth-rust #10. |
| Q8 | **SQLite only for v1.** The server **refuses a Postgres URL at startup** with a clear message rather than accepting it and panicking on first write. |
| Q9 | **SCIM is not mounted** until its token is organisation-bound and a provisioning role is required. `auth_router` merges it unconditionally, so the routes must also become excludable. |

**The net effect**: one storage idiom for the whole workspace, no new external dependency, no schema, no migration discipline, and no loss of the single-binary self-hosting position that is Terraphim's structural advantage over OpenBot.

---

## Overview

### Summary

Turn Terraphim from a single-tenant semantic toolkit into a **governed, multi-tenant agent workspace** by adding four things, in dependency order:

1. **A durable execution substrate** — stable execution IDs, generation-checked writes, command-key idempotency, and a cursor-based event log — replacing the server's in-memory `RwLock<HashMap>`.
2. **An identity spine** — `better-auth-rust` wired into `terraphim_server`, giving organizations, members, invitations, user tokens and roles.
3. **A workspace shell** — user-owned Bots with instructions, persona, skills and readable memory, plus an ADF projection so a workspace Bot becomes a live agent.
4. **A governed capability plane** — Grants bound to the approved task or chat, Requests (pending-result + owner-chain decider), Rules (model-judged with mandatory quoting), audit, and org-level usage/budgets in micro-USD.

This is **not** OpenBot parity. It is a credible alternative built from Terraphim's own substrate, in a shape that makes the comparison legible (`/workspace/...` routes, Terraphim-native) without copying its TypeScript/Effect architecture.

**Storage is one idiom throughout** (decided 2026-11-17): a JSON document per entity on Terraphim's own OpenDAL KV store, written whole under a `flock` lease, with `terraphim-build`'s receipt and exit-class contracts. `better-auth-rust` keeps sqlx for authentication only. There is no schema and no migration.

### Approach

Four options were carried from research:

| Option | Disposition |
|--------|-------------|
| A. Parity — implement 26 plugins in Rust | Rejected: OpenBot's host is a TypeScript/Effect artefact |
| **B. Substrate-first (chosen)** | Durable execution → identity → workspace → capability plane |
| C. Forge-first | Rejected as primary; **adopted as the implementation strategy for phase 4** (the fork is the normative spec for governed semantics) |
| D. Fork-as-product | Rejected; documented in phase 0 as the cheapest available governed deployment |

### Scope

**In Scope** (5 components — the 5/25 vital few):

1. `terraphim_execution` — durable execution crate (new, in `terraphim-ai`)
2. Identity wiring — `better-auth-rust` into `terraphim_server` (no new crate)
3. Workspace shell — `/workspace/orgs/{org_id}s`, `/workspace/bots`, `/workspace/bots/{id}/memory` + ADF projection
4. Capability plane — `/workspace/bots/{id}/grants`, `/workspace/requests`, `/workspace/bots/{id}/rules`, `/workspace/orgs/{org_id}/audit_logs`
5. Metering — `/workspace/orgs/{org_id}/usage`, `/workspace/orgs/{org_id}/budgets` behind a provider-agnostic metering interface

Plus two **upstream asks** on `better-auth-rust` (not new Terraphim code, but blocking): a `SessionStore` trait with a SQLite/in-memory implementation, and an `AppState` builder.

**Out of Scope** (explicitly, from research's eliminated list):

Code Mode, Computers, Apps/OAuth grants, Vaults/secret providers, Channels (already 10), AG-UI, CEL, plugin-host parity, mobile clients, Helm, OpenAPI/SDK, CopilotKit Intelligence parity.

**Avoid At All Cost** (from 5/25 analysis — every item carries a trace marker; **see the Traceability caveat below**):

- **Building an Effect-equivalent durable engine in Rust** — `terraphim/terraphim-ai#3586`: a Rust-native durable core with generation checks and cursors is sufficient for v1; an Effect port is unbounded scope. *Trace: research Vital Few #1 and Risk R1.*
- **Porting the Gitea fork's Go code into Rust** — `terraphim/terraphim-ai#3593`: port the documented invariants, not the implementation; the Go code is the spec, the Rust code is a fresh implementation with its own review. *Trace: research Insight 4 and Risk R2.*
- **Rewriting ADF's TOML configuration model** — `terraphim/terraphim-ai#3588`: ADF's config model is load-bearing across 20+ task branches; add a projection instead. *Trace: research Constraint T3 and Risk R4.*
- **Making `terraphim-llm-proxy` a hard dependency of `terraphim_server`** — `terraphim/terraphim-ai#3589`: the proxy is FSL-1.1-MIT sponsor-only; the server must remain MIT/Apache and dependency-light. Define a metering *interface*; make the proxy an optional adapter. *Trace: research Constraint T6 and Risk R5.*
- **Adding CEL** — `terraphim/terraphim-ai#3593`: OpenBot's Rules are plain-language sentences judged by a model that must quote them, not CEL; implementing CEL builds a capability the target does not have. *Trace: research Insight 3.*
- **Implementing AG-UI hosting** — `terraphim/terraphim-ai#3593`: "AG-UI" appears 0 times in the OpenBot server manual; it belongs to the separate MIT template/desktop repository. *Trace: research Insight 1 and Eliminated-from-Scope row 1.*
- **Multi-node takeover in phase 1** — `terraphim/terraphim-ai#3586`: design the document for takeover (`owner` + `generation`) but implement single-node first; OpenBot's F01–F11 checks define the eventual bar, not v1's. *Trace: research Open Question 3 and Risk R1.*
- **Mirroring OpenBot's `/v1` route shapes** — `terraphim/terraphim-ai#3590` (decision Q6) and `terraphim/terraphim-ai#3593`: Terraphim uses its **own** `/workspace/...` namespace (`/workspace/orgs/…`, `/workspace/bots/…`, `/workspace/requests/…`, `/workspace/executions/…`); adopting OpenBot's paths would imply an API compatibility Terraphim does not offer and would tie the namespace to a product it is not. The *semantics* are mirrored (capability checks and the pending-result contract, subject to Terraphim’s own repository, named-task and chat grant rules), not the paths. *Trace: research Open Question 6.*

> **Traceability: Gitea, via `gtr`.** The tracker for this programme is **Gitea**, not Linear. Every Avoid-At-All-Cost item above names a real issue in the form `owner/repo#issue`, and every one is verified to exist:
>
> | Item | Issue |
> |---|---|
> | Effect-equivalent durable engine in Rust | `terraphim/terraphim-ai#3586` |
> | Porting the Gitea fork's Go code into Rust | `terraphim/terraphim-ai#3593` |
> | Rewriting ADF's TOML configuration model | `terraphim/terraphim-ai#3588` |
> | Hard `terraphim-llm-proxy` dependency | `terraphim/terraphim-ai#3589` |
> | Adding CEL | `terraphim/terraphim-ai#3593` |
> | Implementing AG-UI hosting | `terraphim/terraphim-ai#3593` |
> | Multi-node takeover in phase 1 | `terraphim/terraphim-ai#3586` |
> | Mirroring OpenBot's `/v1` route shapes | `terraphim/terraphim-ai#3590` (decision Q6), `terraphim/terraphim-ai#3593` |
>
> The `General:` exception is no longer used anywhere in this list. The full programme is tracked in `terraphim/terraphim-ai#3585` (epic).

---

## Architecture

### Component Diagram

```
                        ┌──────────────────────────────────────────────┐
                        │            terraphim_server (Axum)             │
   clients ───────────▶│                                              │
   (Svelte UI,         │  ┌────────────────┐  ┌────────────────────┐  │
    CLI/MCP,            │  │ /auth/*        │  │ /workspace/*        │  │
    gtr, tinyclaw)     │  │ better-auth    │  │ workspace surface  │  │
                        │  │ (auth_router)  │  │ orgs, bots, grants │  │
                        │  └───────┬────────┘  │ requests, usage    │  │
                        │          │           └─────────┬──────────┘  │
                        │          │                     │             │
                        │          │           ┌─────────▼──────────┐  │
                        │          │           │ terraphim_execution│  │
                        │          │           │ (new crate)       │  │
                        │          │           │ exec/generation/   │  │
                        │          │           │ cmdkey/events      │  │
                        │          │           └─────────┬──────────┘  │
                        │          │                     │             │
                        │  ┌───────▼─────────────────────▼──────────┐  │
                        │  │  WorkspaceStore (OpenDAL KV)          │  │
                        │  │  org, member, bot, grant, request,    │  │
                        │  │  rule, audit, usage, budget            │  │
                        │  └───────────────────────────────────────┘  │
                        └──────────────────────────────────────────────┘
                                     │                   │
              ┌──────────────────────┘                   └───────────────┐
              ▼                                                       ▼
   ┌────────────────────┐                              ┌────────────────────────┐
   │ better-auth-rust   │                              │  terraphim-agents (ADF)│
   │ orgs, members,     │                              │  AgentDefinition      │
   │ invitations,       │                              │  persona+skills+      │
   │ capabilities,       │                              │  lessons→prompt       │
   │ approval_requests  │                              │  VersionedMemory      │
   └────────────────────┘                              │  BudgetVerdict        │
                                                         └───────────┬────────────┘
                                                                     │ projection
                                                                     ▼
                                                         TOML config → live agent

   ┌────────────────────────────────────────────────────────────────────────┐
   │ Gitea fork (terraphim/gitea) — NORMATIVE SPEC, read-only reference      │
   │ NIP-98 scoped identity · reqHumanAuth · agent_audit · event stream     │
   │ path leases · resource slots · per-agent inbox · decision gate          │
   │ idempotency keys · branch-as-room                                       │
   └────────────────────────────────────────────────────────────────────────┘
```

### Data Flow

**Phase 1 — durable execution:**
```
Command(command_key, payload)
  → claim the command-key document under its lease (different body hash → 409)
  → load execution; verify generation == expected
  → write the new state and events together in one execution document
  → return receipt {execution_id, command_key, sequence}

Observer: GET /workspace/executions/{id}/observe?after=<cursor>
  → read events WHERE sequence > cursor ORDER BY sequence
  → next cursor = (sequence, kind, source_id)
```

**Phase 4 — governed capability check (OpenBot's four steps, in order):**
```
Bot calls capability(action, target, arguments)
  1. member permissions      → DENY  (never reaches a decider)
     (platform ceiling → member policy → token policy; deny anywhere
      wins; no answer = refusal)
  2. Repository policy and named-task grant     → ALLOW / DENY
  3. Rules (judge model, must quote) → ALLOW / DENY
  4. decider above (owner chain)     → creates Request
  ⇒ Pending: tool returns {"pending":"req_…","note":"…"}; Turn continues
  ⇒ Decider answers → decision + grant + audit + notice commit together
```

### Key Design Decisions

| Decision | Rationale | Alternatives Rejected |
|----------|-----------|----------------------|
| New crate `terraphim_execution` in `terraphim-ai` | The server owns the API surface; the crate keeps execution semantics testable in isolation and independent of the HTTP layer | Putting it in `terraphim_server` (untestable separately, grows the crate); a separate service (adds RPC latency and deployment for no gain at v1) |
| **One JSON document per execution** in `terraphim_persistence`'s OpenDAL operators, with `terraphim_lockfile`'s `flock` lease for read-modify-write | **Decided by Alex, 2026-11-17** after a fleet-wide check found no existing durable-execution substrate. Reuses TinyClaw's proven `CronStore` idiom (one JSON document per entity plus an index document, written through `DeviceStorage::fastest_op`) and the fleet's existing cross-process `flock` primitive. A single document write commits state *and* its event log together, atomically, with **no new dependency** — which preserves the single-binary, no-PostgreSQL, no-Redis position that is Terraphim's whole differentiator. | sqlx/relational (needs a new dependency plus two-dialect migrations, and would put us back in the "requires PostgreSQL" conversation OpenBot cannot escape); a separate service (adds RPC latency and a deployment for no gain at v1) |
| **Reuse `terraphim-build`'s receipt / exit-class / envelope contract; do not invent a parallel vocabulary** | `terraphim-build` already defines the house contract the workspace should speak: `exit::ExitClass` (21 fixed exit numbers — `PolicyDenied`, `DangerDenied`, `PolicyPoisoned`, `FeatureOff`, `LaneConflict`, `BudgetMissing`, `ConcurrencyLost`, `EvidenceMissing`, `TimedOut`, `BackendUnavailable`), `envelope_json` / `render_human` / `emit`, `error_null_iff_ok`, `SCHEMA_VERSION` + `CONTRACT_VERSION`; and `receipt::Receipt { schema_version, run_id, verb, workspace, ok, exit_code, code, created_at, duration_ms, digest, evidence }` with a **deterministic sha256 digest over canonical JSON** (keys sorted, volatile keys removed) and a `verify` that detects tampering. Its `Receipt::write` already takes an **exclusive lock before creating the run directory**, and a contender gets `ReceiptError::Locked` → `concurrency_lost`/5 with **no run directory created** — precisely the lock semantics the execution store needs. Its `kg/remedies.json` is a **32-entry failure-signature catalogue** (`{remedy, retryable, owner, path}`) that maps onto the workspace's error surface. | A new receipt shape and error taxonomy in `terraphim_execution` (two vocabularies for the same concept; the workspace's receipts would not be comparable with the build wrapper's) |
| **Workspace-domain entities live on the same KV store** — organisations, members, invitations, capabilities, bots, grants, requests, rules, usage | **Decided by Alex, 2026-11-17.** One idiom for everything the workspace owns: the per-entity JSON document, the `flock` lease, the house receipt contract, no schema, no migration discipline, and org-scoped list queries expressed as document-key prefixes. `better-auth-rust` keeps sqlx for what only it can do — **authentication** (users, sessions, accounts, api_keys, passkeys, 2FA, refresh tokens, verifications, password resets). | Workspace entities on better-auth-rust's sqlx SQLite (two storage idioms in one server, and a schema to maintain in a crate that does not version its migrations — `migrate --revert` is a no-op stub); better-auth-rust's org/member tables read directly for workspace queries (its SQL is dialect-split, and its Postgres arms are `todo!()` panics) |
| **Single-node for v1; the document shape carries takeover from day one** | **Decided by Alex, 2026-11-17.** The `flock` lease is filesystem-scoped, so v1 assumes one node on one filesystem — Terraphim's self-hosted target. But the document already carries `owner` and `generation`, which *is* the takeover mechanism: a new owner increments the generation and the previous owner's writes are refused by the generation check. So when multi-node arrives, the lease becomes an election over the shared store and the safety property already exists — **the document shape does not have to change**, only the lease does. | Multi-node in v1 (doubles the concurrency surface before any user-visible feature ships, and needs a shared filesystem or a different lock); single-node with no takeover design (would bake a lock-in that Phase 5 later has to unpick) |
| **Multi-entity commits use a write-ahead intent**, not SQL transactions | Phase 4 requires the decision, grant, rule, audit row and notice to commit *together*. A per-execution document cannot span those entities, and a KV store has no multi-key transaction. The request document therefore carries a `commit_intent` listing the keys to write: the writer records the intent (one atomic write), writes each target, then clears it. A crash leaves a non-empty intent, which any reader replays — idempotent because each target write is a full overwrite. | SQL transactions (rejected with the substrate above); best-effort sequential writes with no recovery (loses work on crash, which is the exact failure OpenBot's F03 checks) |
| **SQLite only for v1; the server refuses a Postgres URL at startup with a clear message** | **Decided by Alex, 2026-11-17.** Preserves single-binary self-hosting (Terraphim's structural advantage over OpenBot, which mandates PostgreSQL + object storage) — **and** better-auth-rust's Postgres repository arms are `todo!()` panics (147 of 183 across 17 files), so a Postgres workspace would panic on the first organisation write. Refusing the URL at startup turns a latent panic into a legible error. The arms are tracked upstream as `terraphim/better-auth-rust#11` | Postgres-only (forfeits the differentiator *and* panics); "SQLite + Postgres both working now" (would require implementing 147 arms in a different repository — a separate workstream, not a phase of this plan); accepting a Postgres URL and hoping (a silent panic on first write is worse than a refusal) |
| Port the fork's **invariants**, not its code | The Go code is the normative spec and is battle-tested; a Rust port must be independently reviewed anyway, and a mechanical translation would import Go-specific concurrency assumptions | Mechanical port (imports unexamined assumptions); ignore the fork (loses proven failure semantics — fail-open leases, whole-undo revocation) |
| **Projection** for ADF (workspace documents → TOML → live agent) | ADF's config model is load-bearing across 20+ task branches; rewriting it is unbounded risk | Rewrite ADF to read from the DB (touches the orchestrator's core); dual-write both (divergence) |
| **Terraphim-native `/workspace/...` paths** — `/workspace/orgs/…`, `/workspace/bots/…`, `/workspace/requests/…`, `/workspace/executions/…` | **Decided by Alex, 2026-11-17.** Terraphim is not OpenBot and should not wear its paths — mirroring them would imply a compatibility that does not exist and would couple the namespace to another product. The **semantics** are mirrored (capability checks, pending-result contract and `for:` memory tags; repository, named-task and chat grants follow Terraphim’s owner decisions); the *paths* are Terraphim's own, under one `/workspace` namespace that cannot collide with the existing unversioned routes | Mirror OpenBot's `/v1` paths (implies a compatibility Terraphim does not have); scatter the routes across the root (collides with the existing `/documents`, `/chat`, `/conversations` surface and makes the workspace indistinguishable from the config plane) |
| Adopt OpenBot's plugin-off contract (`503 FeatureUnavailable`) | Small, high-leverage convention that makes capability negotiation honest; the OpenAPI document does not change when a feature is off | Per-feature 404s (clients cannot distinguish "off" from "wrong URL") |
| **No Redis.** better-auth-rust's `AuthService::new` takes the *concrete* `RedisSessionStore`, and no `SessionStore` trait exists, so wiring it as-is would add a Redis dependency to a product whose differentiator is single-binary self-hosting. Upstream a `SessionStore` trait with a SQLite-backed and an in-memory implementation; until that lands, the workspace ships a **shim session store** in `terraphim_server` that satisfies the same surface. | Redis dependency (forfeits the differentiator that OpenBot itself cannot offer — it mandates PostgreSQL *and* object storage); reimplementing auth (discards 781 tested paths) | Accepting Redis (forfeits the differentiator that OpenBot itself cannot offer — it mandates PostgreSQL *and* object storage); reimplementing auth (discards 781 tested paths) |
| Adopt OpenBot's **pending-result** shape (`{"pending","note"}`) | The Bot's Turn never waits for a decision; the answer arrives later as a chat notice. This is the behaviour that makes governed autonomy usable | Blocking the tool call on a decision (deadlocks the Turn, defeats the purpose of approvals) |

### Eliminated Options (Essentialism)

| Option Rejected | Why Rejected | Risk of Including | Trace |
|-----------------|--------------|-------------------|-------|
| AG-UI hosting endpoint | "AG-UI" appears 0 times in OpenBot's 747 KB server manual; it is a CopilotKit/OpenBot (MIT template) feature | Building against the wrong product's contract | `Research:` Insight 1 |
| CEL policy engine | OpenBot's Rules are model-judged plain language, not CEL | Unbounded compiler + policy language work for a capability the target lacks | `Research:` Insight 3 |
| Porting the Effect runtime to Rust | Unbounded; the semantics (generation, command key, cursor) are portable, the runtime is not | Multi-month effort that delays every user-visible feature | `Research:` Constraint T1 + Risk R1 |
| Rewriting ADF config | Load-bearing across 20+ task branches | Breaking the existing fleet | `Research:` Constraint T3 |
| Hard llm-proxy dependency | FSL-1.1-MIT sponsor-only; server must stay MIT/Apache | Licence entanglement in the core server | `Research:` Constraint T6 |
| Multi-node takeover in v1 | Schema supports it; implementation does not | 2× the concurrency surface before any user-visible feature ships | `Research:` Open Question 3 |
| Adopting OpenBot's `/v1` route shapes | Would imply an API compatibility Terraphim does not offer | Namespace coupling to another product; clients would assume fields that differ | `Research:` Open Question 6, as decided |
| One-to-one plugin mirror (26 Rust modules) | OpenBot's plugin boundaries are graft/Effect artefacts, not domain boundaries | 26 shallow crates that reproduce the target's shape without its guarantees | `Research:` Interpretation A |
| Building an OpenAPI spec + SDK now | Packaging, not capability | Delays every user-visible phase | `Research:` Eliminated row 11 |
| Implementing Code Mode / Computers | Largest features, no workspace prerequisite | Swallows the programme | `Research:` Eliminated rows 4–5 |
| A generic "workspace" abstraction layer | Premature; the three real consumers (server, ADF projection, gtr) do not need it | Speculative flexibility | `Research:` Recommendation 2 |

### Simplicity Check

> "Minimum code that solves the problem. Nothing speculative."

**What if this could be easy?** The smallest honest version of this plan is: *one document store (execution + workspace entities, all the same idiom), one existing library wired in (`better-auth-rust`), one new resource type (`bot`), one policy engine with three functions, one metering interface with one implementation.* That is roughly what the plan contains — and the decision to use the fleet's existing KV idiom rather than a relational store is what removes the schema, the migrations and the second dependency from it. Every "could be easier" temptation was declined for a stated reason:

- *Could we use a process-local lock with a hand-written journal?* A process-local lock cannot guard competing writers in separate processes. The chosen design checks the generation under the execution’s cross-process lease before replacing its document.
- *Could we skip `better-auth-rust` and write a users table?* Yes — and it would be ~15 tables of auth, OAuth, invitation, 2FA and SSO that better-auth-rust already implements and tests, with a drop-in Axum router. Writing them again is strictly worse.
- *Could we skip the durable execution crate and add execution columns to existing tables?* The `execution` is a **first-class shared concept** used by grants, requests, usage, delegation and events. It needs its own crate so those consumers do not each reimplement it.

**Senior Engineer Test**: Would a senior engineer call this overcomplicated? The four-phase split is the minimum that lets each phase ship and be evaluated independently. Phases 3 and 4 could be merged, but merging them would mean shipping an org-scoped Bot that can do nothing governed — a demo, not a product. **The split is load-bearing, not ceremonial.**

**Nothing Speculative Checklist**:
- [x] No features the user didn't request — every phase maps to a verified OpenBot gap
- [x] No abstractions "in case we need them later" — `MeteringProvider` has exactly one trait method set and one required implementation
- [x] No flexibility "just in case" — no pluggable rule languages, no plugin registry, no multi-tenant-registry abstraction
- [x] No error handling for scenarios that cannot occur — takeover is single-node in v1, so no takeover error path
- [x] No premature optimization — no read replicas, no sharding, no cache tier beyond what exists

---

## File Changes

### New Files

| File | Purpose |
|------|---------|
| `crates/terraphim_execution/Cargo.toml` | New crate: durable execution primitives |
| `crates/terraphim_execution/src/lib.rs` | Crate root; re-exports |
| `crates/terraphim_execution/src/types.rs` | `ExecutionId`, `CommandKey`, `Generation`, `ExecutionEvent`, `Cursor` |
| `crates/terraphim_execution/src/store.rs` | ExecutionStore trait and OpenDAL KV implementation |
| `crates/terraphim_execution/src/error.rs` | `ExecutionError` |
| `crates/terraphim_execution/src/command.rs` | Command-key idempotency: claim, replay, conflict |
| `crates/terraphim_execution/src/events.rs` | Append-only event log + cursor pagination |
| `crates/terraphim_execution/src/limits.rs` | `ExecutionLimit` (time, steps, cost) — carried, never reset on recovery |
| `crates/terraphim_execution/src/document.rs` | `ExecutionDocument` shape, keys, schema versioning |
| `crates/terraphim_execution/src/lock.rs` | `flock` lease integration for read-modify-write |
| `terraphim_server/src/workspace/mod.rs` | Workspace module root |
| `terraphim_server/src/workspace/store.rs` | `WorkspaceStore` (orgs, bots, grants, requests, rules, audit, usage) |
| `terraphim_server/src/workspace/principal.rs` | `Principal` enum + Axum extractor |
| `terraphim_server/src/workspace/policy.rs` | Resource/Rule/Policy/Role model, `denyOverrides` resolution |
| `terraphim_server/src/workspace/bots.rs` | `/workspace/bots` handlers |
| `terraphim_server/src/workspace/grants.rs` | `/workspace/bots/{id}/grants` handlers |
| `terraphim_server/src/workspace/requests.rs` | `/workspace/requests` handlers + decider logic |
| `terraphim_server/src/workspace/rules.rs` | `/workspace/bots/{id}/rules` handlers + judge |
| `terraphim_server/src/workspace/audit.rs` | `/workspace/orgs/{org_id}/audit_logs` |
| `terraphim_server/src/workspace/usage.rs` | `/workspace/orgs/{org_id}/usage`, `/workspace/orgs/{org_id}/budgets` |
| `terraphim_server/src/workspace/capability.rs` | The four-step capability check |
| `terraphim_server/src/workspace/memory.rs` | Bot memory view + `for:` visibility tags |
| `terraphim_server/src/workspace/adf_projection.rs` | Workspace bot documents → ADF TOML |
| `terraphim_server/src/identity/mod.rs` | better-auth-rust wiring |

### Modified Files

| File | Changes |
|------|---------|
| `Cargo.toml` (workspace) | `crates/*` glob already covers the new crate; no change needed |
| `terraphim_server/Cargo.toml` | Add `terraphim_execution` and `better-auth-rust`; the existing persistence service supplies the workspace KV store. |
| `terraphim_server/src/lib.rs` | Merge `workspace::create_router()`; extend `AppState` with `workspace_store`, `execution_store`; add `Principal` layer |
| `terraphim_server/src/api.rs`, `lib.rs`, `workflows/mod.rs` | Migrate the registered conversation and workflow handlers to the durable store; enforce organisation and owner checks once Phase 2 supplies the principal. |
| `terraphim_server/src/workflows/mod.rs` | Replace `RwLock<HashMap>` session map with `ExecutionStore`; keep the type alias as a thin shim during migration |
| `terraphim_server/src/workflows/websocket.rs` | Subscribe to the event log instead of the in-process broadcast, or keep broadcast as a fast path over the log |
| `terraphim_server/src/config_plane.rs` | Keep the bearer key for `/config*`; document that it is **not** the user identity path |
| `desktop/src/routes/` (Svelte) | Add `/bots`, `/requests`, `/usage` views |
| `desktop/src/lib/stores.ts` | Add workspace stores |

### Deleted Files

None. `terraphim_server/src/workflows/mod.rs`'s `WorkflowSessions` alias becomes a deprecated shim in phase 1 and is removed in phase 2's cleanup — removal is deferred to avoid a half-migrated server.

---

## API Design

### Public Types — `terraphim_execution`

```rust
/// Stable identifier for a unit of durable work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ExecutionId(pub u64);

/// Idempotency key naming one logical command. A retry reuses the key;
/// a changed payload under the same key is a conflict.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct CommandKey(pub String);

/// Monotonic owner generation. A write is accepted only when the stored
/// generation still equals the caller's expected value. Taking over work
/// increments the generation, so a late write from the previous owner is
/// rejected rather than silently overwriting the new owner's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Generation(pub u64);

/// A position in the event log. Carries the sort key of the last event
/// already returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Cursor {
    /// Sequence within the execution. Strictly increasing, gap-free.
    pub sequence: u64,
    /// Discriminator for events sharing a sequence across sources.
    pub kind: EventKind,
    pub source_id: i64,
}

/// One thing that happened, in the shape every source is projected into.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExecutionEvent {
    pub execution_id: ExecutionId,
    pub sequence: u64,
    pub kind: EventKind,
    pub source_id: i64,
    pub actor: Option<PrincipalRef>,
    pub payload: serde_json::Value,
    pub created_unix: i64,
}

/// The kinds of event the log records. The set is open; new kinds must
/// append, never renumber, because persisted documents carry the kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// A command was accepted.
    Command,
    /// The execution's state changed.
    State,
    /// A governed capability was requested.
    CapabilityRequested,
    /// A governed capability was decided.
    CapabilityDecided,
    /// Work was delegated to another agent.
    Delegated,
    /// A child execution completed.
    ChildCompleted,
    /// Usage was settled.
    UsageSettled,
    /// The execution failed. Carries a sealed error id, never a cause.
    Failed,
}

/// Limits carried by an execution. Recovery does not reset these.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExecutionLimit {
    /// Wall-clock budget.
    pub deadline_unix: Option<i64>,
    /// Maximum remaining steps.
    pub max_steps: Option<u32>,
    /// Maximum remaining cost, in micro-USD.
    pub max_cost_micros: Option<i64>,
}
```

### Public Functions — `terraphim_execution`

```rust
/// The serialised shape of one execution — one JSON document, written whole.
///
/// The document holds the execution's state *and* its event log, so a single
/// write commits both together. There is no separate event table and no
/// multi-key transaction: concurrency is excluded with an `flock` lease
/// over the read-modify-write, and multi-entity commits use the
/// write-ahead intent in `commit_intent`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExecutionDocument {
    pub execution_id: ExecutionId,
    pub organization_id: String,
    pub owner: OwnerRef,
    pub generation: Generation,
    pub state: serde_json::Value,
    pub limits: ExecutionLimit,
    pub events: Vec<ExecutionEvent>,
    /// The next sequence number to allocate. Gaps are impossible: it is
    /// allocated and persisted in the same write as the event.
    pub next_sequence: u64,
    /// Events at or below this sequence are no longer in `events`. A
    /// cursor at or below it must be answered with a compaction notice
    /// rather than a silent gap.
    pub truncated_before_sequence: u64,
    /// Write-ahead intent for a multi-entity commit. While non-empty, the
    /// listed keys still need writing, and any reader replays them.
    pub commit_intent: Vec<IntentWrite>,
    /// Document shape version. A reader that meets an unknown version
    /// refuses rather than guessing.
    pub schema_version: u32,
    pub created_unix: i64,
    pub updated_unix: i64,
}

/// One key/value to write as part of a multi-entity commit.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IntentWrite {
    pub key: String,
    pub value: serde_json::Value,
}

/// Durable store for executions, their events, and their command keys.
#[async_trait::async_trait]
pub trait ExecutionStore: Send + Sync {
    /// Create an execution owned by `owner`.
    ///
    /// # Errors
    /// Returns `ExecutionError::Conflict` if `command_key` was already used
    /// with a different payload.
    async fn create(
        &self,
        owner: &PrincipalRef,
        command_key: &CommandKey,
        payload: &serde_json::Value,
    ) -> Result<ExecutionRecord, ExecutionError>;

    /// Apply a state change guarded by the generation check.
    ///
    /// The update and appended events are persisted in one document write. If the
    /// stored generation differs from `expected`, the write is refused —
    /// this is what stops a previous owner from advancing the new owner's
    /// state.
    ///
    /// # Errors
    /// Returns `ExecutionError::GenerationMismatch` when `expected` is stale.
    async fn commit(
        &self,
        execution_id: ExecutionId,
        expected: Generation,
        change: &StateChange,
    ) -> Result<CommitReceipt, ExecutionError>;

    /// Read events after `cursor`, in sequence order.
    async fn events_after(
        &self,
        execution_id: ExecutionId,
        cursor: Option<&Cursor>,
        limit: u32,
    ) -> Result<EventPage, ExecutionError>;

    /// Claim a command key. Returns `Replayed` when the key already
    /// completed with the same payload, and `Conflict` when the payload
    /// differs.
    async fn claim_command(
        &self,
        command_key: &CommandKey,
        payload_hash: &[u8; 32],
    ) -> Result<CommandClaim, ExecutionError>;
}
```

### Public Types — workspace identity

```rust
/// Who owns an execution. Distinct from the acting principal: an
/// execution's owner is the resource owner, and a delegated child keeps
/// its source's limits.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OwnerRef {
    Member { user_id: String, organization_id: String },
    Agent { agent_id: String, owner_user_id: String, organization_id: String },
    Service { service_id: String, organization_id: Option<String> },
}

/// Who is acting. A request carries exactly one principal.
///
/// The three kinds are not interchangeable: a member acts for a person, an
/// agent acts for itself under a scoped credential, and a service acts for
/// the platform or an organisation with no member id. A service cannot
/// enter a member workflow, and a member cannot send through a service
/// workflow.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Principal {
    /// A human member of an organisation.
    Member {
        user_id: String,
        organization_id: String,
        /// Roles held in the organisation, e.g. `owner`, `admin`, `member`.
        roles: Vec<String>,
    },
    /// An agent acting under a scoped credential. The scope vocabulary is
    /// the personal-access-token vocabulary, so a scoped agent request is
    /// never more powerful than a PAT for the same user.
    Agent {
        agent_id: String,
        owner_user_id: String,
        organization_id: String,
        scope: String,
    },
    /// A platform- or organisation-owned service. No member id.
    Service {
        service_id: String,
        organization_id: Option<String>,
    },
}
```

### Public Types — capability plane

```rust
/// A governed capability a bot may attempt.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Capability {
    /// The action, e.g. `apps.call`, `tools.call`, `bots.delegate`.
    pub action: String,
    /// The target, e.g. `conn-7/search_orders`. `*` means every target.
    pub target: String,
    /// Optional exact argument match.
    pub arguments: Option<serde_json::Value>,
}

/// A kept decision about one capability of one bot.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Grant {
    pub id: String,
    pub bot_id: String,
    pub capability: Capability,
    /// Repository denial remains in force except for a separately approved named task once.
    pub effect: GrantEffect,
    /// Ordinary approval uses Chat. A named-task exception uses Once.
    /// Lifetime is representable; these decisions neither issue nor default to it.
    pub scope: GrantScope,
    /// The person, bot or rule that decided.
    pub granted_by: String,
    /// Identify the chat or repository grant supplying inherited access.
    /// A separately approved task is independent of that grant. Other
    /// relationships establish no new propagation or precedence semantics.
    pub parent: Option<String>,
    /// Repository and task binding for an independently approved one-use action.
    pub repository: String,
    pub task_id: Option<String>,
    pub action_digest: Option<String>,
    /// The chat of a grant with scope `chat`.
    pub chat: Option<String>,
    pub status: GrantStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantEffect { Allow, Deny }

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantScope { Once, Chat, Lifetime }

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantStatus { Active, Used, Revoked }
```

### Public Functions — capability check

```rust
/// Decide whether `bot` may perform `capability` right now.
///
/// The checks run in a fixed order and the first that decides wins:
///  1. the member's own permissions — a denial here is never sent to a decider;
///  2. Repository and task grants, including the one-use named-task exception;
///  3. Rules — a judge model reads the bot's active rules and may only
///     decide by quoting one;
///  4. the decider above in the owner chain — which produces a request.
///
/// When no step decides, the call does not run. It never runs without a
/// decision.
///
/// # Errors
/// Returns `CapabilityError::JudgeUnavailable` when the rule judge fails
/// or times out. In that case there is **no** decision and the request
/// escalates to the decider; a failed judge never silently allows.
pub async fn check_capability(
    ctx: &CapabilityContext<'_>,
    capability: &Capability,
) -> Result<CapabilityDecision, CapabilityError>;

/// The outcome of a capability check.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum CapabilityDecision {
    /// The call runs now.
    Allow { grant: Option<Grant> },
    /// The call does not run; the reason is returned to the bot at once.
    Deny { reason: String, rule: Option<String> },
    /// The call waits for a decision. The bot's turn continues.
    Pending { request_id: String },
}
```

### Public Types — permission model (ported from OpenBot's `ability` model)

```rust
/// The kind of thing a policy acts on, e.g. `Chat`, `Bot`, `File`.
/// The full set is discoverable at runtime, so clients can ask what
/// actions a resource supports rather than hard-coding them.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ResourceDefinition {
    pub kind: String,
    pub actions: Vec<String>,
    pub fields: serde_json::Value,
    pub path: String,
}

/// One rule inside a policy: allow or deny, over actions on resources,
/// optionally conditioned.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "_tag", rename_all = "PascalCase")]
pub enum Rule {
    Allow {
        actions: Vec<String>,
        resources: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        condition: Option<serde_json::Value>,
    },
    Deny {
        actions: Vec<String>,
        resources: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        condition: Option<serde_json::Value>,
    },
}

/// A tree of rules. It gives exactly one answer for a request:
/// allow, deny, or no answer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Policy {
    /// The combination algorithm. `denyOverrides` is the only one OpenBot
    /// uses, and the only one implemented here.
    pub algorithm: PolicyAlgorithm,
    pub rules: Vec<Rule>,
}

/// How rules combine. `denyOverrides` means a deny anywhere wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PolicyAlgorithm {
    DenyOverrides,
}

/// The answer a policy gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyAnswer {
    Allow,
    Deny,
    /// No answer. With no answer the call is refused — the system is
    /// fail-closed by default.
    NoAnswer,
}

/// The three policies checked, in order.
///
/// 1. The **platform ceiling** — deny rules only; they apply in every
///    organisation and cannot be overridden.
/// 2. The **member policy** — the member's roles plus their own member
///    policy. A deny in any of them wins.
/// 3. The **token policy**, when the caller uses a user token.
///
/// A deny anywhere means no. The member policy and the token policy must
/// also allow the call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicySet {
    pub ceiling: Option<Policy>,
    pub member: Vec<Policy>,
    pub token: Option<Policy>,
}

impl PolicySet {
    /// Resolve the three policies to one answer.
    ///
    /// Returns `Deny` if any policy denies, `Allow` only if the member
    /// policy (and the token policy, when present) allow, and `NoAnswer`
    /// otherwise. `NoAnswer` is a refusal: the system never permits a
    /// call it cannot positively allow.
    pub fn resolve(&self, request: &PolicyRequest) -> PolicyAnswer;
}
```

### Error Types

```rust
#[derive(Debug, thiserror::Error)]
pub enum ExecutionError {
    #[error("execution not found")]
    NotFound,
    #[error("command key {0} was already used with a different payload")]
    CommandConflict(String),
    #[error("generation mismatch: expected {expected}, found {found}")]
    GenerationMismatch { expected: Generation, found: Generation },
    /// The execution lease is held by another writer. Callers retry.
    #[error("execution is locked by another writer")]
    Locked,
    #[error("execution is closed")]
    Closed,
    #[error("persistence error")]
    Persistence(#[from] opendal::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum CapabilityError {
    /// The rule judge failed or timed out. This produces **no** decision:
    /// the request escalates to the decider. It must never be treated as
    /// an allow.
    #[error("rule judge unavailable")]
    JudgeUnavailable,
    #[error("no decider could be reached for bot {0}")]
    NoDecider(String),
    #[error(transparent)]
    Store(#[from] ExecutionError),
}
```

---

## API Surface — new routes

All routes under `/workspace` accept a user token or session cookie and are **org-scoped**.

| Method | Path | Purpose |
|--------|------|---------|
| `GET` | `/workspace/orgs/{org_id}` | The caller's organisation, members, roles |
| `GET` | `/workspace/orgs/{org_id}/members` | Members and their roles |
| `POST` | `/workspace/orgs/{org_id}/invitations` | Invite a member |
| `POST` | `/workspace/orgs/{org_id}/invitations/{invitation_id}/accept` | Accept an invitation |
| `GET` | `/workspace/orgs/{org_id}/resources` | Discoverable resources and their actions |
| `GET` | `/workspace/orgs/{org_id}/roles` | Roles (named policies) |
| `POST` | `/workspace/orgs/{org_id}/roles` | Create a role |
| `PATCH` | `/workspace/orgs/{org_id}/roles/{role_id}` | Change a role's policy |
| `GET` | `/workspace/orgs/{org_id}/audit_logs` | Audit trail (permitted, refused, failed) |
| `GET` | `/workspace/orgs/{org_id}/usage` | Usage summary by member, bot, or token |
| `GET` | `/workspace/orgs/{org_id}/usage/events` | Usage events (one model call each) |
| `GET` | `/workspace/orgs/{org_id}/budgets` | Budgets (org, member, bot, or token) |
| `POST` | `/workspace/orgs/{org_id}/budgets` | Create a budget |
| `GET` | `/workspace/bots` | The caller's bots |
| `POST` | `/workspace/bots` | Create a bot (name, role, instructions, model) |
| `GET` | `/workspace/bots/{bot_id}` | A bot |
| `PATCH` | `/workspace/bots/{bot_id}` | Change name, role, instructions, or model |
| `POST` | `/workspace/bots/{bot_id}/archive` | Archive (and the bots it owns) |
| `GET` | `/workspace/bots/{bot_id}/memory` | Memory entries, filtered by visibility |
| `GET` | `/workspace/bots/{bot_id}/grants` | Grants (`?status=active`) |
| `POST` | `/workspace/bots/{bot_id}/grants` | Create a grant |
| `DELETE` | `/workspace/bots/{bot_id}/grants/{grant_id}` | When revoking a chat or repository grant, end its inherited permissions and retain independently approved tasks. No general propagation rule is specified here. |
| `GET` | `/workspace/bots/{bot_id}/rules` | Plain-language rules |
| `POST` | `/workspace/bots/{bot_id}/rules` | Create a rule |
| `GET` | `/workspace/requests` | Requests the caller may answer |
| `GET` | `/workspace/requests/{request_id}` | A request |
| `POST` | `/workspace/requests/{request_id}` | Answer: `decision` + `scope` + `reason` + optional `rule` |
| `GET` | `/workspace/executions/{execution_id}` | An execution |
| `GET` | `/workspace/executions/{execution_id}/events` | Event log after a cursor |
| `POST` | `/workspace/executions/{execution_id}/cancel` | Cancel |

**Contract conventions** (mirroring OpenBot where it is a good convention):

- Every mutating route accepts `commandKey` and returns `202` with `{executionId, commandKey, sequence}`. A retry with the same key and payload replays the same receipt; a changed payload returns `409`.
- Optimistic concurrency on requests uses `expected` (the current `revision`); a stale value returns `409`.
- A disabled feature's routes answer `503 {"_tag":"FeatureUnavailable","feature":"…"}` with header `openbot-unavailable-feature`; the OpenAPI document does not change.

---

## Test Strategy

### Unit Tests

| Test | Location | Purpose |
|------|----------|---------|
| `claim_command_is_replayed_for_same_payload` | `command.rs` | Same key + same payload → `Replayed` |
| `claim_command_conflicts_for_different_payload` | `command.rs` | Same key + different payload → `Conflict` |
| `commit_rejects_stale_generation` | `store.rs` | Expected generation ≠ stored → `GenerationMismatch`, no write |
| `commit_appends_events_atomically_with_state` | `store.rs` | An unsuccessful document replacement leaves both state and event history at their previous values. |
| `events_after_returns_ordered_gapless_sequence` | `events.rs` | Sequences are 1..n with no gaps |
| `cursor_roundtrips` | `types.rs` | Encode/decode a cursor |
| `deny_overrides` | `policy.rs` | A deny rule wins over any allow in the same policy |
| `no_answer_refuses` | `policy.rs` | A policy that gives no answer refuses the call (fail-closed) |
| `platform_ceiling_cannot_be_overridden` | `policy.rs` | An org role cannot allow what the platform ceiling denies |
| `token_cannot_exceed_member` | `policy.rs` | A token policy may restrict but never widen its member's rights |
| `list_applies_policy_in_query` | `policy.rs` | A denied row is absent from a list, and the list is empty when nothing is readable |
| `repository_denial_allows_only_named_task_once` | `capability.rs` | A different task is denied before and after use; only one consumption of the named approval succeeds. |
| `ordinary_approval_ends_with_chat` | `capability.rs` | The originating chat can use the grant; another or ended chat cannot. |
| `revoked_chat_or_repository_grant_preserves_separate_task` | `grants.rs` | Revoking the chat or repository grant ends its inherited permissions; the independent task approval can still be consumed once. |
| `rule_judge_allow_requires_a_quote` | `rules.rs` | An allow without a verbatim rule quote → no decision |
| `judge_failure_escalates_never_allows` | `capability.rs` | `JudgeUnavailable` → pending, not allow |
| `pending_result_shape_matches_contract` | `requests.rs` | `{"pending":"req_…","note":"…"}` |
| `decision_commits_with_grant_audit_and_notice` | `requests.rs` | All four commit together; a failure commits none |
| `memory_entry_without_for_tag_is_invisible` | `memory.rs` | Nobody sees an entry without a `for:` tag |
| `usage_unknown_is_null_not_zero` | `usage.rs` | Unknown usage is `null` |
| `usage_confirmed_receipt_charges_once` | `usage.rs` | Duplicate receipt does not double-charge |

### Integration Tests

| Test | Location | Purpose |
|------|----------|---------|
| `execution_survives_process_restart` | `terraphim_execution/tests/restart.rs` | Write, drop the store, reopen, read the event back |
| `workspace_routes_require_a_principal` | `terraphim_server/tests/workspace.rs` | Unauthenticated → 401; wrong org → 404 |
| `org_scoping_is_enforced_in_the_query` | `terraphim_server/tests/workspace.rs` | Cross-org list is empty, not filtered after fetch |
| `auth_router_merges_into_server_router` | `terraphim_server/tests/identity.rs` | `/auth/login` + `/workspace/orgs/{org_id}` coexist |
| `scim_token_cannot_cross_orgs` | `terraphim_server/tests/identity.rs` | A valid token from org A is refused on org B's SCIM path |
| `scim_requires_provisioning_role` | `terraphim_server/tests/identity.rs` | A non-provisioning user is refused |
| `server_refuses_postgres_url_with_reason` | `terraphim_server/tests/identity.rs` | A Postgres URL fails startup with a message naming the unimplemented arms |
| `server_starts_without_redis` | `terraphim_server/tests/identity.rs` | The server starts with no Redis available |
| `conversation_survives_restart` | `terraphim_server/tests/workspace.rs` | A conversation written before a restart is readable after it |
| `mcp_tool_call_refused_without_grant` | `terraphim-clients/crates/terraphim_mcp_server/tests/` | A tool call from an unscoped agent is refused naming the missing grant |
| `bot_creation_projects_to_adf_toml` | `terraphim_server/tests/projection.rs` | A created bot renders valid ADF TOML |
| `request_answer_commits_atomically` | `terraphim_server/tests/requests.rs` | decision + grant + audit + notice all-or-nothing |
| `execution_document_reopens_with_state_and_events` | `terraphim_execution/tests/persistence.rs` | Reopen the OpenDAL-backed store and verify the persisted generation and event sequence together. |

### Property Tests

```rust
proptest! {
    /// A generation guard must never admit a stale write.
    #[test]
    fn stale_generation_never_commits(
        stored: u64,
        expected: u64,
    ) {
        if expected != stored {
            // The store must refuse, and must not append an event.
            prop_assert!(store_would_reject(stored, expected));
        }
    }
}
```

### Concurrency Tests (critical, modelled on OpenBot's F02/F03)

- Two concurrent `commit`s with the same expected generation: exactly one succeeds.
- A retry with the same command key after a simulated timeout returns the original receipt and produces exactly one event.
- A late write from a superseded generation is rejected and leaves no trace.

---

## Implementation Steps

### Phase 0 — Gate items (must complete before Phase 1 code)

**Files**: none (process).
**Description**:
1. Follow the recorded November decisions and [the owner’s grant decisions](https://git.terraphim.cloud/terraphim/terraphim-ai/issues/3590#issuecomment-128853) for task, chat and revocation scope.
2. **Track the programme in Gitea via `gtr`** — one issue per phase, plus a scope issue for the deliberately excluded capabilities. Every Avoid-At-All-Cost marker names a real issue (`owner/repo#issue`); **no `General:` markers remain**. This gate item is tracked as `terraphim/terraphim-ai#3592`.
3. Correct `openbot-vs-terraphim-gap-2026-11-13.md` (AG-UI item and OpenBot architecture description are wrong).
4. Run spikes S1 and S2 in parallel.
5. **Publish `terraphim-build` to the `terraphim` registry.** *(`terraphim_lockfile` is already published — see below.)*

   `terraphim-build` is absent from crates.io *and* from the `terraphim` sparse index (`.../api/packages/terraphim/cargo/te/rr/terraphim-build` → "package does not exist"). `terraphim_execution` lives in `terraphim-ai` and needs it as a registry dependency.

   **`terraphim_lockfile` is already published** — `terraphim_lockfile` **1.21.2** is on the `terraphim` registry, `yanked: false`, and was verified consumable end-to-end: a scratch crate depending on `terraphim_lockfile = { version = "1.21.2", registry = "terraphim" }` built and ran against the registry, showing first-acquire ok, second-acquire contention (`LockHeld { holder_pid }`), and release-on-drop. The earlier note that it was "unpublished because it is a path dependency inside `terraphim-agents`" was wrong — that describes the *consumer*, not the crate's registry presence. **No publication work is needed for it.**

   `terraphim-build`'s `default-features = false` keeps the graph light (the crate documents `rch-common` pinning and guards it with the `lock_fleet_feature_stays_light` audit test) — confirm that path stays light when the crate is consumed as a library.

**Tests**: n/a (process).
**Estimated**: 2–3 days, plus the publication work.
**Gate**: no `General:` marker remains in the Avoid-At-All-Cost list, **and** `terraphim-build` and `terraphim_lockfile` are resolvable from the `terraphim` registry.
**Tracked as**: `terraphim/terraphim-ai#3592` (blocks `terraphim/terraphim-ai#3586`).

---

### Phase 1 — Durable execution core

**Step 1.1 — Types and errors, reusing the house contract**
**Files**: `crates/terraphim_execution/src/types.rs`, `error.rs`
**Description**: `ExecutionId`, `CommandKey`, `Generation`, `Cursor`, `EventKind`, `ExecutionEvent`, `ExecutionLimit`, and `ExecutionDocument` — the serialised shape of one execution. `Generation` is still meaningful even though the lock serialises writers: it detects a stale holder and makes the invariant explicit in the data, not only in the lock's behaviour.

**Do not invent a receipt shape or an error taxonomy.** Take them from `terraphim-build`:

- `terraphim_build::exit::ExitClass` for the failure taxonomy, and `SCHEMA_VERSION` / `CONTRACT_VERSION` for the document versions. `ExitClass` already covers what the capability plane needs — `PolicyDenied`, `DangerDenied`, `PolicyPoisoned`, `FeatureOff`, `LaneConflict`, `BudgetMissing`, `ConcurrencyLost`, `EvidenceMissing`, `TimedOut`, `BackendUnavailable` — so a denied capability and a lock contention are classified the same way everywhere in the fleet.
- `terraphim_build::receipt::Receipt` for the command-key receipt. Its `digest` is a sha256 over **canonical JSON** (keys sorted, insignificant whitespace removed) with the volatile keys (`digest`, `created_at`, `duration_ms`, `run_id`) excluded, so identical bodies produce identical digests and any evidence change changes the digest. `Receipt::verify` detects content altered against the recorded digest — and the house rule is explicit that this is **not** authentication.
- `terraphim_build::exit::envelope_json` / `render_human` / `emit` for the machine and human renderings of an outcome, and `error_null_iff_ok` so the error field is null exactly when the call succeeded.
- `terraphim_build::remedy_for` with `kg/remedies.json` (32 failure signatures, each `{remedy, retryable, owner, path}`) as the remedy catalogue the workspace surfaces alongside a sealed error.

`ExecutionError` adds only what the execution domain adds on top: `NotFound`, `CommandConflict`, `GenerationMismatch`, and `Locked` (which `ReceiptError::Locked` already models — map onto it rather than duplicating).

**Tests**: type construction, cursor roundtrip, serde stability of the document shape, and that a receipt written by the execution store verifies with `terraphim_build::receipt::verify` unchanged.
**Estimated**: 1 day.

**Step 1.2 — Document format and storage keys**
**Files**: `crates/terraphim_execution/src/document.rs`
**Description**: one JSON document per execution, written whole.

```json
{
  "execution_id": "exec_7f3a…",
  "organization_id": "org_1b2c…",
  "owner": { "kind": "member", "id": "u_9d4e…" },
  "generation": 7,
  "state": { },
  "limits": { "deadline_unix": 1730000000, "max_steps": 40, "max_cost_micros": 250000 },
  "events": [
    { "sequence": 1, "kind": "command", "source_id": 0, "actor": null,
      "payload": { }, "created_unix": 1730000000 }
  ],
  "next_sequence": 2,
  "truncated_before_sequence": 0,
  "commit_intent": [],
  "created_unix": 1730000000,
  "updated_unix": 1730000000
}
```

Keys follow the fleet's established convention (`agent_{id}/memory/current`): `execution/{organization_id}/{execution_id}`, plus `execution/cmdkey/{organization_id}/{sha256(command_key)}` → `{execution_id, payload_hash, status, receipt}`, plus an index `execution/index/{organization_id}`.

`truncated_before_sequence` is what lets a cursor older than the retained window be answered honestly: the reader reports that events were compacted rather than silently returning a gap. `commit_intent` carries the write-ahead intent for multi-entity commits (Phase 4).

Storage is `terraphim_persistence::DeviceStorage` — `fastest_op` raw read/write, exactly as TinyClaw's `CronStore` does. **The whole document is one blob, so one write commits state and events together.**
**Tests**: document round-trips through serde; a document above the 1 MB zstd threshold still round-trips; `truncated_before_sequence` is preserved.
**Estimated**: 1 day.
**Dependency**: Step 1.1.

**Step 1.3 — Locking: cross-process exclusion**
**Files**: `crates/terraphim_execution/src/lock.rs`
**Description**: use `terraphim_lockfile::LeaseLock::acquire(dir, key)` (non-blocking exclusive `flock`, `LeaseGuard`) to serialise read-modify-write on an execution and on the command-key registry. Lock keys derive from `(organization_id, execution_id)`. The lease is non-blocking, so contention is a normal outcome to handle, not a deadlock.

The house already has this precedent: `terraphim_build::receipt::Receipt::write` takes an exclusive lock (`create_new` on `runs/.lock`) **before** creating the run directory, and a contender receives `ReceiptError::Locked` — mapped to `concurrency_lost`/5 — with **no run directory created**. The execution store follows the same rule: acquire first, and on contention create nothing.

**Publication prerequisite**: `terraphim_lockfile` is **published** (`terraphim` registry, 1.21.2, verified consumable — see Phase 0 item 5), so no publication work is needed for it. `terraphim_build` itself is **not** published; it must be (Phase 0) before `terraphim_execution` in `terraphim-ai` can depend on it.

**flock is filesystem-scoped**, so this design assumes **one node on one filesystem** — which is Terraphim's self-hosted target, and is the v1 durability scope (decided 2026-11-17).

Takeover is nonetheless designed in from day one: the document carries `owner` and `generation`, and the generation check is what makes takeover safe. When multi-node arrives, the **lease** changes (from a local `flock` to an election over the shared store) and the **document shape does not** — the new owner increments the generation, and the previous owner's writes are refused by the check that already exists. That is why `generation` is kept even though the local lease already serialises writers: it makes the invariant explicit in the data, and it is the property takeover will rely on.
**Tests**: two concurrent writers to the same execution produce exactly one committed change; a held lease makes the second attempt fail fast rather than block; the lease is released on drop so a crash does not wedge the execution; a document written by one "owner" and then committed by another with a bumped generation is refused by the stale writer.
**Estimated**: 1 day.
**Dependency**: Step 1.2.

**Step 1.4 — Command-key idempotency**
**Files**: `crates/terraphim_execution/src/command.rs`
**Description**: under the command-key lease, read `execution/cmdkey/{org}/{sha256(key)}`. Absent → create `{execution_id, payload_hash, status: "pending"}`. Present with the same `payload_hash` and `status: "completed"` → **replay the stored receipt**. Present with a different `payload_hash` → **conflict**. Present with `status: "pending"` → the key is held by another request.

A retry therefore replays the original receipt and produces exactly one event — the same guarantee OpenBot gets from its command key, without a unique constraint.

The replayed receipt is a `terraphim_build::receipt::Receipt` with `verb` set to the command's verb, so a workspace receipt and a build receipt are the same document shape and both verify with the same `verify`.
**Tests**: same key + same payload → replayed receipt, one event; same key + different payload → conflict; two identical commands in parallel → one execution, one event.
**Estimated**: 1 day.
**Dependency**: Steps 1.2, 1.3.

**Step 1.5 — Generation-guarded commit**
**Files**: `crates/terraphim_execution/src/store.rs`
**Description**: under the execution lease, read the document, compare the caller's expected `generation` with the stored one, and on mismatch return `GenerationMismatch` **without writing**. On match, apply the state change, append the event, increment `generation`, and write the document whole.

The lock makes the check-and-write atomic between writers; the generation field makes it visible in the data and catches a stale holder that somehow bypassed the lock.
**Tests**: a stale generation is refused and leaves no event; the state change and its event are always both present or both absent after a crash; two concurrent commits with the same expected generation yield exactly one success.
**Estimated**: 2 days.
**Dependency**: Steps 1.2, 1.3.

**Step 1.6 — Event log and cursor pagination**
**Files**: `crates/terraphim_execution/src/events.rs`
**Description**: events live in the document's `events` array with a gap-free `sequence`. `events_after(cursor)` reads the document and returns events with `sequence > cursor.sequence`, in order, up to a limit. The cursor is opaque, like the fork's event-stream cursor: `(sequence, kind, source_id)`, encoded base64.

**Known cost**: reading the whole document to filter events is O(n) per read. For v1 that is acceptable — the retained window is capped (default 1000 events) and older events roll into segment documents `execution/{org}/{id}/events/{segment}` on demand. `truncated_before_sequence` makes an expired cursor answerable rather than silently wrong.

**Reuse note**: the fork's unified event stream already uses an opaque keyset cursor for exactly this reason — a five-way merge with OFFSET would drift. The same reasoning applies here.
**Tests**: ordering; gap-free sequences; cursor roundtrip; a cursor older than the retained window reports compaction rather than a silent gap; resumption from a stale cursor.
**Estimated**: 2 days.
**Dependency**: Step 1.5.

**Step 1.7 — Migrate the server's workflow state AND the conversation cache**

**Files.** `terraphim_server/src/workflows/mod.rs`, `terraphim_server/src/api.rs` and the route registration in `terraphim_server/src/lib.rs`. Replace the process-local workflow state and the registered conversation handlers’ `CONTEXT_MANAGER` cache with the durable execution and conversation documents. Step 2.4 supplies principal and organisation scoping once the identity boundary exists.

**Verification.** Through the registered HTTP routes, create a conversation, append a message, advance a workflow and record its cursor. Restart the real server with the same KV directory. Reopen both IDs, verify the message and event sequence, and reject a stale-generation write. Run the same reads for a different principal after Step 2.4. This step follows Steps 1.1–1.6.

---

### Phase 2 — Identity spine

**Step 2.1 — Wire `better-auth-rust` (with a session-store shim)**
**Note:** `AuthService::new(config, db, session_store: RedisSessionStore)` takes the **concrete** `RedisSessionStore` (`src/services/auth_service.rs:29`); there is no `SessionStore` trait anywhere in the crate. Taking it as-is adds a Redis dependency. The workspace must ship a **shim session store** in `terraphim_server` that implements the same surface over SQLite (and an in-memory variant for tests), and file the upstream change to make `SessionStore` a trait with a DB-backed and an in-memory implementation. `AppState` also has **no `Default` and no builder** — all 14 fields are required literals — so the shim also supplies that ergonomics for the workspace's own state.
**Files**: `terraphim_server/src/identity/mod.rs`, `Cargo.toml`
**Description**: construct `better_auth::adapters::axum::AppState` with the `auth`, `organization`, `agent_service` and `oauth` services; merge `auth_router(state)` into `build_router_with_security` alongside the existing `/auth/*` prefix.
**Tests**: `/auth/login` issues a session; `/workspace/orgs/{org_id}` requires it.
**Estimated**: 2 days.
**Gate**: `better-auth-rust` compiles against the server's axum version (0.8) — **verify this first**, it is the main integration risk.

**Step 2.2 — Security gate on the identity spine (must precede any merge)**
**Files**: `better-auth-rust/src/adapters/scim_routes.rs` (upstream fix, separate repo/PR), `terraphim_server/src/identity/mod.rs`
**Description**: two verified defects must be closed before the identity spine is merged.

1. **SCIM tenant isolation.** Keep SCIM disabled until the identity service enforces organisation-bound provisioning credentials, requires a provisioning role and passes cross-organisation isolation tests. Make the SCIM router independently selectable so that other authentication routes remain available. [better-auth-rust #9](https://git.terraphim.cloud/terraphim/better-auth-rust/issues/9)
2. **Postgres arms panic.** 147 of 183 `Database::PostgreSQL` match arms across `src/db/repositories/` are `todo!()`. The authentication service ships SQLite for v1 (see Key Design Decisions), so this is not a v1 blocker — but the failure mode must not be reachable: the server must **reject a Postgres `DATABASE_URL` at startup with a clear error** rather than accepting it and panicking on the first organization write.

**Tests**: a SCIM request with a valid token from org A against org B's path is refused (401/403); a SCIM request without a provisioning role is refused; the server refuses to start with a Postgres URL and names the reason.
**Estimated**: 2 days (1 day upstream fix + 1 day guard and exclusion).
**Dependency**: Step 2.1.

**Step 2.3 — `Principal` extractor and the `WorkspaceIdentity` facade**
**Files**: `terraphim_server/src/workspace/identity.rs`, `principal.rs`
**Description**: two parts.

*Principal extraction.* Resolve a session cookie or bearer token to a `Principal` — `Member`, `Agent` (with its PAT-vocabulary scope), or `Service`. better-auth-rust's `extract_auth_user` is `pub(crate)`, so either upstream it or re-implement the resolution with identical semantics (cookie **or** bearer, `__Host-` prefix, JWT validation).

*The `WorkspaceIdentity` facade.* Because the workspace's own KV documents are authoritative for workspace-domain reads, the identity entities that the workspace queries — **organisations, members, invitations, capabilities** — are mirrored into KV documents under `workspace/{organization_id}/…`. better-auth-rust's `OrganizationService` still performs the mutations (invite, accept, reject, cancel, remove member, update role); the facade writes the resulting state through to the KV document.

**Membership consistency.** Create a non-authorising pending membership, confirm the authentication-side mutation, then publish the confirmed membership in KV under its version guard. For removal, mark the KV membership denied before removing it in authentication. Persist the intent, reconcile interrupted operations idempotently and never expose a pending or revoked membership to workspace reads. Test both operations while a mutation is pending and after a simulated interruption using the real stores. The authentication service retains ownership of credentials and sessions.
**Tests**: a member removed in better-auth-rust disappears from the workspace's member list; a pending or failed add never authorises a workspace read; an interrupted removal stays denied and can be resumed; a cross-org list is empty.
**Estimated**: 3 days.
**Dependency**: Step 2.2.

**Step 2.4 — Org scoping on existing routes**
**Files**: `terraphim_server/src/api.rs`, `lib.rs`
**Description**: **correction to the earlier draft of this plan** — `terraphim_server/src/api_conversations.rs` is **dead code**: `lib.rs:128-136` never declares `mod api_conversations;`, so its 385 lines of OpenDAL-backed handlers are not compiled. The registered `/conversations*` handlers live in `api.rs` and all take `CONTEXT_MANAGER.lock().await`, whose `ContextManager.conversations_cache` is an in-memory `AHashMap`. Two consequences:

1. **Conversations are in-memory and do not survive a restart.** That is not a column to add — it is a storage change, and it belongs to **Phase 1** (the execution store), not to a `organization_id` column. Phase 1's Step 1.7 must therefore also migrate the conversation cache onto the durable store, keyed by `(organization_id, conversation_id)`.
2. **Org scoping is applied at the query layer**, which does not yet exist for conversations. Apply the authorised organisation and owner when listing documents in the durable store.

Also add `organization_id` and `owner_principal` to the `Conversation` model (`terraphim_types`), and make `ContextManager`'s cache a read-through over the durable store rather than the source of truth.
**Tests**: cross-org list returns empty; cross-org fetch returns 404, not 403 (no existence leak); a conversation survives a server restart; a conversation written under org A is invisible to org B.
**Estimated**: 3 days (2 days org scoping + 1 day durable migration, which overlaps Step 1.7).
**Dependency**: Step 2.3 and Step 1.7.

**Step 2.5 — Permission model (Resource / Action / Role / Policy)**
**Files**: `terraphim_server/src/workspace/policy.rs`, `store.rs`
**Description**: port OpenBot's `ability`-library model, not its TypeScript implementation: **Resource** (kind + actions + path, discoverable at `GET /workspace/orgs/{org_id}/resources`), **Rule** (`Allow`/`Deny` over actions × resources, optionally conditioned), **Policy** (a tree of rules giving one answer: allow/deny/no-answer), **Role** (a named policy; orgs may add their own). Serialised shape `{"_tag":"Rules","algorithm":"denyOverrides","rules":[...]}` so a policy can be stored and transported as JSON.

Check order, exactly: (1) the **platform ceiling** — deny rules only, applying in every organisation; (2) the **member policy** — the member's roles plus their own member policy; (3) the **token policy**, when the caller uses a user token. "A deny anywhere means no." The member policy and the token policy must *also* allow the call. **With no answer, the answer is no** — fail-closed.

**Tokens never do more than their member**: a token can do less, never more; removing a role from a member strips it from every token of that member. Policies are **re-read on every check**, so a role, member or token change takes effect at once.

**Lists apply the policy when selecting documents in the durable store** — a deny rule on one resource hides it from the list too, and a list the caller may not read is *empty*, not forbidden. Creating a resource still needs `write` on the full scope of that kind; list filtering never grants write.

Reuse the `Capability{resource, action, conditions}` vocabulary from better-auth-rust and map `CapabilityAction` onto the workspace action names. Workspace capability records are KV documents. Only the authentication service owns SQL tables.
**Tests**: deny-overrides; a policy with no answer refuses; the platform ceiling cannot be overridden by an org role; a token cannot exceed its member; removing a role strips it from that member's tokens; a list with a deny rule on one row hides that row and returns the rest empty; the policy is re-read per check (a role change takes effect on the next call).
**Estimated**: 4 days.
**Dependency**: Step 2.5.

**Step 2.6 — Audit trail**
**Files**: `terraphim_server/src/workspace/audit.rs`
**Description**: record permitted, refused and failed actions as audit documents, including actor, subject and the rule responsible for a refusal.
**Tests**: a refusal carries the causing rule; an allowed write is queryable by actor.
**Estimated**: 1 day.
**Dependency**: Step 2.5.

---

### Phase 3 — Workspace shell

**Step 3.1 — Bot model and routes**
**Files**: `terraphim_server/src/workspace/bots.rs`, `store.rs`
**Description**: `bot` document (id, organization_id, owner_principal, name, role, instructions, model, persona, skill_chain, capabilities, budget_monthly_cents, archived_at, revision). `GET/POST /workspace/bots`, `GET/PATCH /workspace/bots/{id}`, archive. Fields map 1:1 onto ADF's `AgentDefinition` so the projection is lossless.
**Tests**: CRUD; archive cascades to owned bots; revision increments; `expected` mismatch → 409.
**Estimated**: 3 days.
**Dependency**: Phase 2.

**Step 3.2 — ADF projection (decided 2026-11-17: ADF stays TOML)**
**Files**: `terraphim_server/src/workspace/adf_projection.rs`
**Description**: render workspace bot documents into an ADF TOML fragment; write it to the ADF config directory; the orchestrator's existing `include` glob picks it up. Bidirectional: read `AgentDefinition` back into rows so an operator-authored TOML agent is visible in the workspace. **The orchestrator's config loader is not rewritten** — its model is load-bearing across 20+ task branches.

**Precedence, stated so it cannot drift**: a **hand-edited TOML wins over a stale projection**. Each projected file records the content hash it was generated from; on the next projection a file whose hash still matches is regenerated, while a file an operator has edited is **left alone** and the divergence is surfaced in the workspace rather than silently overwritten. Operators must not lose work to a projection.
**Tests**: a created bot renders valid TOML that `OrchestratorConfig::from_file` accepts; an operator-authored TOML agent appears in `GET /workspace/bots` marked as operator-managed; **a hand-edited projected file is never overwritten** and the divergence is reported; regenerating an unmodified projected file is idempotent.
**Estimated**: 4 days.
**Dependency**: Step 3.1.
**Note**: the conflict rule matters — a hand-edited TOML must win over a stale projection, or operators will lose work.

**Step 3.3 — Bot memory view with visibility tags**
**Files**: `terraphim_server/src/workspace/memory.rs`
**Description**: expose ADF's `VersionedMemory` read-only through `/workspace/bots/{id}/memory`, adding OpenBot's `for:` visibility discipline over it: entries carry `for:person:<id>`, `for:bot`, `org:<id>`; an entry with no `for:` tag is invisible. The `for:` tags are written by the server, never by the model — the memory Bot cannot author them.
**Tests**: an entry without a `for:` tag is invisible to everyone; a `for:person:` entry is visible only to that person; a model-authored tag is rejected.
**Estimated**: 3 days.
**Dependency**: Step 3.1.

**Step 3.4 — Sharing and invitations**
**Files**: `terraphim_server/src/workspace/bots.rs`
**Description**: `/workspace/bots/{id}/invitations` and `/workspace/bot-invitations/accept`; a shared bot uses the access and app connections of the person it works for.
**Tests**: an invitation can be accepted once; the shared bot's effective owner changes to the accepter.
**Estimated**: 2 days.
**Dependency**: Step 3.1.

**Step 3.5 — Web UI**
**Files**: `desktop/src/routes/bots/`, `desktop/src/lib/stores.ts`
**Description**: bot list, bot detail (instructions, model, skills, budget), memory view, sharing.
**Tests**: component tests for list/detail/memory; the bot list reflects `GET /workspace/bots`.
**Estimated**: 4 days.
**Dependency**: Steps 3.1, 3.3.

---

### Phase 4 — Governed capability plane

**Step 4.1 — Grants bound to a task or chat**
**Files**: `terraphim_server/src/workspace/grants.rs`, `store.rs`
**Description.** Store scope, repository, approval identity, task or chat identity, expiry, status and provenance in the grant document. Distinguish an independently approved task from access inherited through a chat or repository grant.

**Approved on 7 December.** A separate explicit approval may permit one named task once in a denied repository. Other tasks remain denied, and the same task is denied after use. Without an underlying denial, an ordinary approval expires when its chat ends. Revoking a chat or repository grant ends permission inherited from that grant. An independently approved one-use task stays usable until consumed. No general precedence hierarchy or behaviour for already-running actions was decided. See [the owner’s grant decisions](https://git.terraphim.cloud/terraphim/terraphim-ai/issues/3590#issuecomment-128853). Record consumption with the action digest and use a guarded write so concurrent attempts cannot both succeed.
**Tests.** Run the three capability cases and a concurrent-usage test. Verify that the one successful consumption names the approved task and digest.
**Estimated**: 3 days.
**Dependency**: Phase 3.

**Step 4.2 — The four-step capability check**
**Note**: `terraphim_platform_runtime::PolicyPlanner` (`decide(&self, command, workspace)`) has **no principal parameter** and **no implementor exists** in the fleet, so it cannot express the ability model's actor semantics. The `PolicySet` from Step 2.5 is a **separate, new** vocabulary; the orchestrator and `gitea_runner` may adopt it later, but this plan does not retrofit `PolicyPlanner`.
**Files**: `terraphim_server/src/workspace/capability.rs`
**Description.** Evaluate platform and identity checks first. Apply [the owner’s grant decisions](https://git.terraphim.cloud/terraphim/terraphim-ai/issues/3590#issuecomment-128853) within repository task policy. A separate explicit named-task approval authorises that task once only. Keep the remaining human decider and evidence-bound rule flow.
**Tests**: the capability unit tests; a denial at step 1 creates no request.
**Estimated**: 3 days.
**Dependency**: Step 4.1.

**Step 4.3 — Requests and the decider chain**
**Files**: `terraphim_server/src/workspace/requests.rs`
**Description**: `request` document (id, bot_id, capability, status, revision, expires_at, decider_principal, chat). The owner chain is `person → top bot → … → bot`; a request travels **up** the chain, not the way the work came. A decider can only allow what it may do itself — if it lacks the capability, the request escalates further with its support. Answering commits decision + grant + rule + audit + notice together.
**Tests**: the request unit tests; escalation when the decider lacks the capability; a request nobody answers is denied after the org's timeout (default 24h).
**Estimated**: 5 days.
**Dependency**: Step 4.2.

**Step 4.4 — The pending-result contract**
**Files**: `terraphim_server/src/workspace/requests.rs`
**Description**: a pending capability returns `{"pending":"req_…","note":"…"}` immediately; the bot's turn continues; the answer arrives as a chat notice. A notice that is allowed causes the call to run with the same tool and arguments and **without re-checking**.
**Tests**: the pending-shape test; the notice runs the original call exactly once.
**Estimated**: 2 days.
**Dependency**: Step 4.3.

**Step 4.5 — Rules with a mandatory quote**
**Files**: `terraphim_server/src/workspace/rules.rs`
**Description**: plain-language rules per bot; a judge model reads the active rules and may allow or deny **only by quoting the rule text**; the server verifies the quote is a substring of a stored rule; a deny wins; a rule authored by a bot counts only if that bot is above in the owner chain. A judge failure produces no decision and escalates.
**Tests**: the quote-verification test; judge failure escalates, never allows; a self-authored rule by a lower bot is ignored.
**Estimated**: 4 days.
**Dependency**: Step 4.2.

**Step 4.6 — Usage and budgets in micro-USD**
**Files**: `terraphim_server/src/workspace/usage.rs`
**Description**: `usage_event` (id, organization_id, member_id, bot_id, user_token_id, chat_id, execution_id, source ∈ {turn, compaction, judge, bot_memory, other}, status ∈ {pending, confirmed, unknown}, tokens, cost_micros, reserved_micros, estimated_micros) and `budget` (scope: organization|member|bot|user_token, period: day|month, limit_micros).

**Failure surface reuses the house vocabulary**: capability denials classify as `ExitClass::PolicyDenied` (a grant or rule denied it) or `ExitClass::DangerDenied`; a policy that cannot be parsed is `PolicyPoisoned`; a disabled capability is `FeatureOff`; contention is `ConcurrencyLost`; a budget stop is `BudgetMissing`. `terraphim_build::remedy_for` with `kg/remedies.json` supplies the remedy catalogue. The workspace's sealed error records therefore read the same way as the build wrapper's. Unknown usage is `null`, never zero. An estimate is reserved before the call and kept as `estimated_micros` after. A confirmed receipt never charges twice. The metering interface is defined **independently** of `terraphim-llm-proxy`, with an adapter that maps the proxy's `BudgetManager` onto it.
**Tests**: the 3 usage unit tests; a confirmed receipt arriving twice charges once; an estimate is released when the call ends.
**Estimated**: 4 days.
**Dependency**: Phase 3 (needs bot and member ids).

**Step 4.7 — MCP permission hook**
**Files**: `terraphim-clients/crates/terraphim_mcp_server/src/lib.rs`
**Description**: the MCP server registers tools as a hand-written `Vec<Tool>` literal in `list_tools` and dispatches with a `match request.name.as_ref()` in `call_tool` — there is **no macro, no registry, and no per-tool permission hook**. Governing an MCP tool call therefore requires adding one: a `ToolGuard` consulted in `call_tool` before dispatch, which resolves the caller's `Principal` and runs the same four-step capability check. Without this, the capability plane governs only the workspace's own routes and an MCP client bypasses it entirely.
**Tests**: a tool call from an unscoped agent is refused with a reason naming the missing grant; a tool call from a permitted principal proceeds; the guard is consulted for every tool, not a subset.
**Estimated**: 2 days.
**Dependency**: Step 4.2.

**Step 4.8 — Feature-off contract**
**Files**: `terraphim_server/src/workspace/mod.rs`
**Description**: a feature registry; a disabled feature's routes answer `503 {"_tag":"FeatureUnavailable","feature":"…"}` with header `openbot-unavailable-feature`.
**Tests**: a disabled feature's route answers 503 with the right body and header; the route list does not change.
**Estimated**: 1 day.
**Dependency**: Step 4.1.

---

## Rollback Plan

| Phase | Rollback |
|-------|----------|
| 1 | The `WorkflowSessions` alias is retained for one release as a shim behind a feature flag `TERRAPHIM_EXECUTION_DURABLE=false`. Reverting the flag restores the in-memory path; existing execution documents are retained and can be read when the durable path is re-enabled. |
| 2 | Identity is additive: `/auth/*` routes are new and do not shadow existing ones. Rollback = remove the merge and the `Principal` layer; no existing route changes behaviour unless it was org-scoped, in which case the scope filter is behind `TERRAPHIM_ORG_SCOPE=false`. |
| 3 | Bot routes are new. The ADF projection writes only to a dedicated `adf/projected/` directory that the orchestrator's `include` glob points at; rollback = remove the include line. Hand-authored TOML is never touched. |
| 4 | Grants, requests and rules are new KV documents and new routes. Rollback = disable the feature in the feature registry; the routes then answer 503 `FeatureUnavailable` rather than disappearing, so clients keep a stable contract. Usage metering can be disabled independently (`TERRAPHIM_METERING=false`) with the server falling back to no metering rather than to estimated charges. |

**Feature flags** (all default-on except where noted):
- `TERRAPHIM_EXECUTION_DURABLE` — durable execution vs in-memory (default: on after phase 1 ships)
- `TERRAPHIM_ORG_SCOPE` — org-scoped queries vs unscoped (default: on)
- `TERRAPHIM_METERING` — usage recording (default: on)
- `TERRAPHIM_CAPABILITY_PLANE` — grants/requests/rules (default: on)

---

## Migration

### Storage Changes

**Phase 1 introduces no schema at all.** The execution store is OpenDAL KV: one JSON document per execution under `execution/{organization_id}/{execution_id}`, a command-key registry under `execution/cmdkey/{org}/{sha256(key)}`, and an index under `execution/index/{organization_id}`. The SQLite operator is reached through `DeviceStorage`, so the existing `terraphim_server` default (`sqlite`) applies with no configuration change and no migration.

**Phase 2 splits the stores by domain.** `better-auth-rust` keeps its own sqlx SQLite for **authentication only** — `users`, `sessions`, `accounts`, `api_keys`, `refresh_tokens`, `verifications`, `password_reset_tokens`, `passkey_credentials`, `two_factor` — created by its own migration runner (`run_sqlite_migrations`, 29 tables total). The **workspace domain** moves to the KV store: `workspace/{org}/organization`, `workspace/{org}/member/{user_id}`, `workspace/{org}/invitation/{id}`, `workspace/{org}/capability/{id}`, then phase 3's `workspace/{org}/bot/{id}`, `workspace/{org}/bot_invitation/{id}`, `workspace/{org}/bot_memory/{bot_id}`, and phase 4's `workspace/{org}/grant/{id}`, `workspace/{org}/request/{id}`, `workspace/{org}/rule/{id}`, `workspace/{org}/usage_event/{id}`, `workspace/{org}/budget/{id}`.

Each is a JSON document in the same idiom as phase 1's execution document, with a `schema_version` field, written under the same `flock` lease discipline. **There is no schema and no migration for any of them** — a shape change bumps `schema_version`, and a reader meeting an unknown version refuses rather than guessing.

**Phase 3 and 4 documents live in the same KV space** as phase 1's, using the same per-entity JSON-document convention (`workspace/{org}/bot/{id}`, `workspace/{org}/grant/{id}`, `workspace/{org}/request/{id}`). Multi-entity commits use the **write-ahead intent** carried in the request document: record the intent, write each target, clear it. A crash leaves a non-empty intent that any reader replays — idempotent, because each target write is a full overwrite.

**Consequence to accept**: there is no `schema_migrations` table and no down-migration path, because there is no schema. Document shape changes are versioned by a `schema_version` field on each document, and a reader that meets an unknown version refuses rather than guessing.

**better-auth-rust's migrations are not versioned either** (`migrate --revert` is a no-op stub) — that is its own issue, tracked separately, and it does not affect the KV documents.

### Data Migration

1. **Conversations** (phase 2): existing conversations have no organization. Assign them to a configurable `DEFAULT_ORGANIZATION_ID` (a single bootstrap org created by the setup program) and set `owner_principal` to the setup admin. No row is deleted.
2. **Existing ADF agents** (phase 3): read every `AgentDefinition` from the orchestrator's TOML and project it into `bot` documents marked `managed_by = 'adf_config'`. The projection then treats it as operator-managed and never overwrites it. This preserves the existing fleet with zero downtime.
3. **Existing grants**: none exist. No migration.

### Setup gate

Mirror OpenBot's `SetupRequired`: before the setup program runs, every route except `/health` answers `503 {"_tag":"SetupRequired"}`. Terraphim currently has no such gate — it would be a behavioural change for existing single-user deployments, so it is **feature-flagged** (`TERRAPHIM_SETUP_GATE=false` by default) and enabled only when multi-tenancy is switched on.

---

## Dependencies

### New Dependencies

| Crate | Version | Justification |
|-------|---------|---------------|
| `terraphim_execution` | path (workspace member) | Durable execution primitives — **no new external dependency** |
| `terraphim-build` | registry — **must be published** (private; absent from crates.io and the `terraphim` sparse index). Blocked on the `rch-common` licence decision (terraphim-build #164) — see Phase 0 | The house receipt / exit-class / envelope contract and the remedy catalogue |
| `terraphim_lockfile` | registry — **published, 1.21.2**, `yanked: false`, verified consumable by a scratch consumer | The flock lease |
| `terraphim_persistence` | registry (already a server dependency) | OpenDAL operators — the execution store's storage |
| `better-auth-rust` | path/registry (private) | Identity spine: orgs, members, invitations, capabilities, approvals. Brings `sqlx` for its own tables — **the workspace does not add sqlx** |

### Dependency Updates

| Crate | From | To | Reason |
|-------|------|----|--------|
| `axum` (server) | 0.8.7 | 0.8.7 | Unchanged — but **verify** `better-auth-rust`'s axum adapter matches before Step 2.1 |
| `tokio` | workspace | workspace | Unchanged |

---

## Software Release Definition (SRD)

### SRD Reference

| Field | Value |
|-------|-------|
| SRD ID | `terraphim/terraphim-ai#3585` (epic) with per-phase issues #3586–#3589, gate #3592, decisions #3590, scope #3593 |
| SRD Status | Draft |
| Target Release | Phase 1 → `terraphim-ai` 1.23.0; Phase 2 → 1.24.0; Phase 3 → 1.25.0; Phase 4 → 1.26.0 |

### SRD Traceability

| SRD Requirement | Design Section | Implementation Step | Test Coverage |
|-----------------|----------------|--------------------|---------------|
| REQ-EXEC-01 Durable execution survives restart | Architecture / Data Flow | Step 1.6 | `execution_survives_process_restart` |
| REQ-EXEC-02 Generation-guarded writes | API Design (`ExecutionStore::commit`) | Step 1.4 | `commit_rejects_stale_generation` |
| REQ-EXEC-03 Command-key idempotency | API Design (`claim_command`) | Step 1.3 | `claim_command_*` |
| REQ-EXEC-04 Cursor-based event log | API Design (`Cursor`, `events_after`) | Step 1.5 | `events_after_returns_ordered_gapless_sequence` |
| REQ-SEC-01 SCIM cannot cross tenants | Step 2.2 | Step 2.2 | `scim_token_cannot_cross_orgs` |
| REQ-SEC-02 Postgres URL refused at startup | Step 2.2 | Step 2.2 | `server_refuses_postgres_url_with_reason` |
| REQ-ID-01 Organizations, members, invitations | Architecture / Step 2.1 | Step 2.1 | `auth_router_merges_into_server_router` |
| REQ-ID-02 Every route has a principal | API Design (`Principal`) | Step 2.2 | `workspace_routes_require_a_principal` |
| REQ-ID-03 Org isolation in the query | Step 2.3 | Step 2.3 | `org_scoping_is_enforced_in_the_query` |
| REQ-BOT-01 User-owned bots | Step 3.1 | Step 3.1 | CRUD + cascade tests |
| REQ-BOT-02 Workspace bot becomes a live agent | Step 3.2 | Step 3.2 | `bot_creation_projects_to_adf_toml` |
| REQ-BOT-03 Readable memory with enforced visibility | Step 3.3 | Step 3.3 | `memory_entry_without_for_tag_is_invisible` |
| REQ-PERM-01 Resource/Action/Role permission model | API Design (permission model) | Step 2.4 | `deny_overrides`, `no_answer_refuses` |
| REQ-PERM-02 Platform ceiling cannot be overridden | Step 2.4 | Step 2.4 | `platform_ceiling_cannot_be_overridden` |
| REQ-PERM-03 Token never exceeds its member | Step 2.4 | Step 2.4 | `token_cannot_exceed_member` |
| REQ-PERM-04 Policy applied in the list query | Step 2.4 | Step 2.4 | `list_applies_policy_in_query` |
| REQ-CAP-01 Task and chat grant scopes | Step 4.1 | Step 4.1 | `repository_denial_allows_only_named_task_once`, `ordinary_approval_ends_with_chat`, `revoked_chat_or_repository_grant_preserves_separate_task` |
| REQ-CAP-02 Four-step capability check | Architecture / Data Flow | Step 4.2 | `repository_denial_allows_only_named_task_once`, `judge_failure_escalates_never_allows` |
| REQ-CAP-03 Owner-chain decider | Step 4.3 | Step 4.3 | `request_answer_commits_atomically` |
| REQ-CAP-04 Pending result, turn continues | Step 4.4 | Step 4.4 | `pending_result_shape_matches_contract` |
| REQ-CAP-05 Rules require a quote | Step 4.5 | Step 4.5 | `rule_judge_allow_requires_a_quote` |
| REQ-USG-01 Usage events in micro-USD | Step 4.6 | Step 4.6 | `usage_unknown_is_null_not_zero` |
| REQ-USG-02 Unknown usage never charges twice | Step 4.6 | Step 4.6 | `usage_confirmed_receipt_charges_once` |
| REQ-EXEC-05 Conversations survive restart | Step 1.7 | Step 1.7 | `conversation_survives_restart` |
| REQ-SEC-03 No Redis dependency | Key Design Decisions | Step 2.1 | `server_starts_without_redis` |
| REQ-SEC-04 MCP tool calls are governed | Step 4.7 | Step 4.7 | `mcp_tool_call_refused_without_grant` |
| REQ-FEA-01 Feature-off contract | Step 4.8 | Step 4.8 | 503 body + header test |

### SRD Validation Checkpoints

- [x] All SRD requirements mapped to design elements
- [x] SRD acceptance criteria reflected in the test strategy
- [x] SRD constraints incorporated into architecture
- [x] SRD dependencies documented and accounted for

---

## Performance Considerations

### Expected Performance

| Metric | Target | Measurement |
|-------|--------|-------------|
| Command claim | < 5 ms p99 | Read the command-key document and persist its claim under the per-key lease. |
| Generation-guarded commit | < 10 ms p99 | Read the leased execution document, check its generation and atomically replace it. |
| Event page (100 events) | < 20 ms p99 | Read the execution document and filter its bounded event window by sequence. |
| Capability check (no rules) | < 2 ms p99 | Grants loaded per bot; rules only consulted when no grant decides |
| Capability check (with judge) | < 3 s | Model call; runs only when steps 1–2 do not decide |
| Bot list (100 bots) | < 50 ms | Enumerate the organisation’s bot documents and apply the owner filter. |

### Benchmarks to Add

```rust
#[bench]
fn bench_claim_command(b: &mut Bencher) {
    let store = bench_store();
    let key = CommandKey("bench".into());
    b.iter(|| {
        let payload = serde_json::json!({"n": 1});
        futures::executor::block_on(store.claim_command(&key, &hash(&payload))).unwrap()
    });
}
```

---

## Open Items

| Item | Status | Owner |
|------|--------|-------|
| Replace `General:` markers with tracker references | **Done** — the tracker is **Gitea via `gtr`**, and every Avoid-At-All-Cost item names a real issue. No `General:` marker remains | Closed |
| Research questions | Eight answered on 17 November, with Q5 revised on 7 December. | [the owner’s grant decisions](https://git.terraphim.cloud/terraphim/terraphim-ai/issues/3590#issuecomment-128853) |
| `better-auth-rust` axum version compatibility with server's axum 0.8.7 | Pending — verify first in Step 2.1 | Implementer |
| **SCIM cross-tenant escalation** (`validate_scim_token` checks only JWT signature) | **Open — upstream fix needed in `better-auth-rust`** | Implementer (upstream PR) + Alex (merge) |
| **better-auth-rust Postgres arms are `todo!()`** (147 of 183) | Open — v1 is SQLite-only; implementing them is a separate workstream if Postgres support is wanted | Alex |
| Tenant-aware rate limiting and per-tenant webhook config absent from better-auth-rust | Open — not needed for v1 single-tenant-per-deployment, but a multi-tenant deployment will need them | Implementer |
| **`SessionStore` trait** — `AuthService::new` requires the concrete `RedisSessionStore`; no trait exists | Open — upstream change; the workspace ships a shim meanwhile | Implementer (upstream PR) + Alex (merge) |
| **`AppState::default()` / builder** — all 14 fields are required literals | Open — upstream ergonomics change | Implementer |
| **`extract_auth_user` is `pub(crate)`** — consumers must re-implement cookie/JWT resolution or upstream it | Open | Implementer |
| **`admin_middleware` is not applied by `auth_router`** — every `/admin/*` call fails with "Database not available" | Open — the workspace must layer it itself | Implementer |
| **`webauthn-rs` requires OpenSSL 3** — the crate cannot build on an OpenSSL 1.1 host | Open — make passkeys an optional feature | Implementer |
| **better-auth-rust's migration system is not versioned** (no `schema_migrations`, `migrate --revert` is a no-op stub) | Open — applies to the authentication database | Implementer |
| **`terraphim-build` is unpublished** — absent from crates.io and from the `terraphim` sparse index | **Open — blocks reusing the house receipt/exit contract.** The publish itself is now understood: cargo requires every dependency to carry a version requirement. `kache-core` is fixable (crates.io has 0.12.0, matching the pinned git tag). `rch-common` is **not** fixable mechanically — cargo strips the git spec and would demand crates.io `rch-common ^1.0.63`, which does not exist. Gated on the licence decision in terraphim-build **#164** | Implementer + Alex |
| ~~**`terraphim_lockfile` is unpublished**~~ | **Resolved 2026-11-17** — it is published at **1.21.2** and verified consumable from the `terraphim` registry. The earlier claim was wrong | Closed |
| Correct the standing gap report's AG-UI and architecture claims | Pending | Phase 0 |
| Spike S1 (durable core on OpenDAL KV) | Pending | Phase 0 |
| Spike S2 (better-auth-rust merge) | Pending | Phase 0 |
| Exact payload shapes for the OpenBot semantics we mirror (grant, request, rule, memory) — from OpenBot source, not prose (spike S5) | Pending | Phase 0 |

---

## Approval

- [ ] Technical review complete
- [x] **All Avoid At All Cost items trace to a tracker issue** — *done: every item names a real Gitea issue (`owner/repo#issue`); no `General:` marker remains. Tracker is Gitea via `gtr`.*
- [ ] Test strategy approved
- [ ] Performance targets agreed
- [ ] Approval gate passed: judge-panel GO (task-review profile, quick AND deep concur) or explicit human sign-off
