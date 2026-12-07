# Research Document: Closing the OpenBot Capability Gap in Terraphim

> **Repository edition, 7 December 2026.** Kairo wrote the original November report. This edition corrects storage, routes and OpenBot product attribution and records [the owner’s grant decisions](https://git.terraphim.cloud/terraphim/terraphim-ai/issues/3590#issuecomment-128853). A separate explicit approval may permit one named task once in a denied repository. Other tasks remain denied, and the same task is denied after use. Without an underlying denial, an ordinary approval expires when its chat ends. Revoking a chat or repository grant ends permission inherited from that grant. An independently approved one-use task stays usable until consumed. No general precedence hierarchy or behaviour for already-running actions was decided.

**Status**: Draft (awaiting gate review)
**Author**: Kairo (Terraphim)
**Date**: 2026-11-17
**Phase**: 1 of disciplined development (disciplined-research)
**Reviewers**: pending
**Input artifact**: [openbot-vs-terraphim-gap-2026-11-13.md](openbot-vs-terraphim-gap-2026-11-13.md) (capability audit)

---

## Executive Summary

OpenBot is not a plugin list — it is a **durable, multi-tenant, governed agent platform** built on an Effect-based durable workflow engine, PostgreSQL, and a 26-plugin host with a hard dependency graph. The earlier audit compared *surface names* and concluded "no AG-UI, no durable execution, no org layer." The first half of that was wrong and the second half was right for the wrong reason.

This research establishes three findings that reframe the entire gap:

1. **OpenBot has no AG-UI server-side.** The string "AG-UI" appears **zero times** in OpenBot's 747 KB developer manual corpus. AG-UI belongs to **CopilotKit/OpenBot** — the MIT-licensed *template and desktop client* — which is a **different repository** from **openbot-build/openbot**, the AGPL-3.0 server the docs describe. The earlier gap item "no AG-UI endpoint" was chasing a capability of the wrong product.
2. **Terraphim's deepest gap is durable execution, not feature breadth.** `terraphim_server`'s workflow state is `RwLock<HashMap<String, WorkflowStatus>>` — in-memory, lost on restart, no generation counter, no command-key idempotency, no takeover, no event log with cursors. OpenBot's entire model (`execution`, `generation`, `command key`, `observe(executionId, afterSequence)`) rests on a durable engine. **Terraphim cannot become a multi-tenant agent workspace without a durable execution substrate**, and no amount of REST surface compensates.
3. **Terraphim already owns the governance substrate — it just isn't wired.** The Gitea fork implements NIP-98 scoped agent identity, human-only enforcement, an audited event stream, path leases, resource slots, a per-agent inbox, a human decision gate and idempotency keys. `better-auth-rust` implements organizations, members, invitations, agents, capabilities and approval requests, with **SQLite via sqlx** and a ready Axum `auth_router(state) -> Router`. Terraphim's problem is **composition**, not invention.

> **Two defects in `better-auth-rust` shape Phase 2 and are verified by direct source inspection:**
> - **PostgreSQL is a stub** — 147 of 183 `Database::PostgreSQL` match arms across all 18 repository files are `todo!()` panics. The library is effectively **SQLite-only** today, so the v1 workspace tier must be SQLite (and the server must refuse a Postgres URL with a clear message rather than panic on first write).
> - **SCIM tenant isolation is a release blocker.** Keep SCIM disabled until the identity service enforces organisation-bound provisioning credentials, requires a provisioning role and passes cross-organisation isolation tests. [better-auth-rust #9](https://git.terraphim.cloud/terraphim/better-auth-rust/issues/9)

**Recommendation**: **Proceed**, with a four-phase programme. Do **not** attempt OpenBot feature-parity. Build the durable-execution substrate, then the identity spine, then the workspace shell, then the governed-capability plane — reusing the fork's and better-auth-rust's semantics verbatim.

---

## Essential Questions Check

| Question | Answer | Evidence |
|----------|--------|----------|
| Energizing? | Yes | Terraphim has every substrate for a governed agent platform except durable multi-tenancy. The gap is composition, not invention — the highest-leverage remaining work in the portfolio. |
| Leverages strengths? | Yes | The Gitea fork (NIP-98 identity, path leases, decision gate), ADF (per-agent memory, persona prompt composition, budgets), the LLM proxy (routing, metering, circuit breakers) and better-auth-rust (orgs, invitations, capabilities, approvals) are all existing, verified assets. |
| Meets real need? | Yes | OpenBot is AGPL-3.0-only with PostgreSQL + object storage as hard requirements and a separately-licensed governance layer. A Rust, single-binary, self-hosted alternative with an MIT/Apache-licensed core is a genuine market position — and Terraphim's own Gitea fork proves the governance primitives can be built natively. |

**Proceed**: Yes — 3/3.

---

## Problem Statement

### Description

Terraphim today is a **local-first semantic search and agent toolkit**: a Rust workspace server with a config-plane bearer key, a Svelte web UI, a CLI/MCP client family, an AI Dark Factory that orchestrates TOML-defined agents against a Gitea forge, a Gitea fork with agent-governance primitives, and an LLM proxy with routing and metering.

OpenBot is a **governed agent workspace**: organizations, members, invitations, SSO, user-owned Bots with private memory and an owner chain, per-Bot Grants and plain-language Rules, a decider hierarchy, durable executions with takeover and event cursors, Apps with OAuth grants, Vaults, Code Mode, Computers, Channels, triggers, budgets in micro-USD, and an audit trail — served over one API to Mac, Windows, web, iOS, Android, Slack and Teams clients.

Terraphim cannot be offered as an OpenBot alternative because it has **no notion of a user, an organization, a user-owned agent, or a durable unit of work.**

### Impact

- **Commercial**: without an org/member/user-token model there is no enterprise story, no per-seat pricing, no SSO, no per-org audit — the four things every OpenBot-versus-X comparison turns on.
- **Technical**: every multi-tenant feature (grants, approvals, budgets, memory isolation, audit) presupposes a *principal* and a *durable execution*. Terraphim has neither, so each feature would need its own bespoke substrate.
- **Operational**: the in-memory workflow map means any restart loses running work — unacceptable for anything billed or audited.

### Success Criteria

1. `terraphim_server` has a **durable execution store** with a stable execution ID, a generation counter, command-key idempotency, and a cursor-based event log that survives restart.
2. A request carries a **principal** (member, agent, or service), and every workspace resource is **org-scoped**.
3. A user can **create a Bot**, give it instructions, see it in a list, and have it run work — with the Bot owned by a person and visible in a UI.
4. A Bot that calls a governed capability produces a **request** a human can answer, and the answer is recorded and auditable.
5. The whole thing is **self-hosted with a single binary and no PostgreSQL dependency** — Terraphim's existing differentiator, which OpenBot itself cannot offer.

---

## Current State Analysis

### Existing Implementation — what Terraphim actually has

**Verified against `gitea/main` of each repository, not local working copies.** Several local checkouts sit on stale task branches; the earlier audit's `terraphim-ai` 33-member figure came from exactly that error.

#### 1. The server (`terraphim-ai`, `gitea/main`, 24 workspace members)

| Fact | Evidence |
|------|----------|
| 42 unique REST paths + 10 workflow routes | `terraphim_server/src/lib.rs`, `src/workflows/mod.rs` |
| **Zero user/org routes.** Auth is a single bearer key on the config plane only | `terraphim_server/src/config_plane.rs:159-215` — `ConfigAuth::ApiKey`, `constant_time_eq` on a SHA-256 digest, host must be loopback or allowed |
| **Workflow state is in-memory** | `src/workflows/mod.rs:204` — `pub type WorkflowSessions = RwLock<HashMap<String, WorkflowStatus>>` |
| `AppState` has three fields | `src/lib.rs:176-183` — `config_state`, `workflow_sessions`, `websocket_broadcaster` |
| The registered conversations are process-local and ownerless. They do not survive restart. | `terraphim_server/src/lib.rs` routes to `api.rs`, whose handlers use `CONTEXT_MANAGER`. The separate persistence module is unregistered. |
| SQLite is already the default persistence | `Cargo.toml` — `default = ["sqlite", "embedded-assets"]`; `terraphim_persistence` is OpenDAL-based (`memory`, `dashmap`, `sqlite`, `redis`, `s3`, `redb`, `ipfs`) |
| **No principal anywhere** — a search of `terraphim_server/src/` for `Principal`, `principal`, `user_id`, `owner_user` returns **zero files**. Confirmed absence, not an inference. | `git grep -lE 'Principal\|principal\|user_id\|owner_user' gitea/main -- terraphim_server/src/` → empty |
| **No relational schema in the server today** — `terraphim_server` contains **no `.sql` file and no migration directory**; all persistence goes through `terraphim_persistence`'s OpenDAL key-value operators. A workspace schema therefore needs its own relational layer, not an extension of an existing one. | `git ls-tree -r --name-only gitea/main -- terraphim_server | grep -iE '\.sql\|migration'` → empty |
| A Svelte web UI is embedded in the binary | `terraphim_server/dist/`, `rust-embed`; Tauri shell removed in `e3e6a2633` |

#### 2. The Gitea fork (`terraphim/gitea`, upstream Gitea 1.27.3) — the governance substrate

Nine fork-only subsystems, all confirmed present on `origin/main` via `git cat-file`:

| Subsystem | What it gives | Path |
|-----------|---------------|------|
| NIP-98 agent identity | Agents authenticate as themselves; `Scope` in **PAT vocabulary**; a key with no scope can never authenticate | `models/agent/key.go:34-49`, `services/agentauth/nip98.go` |
| Human-only enforcement | `reqHumanAuth()` refuses agent signatures on credential-bearing endpoints so a leaked key cannot re-enrol or revoke itself | `routers/api/v1/api.go:378-461` |
| Agent audit log | `AuditEvent` with signed method, absolute URL, payload hash; row written *before* the handler, outcome recorded after | `models/agent/audit.go:47-67` |
| Unified event stream | Five-way union (action, agent_audit, comment, review, status) with an **opaque keyset cursor** — OFFSET would drift across a five-way merge | `services/repoevent/event.go:61-85` |
| Path leases | Glob-resolved path leases; **fail-open** pre-receive enforcement — a coordination outage must not become a delivery outage | `services/robot/path_lease_enforce.go:5-12` |
| Resource slots | Capacity-limited shared resources | `models/issues/resource_slot.go` |
| Per-agent inbox | Typed message/decision kinds, 7-day sweeper | `services/robotinbox/mailbox.go` |
| Human decision gate | Propose → approve → consume; **no decide route for arbitrary callers** — humans decide by comment in the UI | `routers/api/v1/robot/decision.go` |
| Idempotency keys | Guarded insert on (user, endpoint, key); replays the handler's **own verbatim response** | `services/robot/idempotency.go:4-21` |

This is the single strongest overlap with OpenBot: it solves *the same problem* (who may do what; how does an agent ask a human) from the server side, where OpenBot solves it in its user-facing ability policy model and governed requests.

#### 3. `gitea-robot` / `gtr` — the agent-facing client

43 MCP tools, 51 CLI verbs. Brandes betweenness + PageRank triage matrix over the issue-dependency graph; TTL claims with liveness reclaim; fail-open pre-commit lease hook; supervised `slot run` that heartbeats the permit while the child runs; agent-to-agent `mail` with a marker protocol the server's notifier turns into inbox items; NIP-98 signing with a 60s clock-skew check; `doctor` probe suite where the worst verdict wins; one uniform `{verb:false, reason, detail}` failure contract.

#### 4. ADF (`terraphim/terraphim-agents`) — the agent runtime

- `AgentDefinition` (`config.rs:859`): `name`, `layer` (Safety/Core/Growth), `cli_tool`, **`task`**, `schedule` (cron), `model`, `default_tier`, **`capabilities`**, `max_memory_bytes`, **`budget_monthly_cents`**, `provider`, **`persona`**, `terraphim_role`, **`skill_chain`**, `sfia_skills`, fallback provider/model. Keys are project-scoped.
- Prompt composition (`spawn_impl.rs:342-400`): persona rendering → skill-chain injection → **prior-lessons injection** → KG-tier routing → sanitized system prompt.
- Per-agent memory: `VersionedMemory` at key `agent_{id}/memory/current` — short-term (bounded 100) + long-term (importance-promoted) + working + episodic + semantic, versioned snapshots, `MemoryEvolutionViewer` timeline.
- Per-agent budget: `BudgetVerdict` = NoBudgetCap / WithinBudget / NearExhaustion / Exhausted, monthly reset.
- Declarative flows: `StepKind` = Action / Agent / Gate / Checkpoint / **`Verifier{n_judges, survive_count}`** (parallel judges, majority survival).
- **Configuration is TOML files**, not a database: `OrchestratorConfig::from_file` (`config.rs:1845`), `agents: Vec<AgentDefinition>`.

#### 5. `better-auth-rust` — the identity spine (verified implemented, not planned)

This library is **substantially more complete** than the earlier audit implied. Its SQLite migration path creates 25+ tables including:

- `organizations(id, name, slug UNIQUE, logo, created_by, created_at)` — `src/db/migrations.rs:146`
- `organization_members(id, organization_id, user_id, role, created_at, UNIQUE(organization_id, user_id))` — `:159`
- `invitations`, `teams`, `team_members` — `:294`, `:338`
- `agents`, `api_keys`, `capabilities` — `:45`, `:69`, `:88`
- `approval_requests(id, agent_id, action, resource_id, resource_type, context, status, requested_by, approved_by, denied_by, denied_reason, created_at, expires_at, completed_at)` — `:119`
- `passkey_credentials`, `two_factor`, `projects`, `project_members`, `user_capabilities`, `admin_audit_log` — `:440`, `:496`, `:540`, `:564`

Backends: **SQLite (sqlx, default), PostgreSQL, MySQL, MongoDB, Redis session store, plus an in-memory fallback** — `src/db/mod.rs:60-160`. `Database::new` auto-detects from URL scheme.

Axum adapter (`src/adapters/axum.rs`): `pub fn auth_router(state: AppState) -> Router` — a **drop-in Axum router**. `AppState` composes optional `auth`, `oauth`, `organization`, `email_otp`, `two_factor`, `admin_service`, `passkey`, `sso_service`, `agent_service`, `x402_verifier` services, so routes appear only when the corresponding service is configured. It exposes `/auth/signup|login|logout|refresh|me|csrf`, OAuth, email-OTP, 2FA, passkeys, SSO/SAML, SCIM, and **20 `/auth/organization/*` routes** (create, full, update, delete, set-active, list, invite-member, accept-invitation, reject-invitation, cancel-invitation, list-invitations, list-members, remove-member, update-member-role, add-member, leave, has-permission, check-slug, get-active-member, plus 7 team routes).

**Constraint discovered**: the SQL is **dialect-dependent** — `ON CONFLICT(team_id, user_id) DO NOTHING` (Postgres) in `team_repository.rs:453` coexists with `INSERT OR IGNORE INTO` (SQLite) in `webhook_replay_repository.rs:37,52`. Migrations are split per backend (`run_sqlite_migrations` vs `run_postgres_migrations`). Any new table must be added to **both** dialects.

**Two verified defects that constrain Phase 2** (both confirmed by direct source inspection, not inference):

1. **PostgreSQL is a stub.** Of the **183** `Database::PostgreSQL` match arms across `src/db/repositories/`, **147 are `todo!()` panics** — every one of the 18 repository files has Postgres arms that panic rather than execute. `organization_repository.rs:170` is representative: `Database::PostgreSQL(_) => todo!(),` with a full MySQL implementation and a MongoDB implementation beside it. The SQLite arms are implemented. **better-auth-rust is therefore effectively a SQLite library today**; its Postgres support is a schema, a pool and a migration runner, but not a working data path. This is the single most important fact for the storage decision: a Postgres deployment of the workspace would panic on the first organization write.

2. **SCIM tenant isolation.** Keep SCIM disabled until the identity service enforces organisation-bound provisioning credentials, requires a provisioning role and passes cross-organisation isolation tests. The workspace must be able to mount the other authentication routes without SCIM. [better-auth-rust #9](https://git.terraphim.cloud/terraphim/better-auth-rust/issues/9)

Also noted: nothing in the crate is tenant-aware for rate limiting (`src/adapters/rate_limit.rs` keys on client address/token, not organisation), and `WebhookService` takes a single global `Vec<WebhookConfig>` rather than per-tenant configuration.

#### 6. `terraphim-llm-proxy` (v0.1.20, FSL-1.1-MIT, sponsor-only)

Model plane: Anthropic Messages + OpenAI chat + batches + files + models; 10 provider clients; 4 routing strategies (FillFirst / RoundRobin / LatencyOptimized / CostOptimized) over 10 routing scenarios; per-provider circuit breakers + health monitor + background probing; per-model concurrency caps; 429/5xx model parking; SSRF protection; WASM routing modules; `BudgetManager` with cost history/analytics; `management/spend.rs`; OAuth for Claude/OpenAI/Gemini/Copilot/xAI + Codex/Grok token import; HMAC webhook signing.

### Data Flow — today

```
Client ──HTTP──▶ terraphim_server (Axum)
                   ├─ /config*        → bearer key → ConfigPlane → terraphim_config (TOML + SQLite via DeviceStorage)
                   ├─ /documents      → DeviceStorage (OpenDAL: memory→dashmap→sqlite→…)
                   ├─ /chat           → LLM provider (direct, NOT via llm-proxy)
                   └─ /workflows/*    → in-memory RwLock<HashMap> + WebSocket broadcast
                                          ▲ state lost on restart
```

```
ADF orchestrator ──▶ OrchestratorConfig::from_file (TOML)
                      └─ spawn_agent(&AgentDefinition)
                           ├─ persona + skill_chain + lessons → prompt
                           ├─ VersionedMemory (DeviceStorage, agent/{id}/memory/current)
                           └─ CLI tool (claude/codex/...) in a tmux/worktree

gtr ──HTTP──▶ Gitea fork /api/v1/robot/*  (leases, slots, inbox, decisions, idempotency)
             └─ NIP-98 signed agent identity
```

### Integration Points

| Integration | Protocol | Status |
|-------------|----------|--------|
| Server ↔ LLM providers | direct HTTP | live, **bypasses llm-proxy** — no centralised metering or routing |
| Server ↔ clients | REST + WS | live, single-tenant |
| ADF ↔ forge | Gitea REST + `gtr` | live, project-scoped, file-configured |
| ADF ↔ LLM | CLI subprocess | live, no shared proxy |
| Identity | **none in the server** | `better-auth-rust` exists, unwired |
| Durable execution | **none** | in-memory map |

### What OpenBot actually is (authoritative source: `openbot-build/openbot` 747 KB manual)

The plugin table is authoritative — **26 plugins**, 6 of which can never be off. (The page's prose says "OpenBot has 27 plugins"; the table, the published `plugin-*` package list, and the server's own preset declaration all enumerate **26**. The prose is an off-by-one. Verified by counting the table rows in the corpus: 26, of which 6 carry "Needed = Yes".)

`audit`, `platform`, `organization`, `access`, `sso`, `auth`, `authorization`, `models`, `files`, `artifacts`, `bots`, `capabilities`, `work`, `chats`, `channels`, `apps`, `code`, `vaults`, `computers`, `triggers`, `billing`, `settings`, `mail`, `turn-limiter`, `time-limiter`, `token-limiter`.

- **Required (never off)**: `audit`, `platform`, `organization`, `access`, `auth`, `authorization`.
- **Off by default**: the three limit plugins.
- **Dependency graph**: a plugin starts only when every plugin it needs is on; two plugins may need each other (`bots` ↔ `chats`).
- **Plugin-off contract**: routes stay in the API but answer `503 {"_tag":"FeatureUnavailable","feature":"…"}` with an `openbot-unavailable-feature` header; `/openapi.json` does **not** change.
- **Durable execution**: `execution` = stored work with a stable ID; a **command key** names one request (retry reuses it, changed input fails); a **generation** counter prevents an old owner committing; `observe(executionId, afterSequence)` reads an ordered event log, with PostgreSQL notifications waking readers and the log itself as source of truth.
- **Identity**: `ExecutionIdentity` keeps resource owner, current actor, original token, Bot, delegation and source execution **separate**; a child keeps all limits of its source and others may only add limits. `ServiceIdentity` names a platform- or org-owned service with no member ID.
- **Capability check order**: (1) the member's own permissions, (2) Grants (deny wins), (3) Rules read by a judge model that must **quote** the rule, (4) the decider above in the **owner chain**. "When no step decides, the call does not run. It never runs without a decision."
- **Owner chain**: `person → Assistant → Programmer → Scout`. A request travels *up* the chain, not the way the work came. A decider can only allow what it may do itself.
- **Grants**: exact, machine-checked. Fields: `capability{action,target,arguments}`, `effect` (allow/deny), `scope` (`once`/`chat`/`lifetime`), `grantedBy`, `parent`, `chat`, `status` (`active`/`used`/`revoked`). Revoking a Grant revokes every Grant derived from it.
- **Rules**: plain-language sentences evaluated by a judge model that must quote the text; deny wins; a Rule written by a Bot counts only if that Bot is above in the owner chain.
- **Pending semantics**: the Bot's tool call returns `{"pending":"req_…","note":"…"}` **immediately**; the Turn continues; the answer arrives later as a Chat notice. A Turn never waits for a decision.
- **Memory**: three layers — `fact` (sources are Items), `observation` (from other entries, `confidence` 0–1), `pinned` (a person said to remember). Visibility is by `for:` tags the memory Bot **cannot** write (`from:<userId>`, `for:person:<userId>`, `for:channel:<channelId>`, `for:bot`, `org:<organizationId>`, `chat:<id>`, `app:<tool>`). "Nobody sees an entry without one."
- **Usage**: micro-USD (1 USD = 1,000,000 µUSD). One usage event per model call with `source` ∈ {turn, compaction, judge, bot_memory, other}; `status` ∈ {pending, confirmed, unknown}; unknown usage is `null`, never zero; an estimate is held in `reservedMicros` before sending and kept in `estimatedMicros` after. Budgets per organization/member/Bot/user-token, per day or month.
- **Vaults**: "Open secrets only at the call boundary"; saves item IDs and allowed fields, never secret values.
- **Setup gate**: before the setup program runs, every route except `/health` answers `503 {"_tag":"SetupRequired"}`.

- **The permission model** (`/permissions`) is **not** CEL and **not** a bespoke policy language — it is the [`ability`](https://github.com/nmnmcc/ability) library's model (a **TypeScript** authorization library, Apache-2.0, so a *model to port*, not a Rust crate to adopt). Four parts: **Resource** (a kind with actions and a path, listed by `GET /v1/organization/resources`), **Rule** (`Allow`/`Deny` for actions on resources, with a condition), **Policy** (a tree of rules giving one answer: allow, deny, or no answer), **Role** (a named policy; orgs may add their own). The serialised shape is `{"_tag":"Rules","algorithm":"denyOverrides","rules":[{"_tag":"Allow","actions":["read"],"resources":["Chat"]}]}`.
  - **Check order**: (1) the **platform ceiling** — deny rules only, applying in every organisation; (2) the **member policy** — the member's roles plus their own member policy; (3) the **token policy**, when the caller uses a user token. "A deny anywhere means no." The member policy and the token policy must *also* allow the call. **With no answer, the answer is no** — fail-closed.
  - **Tokens never do more than their member**: a token can do less, never more; if an administrator removes a role from the member, every token of that member loses it too.
  - **Policies are re-read on every check**, so a role, member or token change takes effect at once.
  - **Lists apply the policy as a condition in the database query itself** — a deny rule on one resource hides it from the list too. A list the caller may not read is *empty*, not forbidden. Creating still needs `write` on the full scope of that kind; list filtering never grants write.
  - Known resource/action pairs include `Chat.read|write|run`, `File.read|write`, `Request.resolve`, `Bot.read|write|delegate`, plus `Budget`, `Trigger`, `App`, `Vault`, `Computer` and more.

---

## Constraints

### Technical Constraints

| # | Constraint | Source |
|---|-----------|--------|
| T1 | **No durable execution substrate exists.** Server workflow state is `RwLock<HashMap<String, WorkflowStatus>>` — in-memory, lost on restart, no generation counter, no command-key idempotency, no takeover, no cursor-based event log. | `terraphim_server/src/workflows/mod.rs:204` |
| T2 | **The server has no principal.** Auth is a single bearer key guarding only `/config*`; every other route is unauthenticated. | `terraphim_server/src/config_plane.rs:159-215` |
| T3 | **ADF agents are TOML files, not rows.** `OrchestratorConfig::from_file` + `include` globs. There is no per-user, per-org agent store, and no runtime agent CRUD API. | `terraphim-agents/crates/terraphim_orchestrator/src/config.rs:119, 1845` |
| T4 | **better-auth-rust SQL is dialect-dependent.** `ON CONFLICT` (Postgres) and `INSERT OR IGNORE` (SQLite) coexist; migrations are per-backend. This constraint applies to the authentication library; the workspace persists KV documents. | `better-auth-rust/src/db/repositories/team_repository.rs:453`, `webhook_replay_repository.rs:37,52`, `src/db/migrations.rs` |
| T9 | **better-auth-rust's Postgres data path does not exist.** 147 of 183 `Database::PostgreSQL` match arms in `src/db/repositories/` are `todo!()` panics across all 18 repository files. The library is effectively SQLite-only today. | `organization_repository.rs:170` and 17 sibling files; counted across the tree |
| T10 | **SCIM tenant isolation and provisioning authority must be enforced before deployment.** Keep SCIM disabled until the identity service enforces organisation-bound provisioning credentials, requires a provisioning role and passes cross-organisation isolation tests. | [better-auth-rust #9](https://git.terraphim.cloud/terraphim/better-auth-rust/issues/9) |
| T5 | **The workspace crates live in different repositories with different release trains.** `terraphim-ai` (24 members), `terraphim-clients` (11), `terraphim-agents` (13 crates), `terraphim-config-persistence`, `terraphim-service`. Cross-repo changes need coordinated releases. Note `terraphim-core` **does not exist on disk** — its crates (`terraphim_types`, `terraphim_automata`, `terraphim_rolegraph`) are consumed from the `terraphim` registry only. | Workspace manifests of each repo; `crates/RELOCATED.md` |
| T6 | **`terraphim-llm-proxy` is FSL-1.1-MIT sponsor-only** and is not consumed by `terraphim_server` today — the server talks to providers directly. | `terraphim-llm-proxy/Cargo.toml`, `LICENSE`; `terraphim_server/Cargo.toml` deps |
| T7 | **11 capable crates are not on crates.io**, and `terraphim-tinyclaw`, `terraphim-agents`, `better-auth-rust`, `terraphim-llm-proxy` are private on Gitea. | crates.io API checks; Gitea org repo listing |
| T8 | **The Tauri desktop client is stale** (last push 2026-04-22); the Svelte UI in `terraphim_server` is the live one. | `terraphim-ai-desktop` GitHub repo |
| T11 | **better-auth-rust requires Redis at runtime.** `AuthService::new(config, db, session_store: RedisSessionStore)` takes the **concrete** `RedisSessionStore` struct; there is no `SessionStore` trait and no alternative implementation anywhere in the crate. A workspace identity spine therefore means a **Redis dependency**, which collides with Terraphim's single-binary self-hosting position. | `better-auth-rust/src/services/auth_service.rs:29`, `src/db/redis_session_store.rs:94`; `git grep 'trait SessionStore'` → no hits |
| T12 | **The live `/conversations` routes are in-memory only.** `terraphim_server/src/api_conversations.rs` (385 lines of OpenDAL-backed handlers) is **never compiled** — `lib.rs:128-136` declares only `mod api; pub mod config_plane; mod error; pub mod workflows;`, with no `mod api_conversations;`. The registered handlers (`api.rs:2116-2312`) all take `CONTEXT_MANAGER.lock().await`, a `static LazyLock<Mutex<ContextManager>>` whose `conversations_cache` is an `AHashMap`. **Conversations do not survive a restart.** | `lib.rs:128-136`, `api.rs:1971`, `api.rs:2121-2312`, `terraphim_service-1.21.1/src/context.rs:46-50` |
| T13 | **The server has no middleware stack.** No `TraceLayer`, no auth layer, no rate-limit layer, no request-id layer — only `tower_http::cors`. The only guarded surface is `/config*`. | `git grep 'TraceLayer\|tower_http' gitea/main -- terraphim_server/src/` → `tower_http::cors` only |
| T14 | **better-auth-rust's `AppState` has no `Default` and no builder.** All 14 fields are required literals (`src/adapters/axum.rs:89-124`), and `extract_auth_user` is `pub(crate)` — not public — so a consumer must re-implement cookie/JWT resolution or upstream it. | `src/adapters/axum.rs:89-124`, `:426` |
| T15 | **Org context is never persisted.** `Session.active_organization_id` exists in the schema and the migration, but `POST /auth/organization/set-active` never writes it. `AuthService` holds no org state, so a consumer must add its own org-context extractor. | `src/db/migrations.rs:331`, `:690`; `src/adapters/axum.rs:1276-1283` |
| T16 | **better-auth-rust's approvals are in-memory and unrouted.** `ApprovalService` keeps state in memory; `ApprovalRequestRepositoryTrait` is DB-backed and public, but no HTTP route exists and `AppState` has no approval field. | `src/services/approval_service.rs`, `src/db/repositories/approval_request_repository.rs:13` |
| T17 | **The MCP server has no per-tool permission hook.** Tools are a hand-written `Vec<Tool>` literal in `list_tools` plus a `match request.name.as_ref()` in `call_tool` — no macro, no registry, no scope or permission hook. Governing an MCP tool call requires adding one. | `terraphim-clients/crates/terraphim_mcp_server/src/lib.rs` (`list_tools`, `call_tool`) |
| T18 | **`PolicyPlanner` cannot express actor semantics.** Its signature is `decide(&self, command: &str, workspace: &Workspace)` — no principal, no initiator, no target. And **no implementor of the trait exists anywhere in the fleet**. | `terraphim-ai/crates/terraphim_platform_runtime/src/policy.rs:26-33` |
| T20 | **`terraphim-build` already defines the house contract** — `exit::ExitClass` (21 fixed exit numbers), `envelope_json`/`render_human`/`emit`, `error_null_iff_ok`, `SCHEMA_VERSION`+`CONTRACT_VERSION`; `receipt::Receipt` with a **deterministic sha256 digest over canonical JSON** (volatile keys removed), `verify`, and a `write` that takes an **exclusive lock before creating the run directory** (contender → `ReceiptError::Locked` → `concurrency_lost`/5, nothing created); and `kg/remedies.json`, a **32-entry failure-signature catalogue** (`{remedy, retryable, owner, path}`). Reuse it rather than inventing a parallel vocabulary. | `terraphim-build/src/exit.rs`, `src/receipt.rs`, `kg/remedies.json` |
| T21 | **`terraphim-build` is unpublished** — absent from crates.io *and* from the `terraphim` sparse index. *(Corrected 2026-11-17: `terraphim_lockfile` **is** published at 1.21.2 and verified consumable from the registry; the earlier "both are unpublished" claim was wrong — being a path dependency inside `terraphim-agents` describes the consumer, not the crate's registry presence.)* A crate in `terraphim-ai` cannot depend on `terraphim-build` until it is published. | `.../api/packages/terraphim/cargo/te/rr/terraphim-build` → "package does not exist" |
| T19 | **Only `sqlite` and `s3` OpenDAL arms are compiled in.** The `dashmap`/`redb`/`redis`/`ipfs` arms are feature-gated and no crate in the fleet enables those `services-*` features, so they fall through to the `_` arm and return a **memory** operator. | `terraphim-config-persistence/crates/terraphim_persistence/src/settings.rs:206-341` |

### Business Constraints

| # | Constraint | Source |
|---|-----------|--------|
| B1 | OpenBot is **AGPL-3.0-only** with PostgreSQL + object storage as hard requirements and a **separately licensed** governance layer (CopilotKit Intelligence). Terraphim's MIT/Apache core plus single-binary self-hosting is a genuine differentiator. | OpenBot manual: "OpenBot uses `AGPL-3.0-only`"; README: "PostgreSQL and object storage are the only required outside services" |
| B2 | ~~**No Linear access from this session**~~ — **Resolved 2026-11-17: the tracker is Gitea, via `gtr`.** Design traceability markers name real Gitea issues in the form `owner/repo#issue`; no `General:` markers remain. | superseded — `terraphim-linear team list` error |
| B3 | Terraphim's existing governance work is **scoped to the Gitea forge**, not to a general workspace. Generalising it is new work, not configuration. | Fork subsystem inventory |

### Non-Functional Requirements

| Requirement | Target | Current |
|-------------|--------|---------|
| Execution durability | Survive process restart, node takeover | **None** — in-memory map |
| Idempotency | Retry replays the same answer | None at the server (exists in the fork) |
| Multi-tenancy isolation | Every workspace resource org-scoped | None |
| Tenant secret handling | Secrets never in transcript/logs; item IDs only | Hook redaction only |
| Single-binary self-host | No PostgreSQL required | Holds (SQLite default) |
| Audit completeness | Every governed action queryable with actor + subject | Fork-only (`agent_audit`) |

---

## Vital Few (Essentialism)

### Essential Constraints (max 3)

| Constraint | Why It's Vital | Evidence |
|------------|----------------|----------|
| **1. A durable execution substrate with a principal** | Every OpenBot-plausible feature — grants, approvals, budgets, memory isolation, audit, resumable chats — needs a stable unit of work with an owner and a generation. Terraphim has neither. Without this, the other work is scaffolding with nothing to hang on. | T1, T2, OpenBot execution model |
| **2. Reuse the existing governance substrate rather than re-deriving it** | The fork already implements scoped agent identity, human-only enforcement, audited events, leases, slots, inbox, decision gate and idempotency in Go. `better-auth-rust` already implements orgs, members, invitations, capabilities and approval requests in Rust with an Axum router and SQLite. Re-deriving these in Rust would duplicate proven semantics and lose their carefully-documented failure behaviour. | Fork subsystem inventory; better-auth-rust migration + `auth_router` |
| **3. Preserve single-binary, no-PostgreSQL self-hosting** | It is Terraphim's structural advantage over OpenBot and the reason a Rust workspace can win privacy-sensitive deployments. Introducing a hard PostgreSQL dependency would forfeit the differentiator to chase feature parity — the exact trade OpenBot made. | B1; `terraphim_server` default `sqlite` feature |

### Eliminated from Scope (5/25 Rule — 20 candidates explicitly avoided)

| Eliminated Item | Why Eliminated |
|-----------------|----------------|
| AG-UI endpoint | **Not an OpenBot server capability.** "AG-UI" appears 0 times in the 747 KB manual; it belongs to the separate MIT template/desktop repo. Chasing it would build for the wrong product. |
| Copying OpenBot's plugin host (graft, 26 plugins, Effect engine) | A TypeScript/Effect rewrite is not a Rust design. The *semantics* (required plugins, 503 FeatureUnavailable, dependency graph) are worth adopting as a Rust module-registry; the host is not. |
| CEL policy engine | The **server** (Project A) uses the `ability` JSON policy model, and its `Rules` are plain-language sentences judged by a model that must quote them — **not** CEL. CEL appears only in the **CopilotKit template** (Project B). Building CEL would implement a capability the *server* does not have. |
| Code Mode / sandboxed code runs | Not on the critical path; no workspace prerequisite. Requires a sandbox story (Firecracker exists, but not for arbitrary untrusted code). |
| Computers (per-person browser+file sandboxes) | Largest single feature; independent of identity and durable execution. |
| Apps marketplace + OAuth grants | Large; depends on identity and capability plane. |
| Vaults / secret providers | Small relative to identity; can ship after the capability plane with the 1Password crate already in `terraphim-config-persistence`. |
| Channels beyond the existing 10 | Terraphim already has 10 chat channels including Teams and WhatsApp — a *strength*, not a gap. |
| CopilotKit Intelligence parity | Separately licensed commercial product; out of scope for an MIT/Apache alternative. |
| Live/realtime sessions | OpenBot's own docs describe it as partially planned. |
| OpenAPI + generated SDK | Real gap, but a packaging concern — sequenced last, not first. |
| Helm chart | Packaging concern — sequenced last. |
| Mobile clients (iOS/Android) | Terraphim has no mobile presence at all; a separate product decision. |
| Agent-to-agent messaging protocol | ADF's Erlang mailboxes + the fork's inbox already cover the coordination need. |
| Task decomposition / goal alignment reuse | ADF already has `terraphim_task_decomposition`, `terraphim_goal_alignment`. |
| Skill marketplace changes | Already a strength (59 live catalogue entries, signed + monetised). |
| Vector DB / new search substrate | rolegraph + automata already serve this. |
| New model gateway | llm-proxy exists. |
| New file store | `terraphim_persistence` exists. |
| Rust client SDK | Not required for the server to be usable; the CLI/MCP clients exist. |
| Realistic plan-mode / todo UX | Product polish, not a gap. |

---

## Dependencies

### Internal Dependencies

| Dependency | Impact | Risk |
|------------|--------|------|
| `terraphim-ai` main | Workspace document types and server routes land here | Medium — workspace packages and registry dependencies |
| `terraphim-config-persistence` | Supplies the OpenDAL KV operator for execution and workspace documents | Medium — verify durable behaviour against the enabled persistence backend. |
| `terraphim-agents` (ADF) | Agents, personas, memory, budgets become workspace-visible | High — separate repo/release train, TOML config |
| `better-auth-rust` | Identity spine | Medium — private, dialect-split SQL, must wire an Axum router |
| Gitea fork `terraphim/gitea` | Source of governance semantics to port to Rust | Low — read-only reference |
| `terraphim-llm-proxy` | Central metering/routing | High — FSL sponsor-only, not currently a server dependency |
| `terraphim-core` | `terraphim_types`, `terraphim_rolegraph`, `terraphim_automata` | Low |

### External Dependencies

| Dependency | Version | Risk | Alternative |
|------------|---------|------|-------------|
| `sqlx` | via better-auth-rust | Low — already in use, SQLite + Postgres | `rusqlite` (already a dev-dep of `terraphim_server`) |
| `axum` | 0.8.7 | Low | — |
| `uuid` / `ulid` | 1.0 / 1.0 | Low | — |
| `tokio` | workspace | Low | — |
| Effect/durable-engine (TS) | n/a | **Avoided** — see eliminated scope | Rust-native durable execution documents on OpenDAL KV |

---

## Risks and Unknowns

### Known Risks

| Risk | Likelihood | Impact | Mitigation |
|------|------------|--------|------------|
| Durable execution becomes a multi-month project and swallows everything | **High** | High | Scope to a **minimum durable core**: stable ID, generation counter, command-key idempotency, append-only event log with cursor, single-node first. No takeover/multi-node in phase 1. |
| Fork semantics get re-derived in Rust and drift from the Go implementation | Medium | Medium | Treat the fork as the **normative spec**. Port the documented invariants (scope vocabulary, human-only enforcement, fail-open leases, idempotent replay) and add a parity test list. |
| The authentication backend is configured with an unsupported SQL dialect | Medium | High | Use SQLite for authentication in v1 and verify that the service refuses an unsupported Postgres connection. Execution and workspace data use the KV store. |
| ADF's TOML config model fights a database-backed agent store | Medium | High | Keep ADF's config model; add a **projection**: the workspace owns the bot documents, and a synchroniser renders TOML for ADF. Do not rewrite ADF. |
| llm-proxy's FSL licence complicates shipping the server with it as a dependency | Medium | Medium | Keep the server's provider path pluggable; make llm-proxy an **optional** feature/target, with the metering interface defined independently of its implementation. |
| Scope creep back toward 26-plugin parity | **High** | High | The Avoid-At-All-Cost list is binding. Each phase gate re-checks it. |
| ~~No tracker reference to trace requirements against~~ | — | — | **Resolved**: tracked in Gitea via `gtr` — `terraphim/terraphim-ai#3585` (epic), #3586–#3589 (phases), #3590 (decisions), #3592 (gate), #3593 (scope), plus `terraphim/better-auth-rust#9–#12`, `terraphim/terraphim-build#192`, `terraphim/terraphim-agents#219`, `terraphim/terraphim-clients#540` |
| better-auth-rust's Postgres arms panic at runtime | **High** | **High** | **Constrain v1 to SQLite** for the authentication tier, or fund implementing the 147 arms in better-auth-rust as a separate workstream before claiming Postgres support. Do not ship a Postgres configuration that panics on first write. |
| SCIM cross-tenant escalation ships with the identity spine | Medium | **High** | **Do not mount the SCIM routes** in the workspace until `validate_scim_token` compares the token's org to the path and checks a provisioning role. Add a regression test. |

### Open Questions — **eight answered on 17 November; Q5 remained open**

| # | Question | Decision | Consequence recorded in the design |
|---|----------|----------|-----------------------------------|
| Q1 | Where does the durable execution core live? | **New crate `terraphim_execution` in `terraphim-ai`**, OpenDAL KV one-document-per-execution (TinyClaw `CronStore` idiom) + `terraphim_lockfile` flock | No new dependency, no schema; one write commits state + event log together. Reuses `terraphim-build`'s receipt and exit-class contracts. |
| Q2 | Where are workspace entities stored? | Execution and workspace entities use the OpenDAL KV document store. SQL belongs to authentication. | Create a non-authorising pending membership, confirm the authentication-side mutation, then publish the confirmed membership in KV under its version guard. For removal, mark the KV membership denied before removing it in authentication. Persist the intent, reconcile interrupted operations idempotently and never expose a pending or revoked membership to workspace reads. |
| Q3 | Single-node or multi-node takeover for v1? | **Single-node**, but the document shape carries takeover from day one | `owner` + `generation` are on the document; only the *lease* changes when multi-node arrives. |
| Q4 | Do ADF agents become rows, or stay TOML with a projection? | **ADF stays TOML**; the workspace projects documents → TOML and reads TOML back | The orchestrator's config loader is not rewritten. A hand-edited TOML wins over a stale projection. |
| Q5 | What are the Terraphim grant rules? | The November parity assumption was superseded by [the owner’s grant decisions](https://git.terraphim.cloud/terraphim/terraphim-ai/issues/3590#issuecomment-128853). | A separate explicit approval may permit one named task once in a denied repository. Other tasks remain denied, and the same task is denied after use. Without an underlying denial, an ordinary approval expires when its chat ends. Revoking a chat or repository grant ends permission inherited from that grant. An independently approved one-use task stays usable until consumed. No general precedence hierarchy or behaviour for already-running actions was decided. |
| Q6 | Who owns the `/v1` API shape? | **Terraphim-native `/workspace/...`** — not OpenBot's `/v1` | Semantics are mirrored; paths are Terraphim's own, under one namespace that cannot collide with the existing unversioned routes. |
| Q7 | Redis? | **No Redis** — a SQLite/in-memory session-store shim in `terraphim_server`; the upstream trait is better-auth-rust #10 | Preserves the single-binary self-hosting differentiator. |
| Q8 | PostgreSQL? | **SQLite only for v1**; the server **refuses a Postgres URL at startup** with a clear message | Prevents the silent-panic failure mode. The arms are better-auth-rust #11. |
| Q9 | SCIM? | **Do not mount it** until the token is org-bound and a provisioning role is required | `auth_router` merges SCIM unconditionally, so the workspace cannot merge it wholesale until the routes are excludable — better-auth-rust #9. |

### Assumptions Explicitly Stated

| Assumption | Basis | Risk if Wrong | Verified? |
|------------|-------|---------------|-----------|
| OpenBot's plugin table and execution design describe the shipped server, not a plan | The manual says "The **preset** is the list of the 26 plugins"; the execution-design page is a *design* page that says which parts are still planned, and it links to a checks page with source test paths | Medium — we would target a partly-planned system | Partially — the checks page lists source tests, and the manual explicitly separates shipped from planned |
| The target is a **credible alternative**, not a clone | Alex's phrasing "what's missing to ship terraphim as fully featured open bot alternative" | Low | Yes |
| OpenBot's `Rules` are model-judged, not CEL | Manual: "a judge model reads the Rules"; "must quote the text of a Rule"; no CEL anywhere | Low — 0 CEL references in the corpus | Yes |
| The 747 KB corpus is `openbot-build/openbot`, not the CopilotKit template | Manual states `AGPL-3.0-only` and links `github.com/openbot-build/openbot`; the CopilotKit README is a separate file | Low | Yes |
| `terraphim_server` can adopt an external Axum router | `better-auth-rust::auth_router(state) -> Router` returns `Router` (state-erased) and `terraphim_server` composes `Router`s via `.merge()` | Low | Yes — `build_router_with_security` already merges `workflows::create_router()` |
| OpenDAL KV can support the required workspace consistency | The existing operator persists versioned documents and the design uses a lease for guarded writes | Medium | Spike S1 verifies the execution guarantees. |

### Multiple Interpretations Considered

| Interpretation | Implications | Why Chosen/Rejected |
|----------------|--------------|---------------------|
| **A. Parity**: implement OpenBot's 26 plugins in Rust | Enormous; requires an Effect-equivalent durable engine, plugin host, CEL-free rule engine, plugin registry | **Rejected.** OpenBot's own docs show the plugin host is a TypeScript/Effect artefact. Semantic parity in the 5 critical plugins is the credible target. |
| **B. Substrate-first** (recommended): durable execution + identity + org + bot + capability plane | 4 phases; each phase independently useful; reuses fork and better-auth-rust | **Chosen.** It produces a working multi-tenant governed agent platform, which is what "credible alternative" means. |
| **C. Forge-first**: make the Gitea fork the workspace | Fastest path to a governed multi-agent system, since the governance already exists | **Rejected as the primary plan** — but **adopted as phase 2's implementation strategy**: the fork's semantics are the source of truth, ported to the Rust server. |
| **D. Fork-first as product**: ship "Terraphim = the Gitea fork + gtr" as the OpenBot alternative | Zero new runtime code | **Rejected.** It ties the product to a forge; OpenBot is a workspace that connects to chat and code, not a forge. But it *is* the cheapest multi-agent governed deployment available today and should be documented as such. |

---

## Research Findings

### Key Insights

1. **The two "OpenBot"s are different products.** `openbot-build/openbot` = AGPL-3.0 server, 26 plugins, PostgreSQL, Effect durable engine, headless. `CopilotKit/OpenBot` = MIT template + desktop client (Mac/Win/web/iOS/Android/Slack/Teams) built on AG-UI, with the AG-UI "any endpoint is a Bot" model. The earlier audit's AG-UI gap item came from the template's README. **Any parity target must name which one it means.**

2. **OpenBot's durable execution is the load-bearing subsystem, not its plugins.** Everything else — approvals that survive restart, budgets that settle once, grants that don't double-apply, memory that outlives a turn — rides on `execution` + `generation` + command key + cursor-based event log. Terraphim's in-memory `HashMap` is the single hardest gap to close.

3. **The governed-capability model is small and portable.** OpenBot's check is four ordered steps (member permissions → Grants → Rules → owner-chain decider), Grants are 8 fields with deny-wins, and the pending result is a 2-key JSON object. This is implementable in Rust in a bounded effort and maps cleanly onto the fork's decision gate + NIP-98 scopes.

4. **Terraphim's governance primitives are better-engineered than OpenBot's in three specific ways** and should be preserved verbatim in any Rust port: (a) the fork refuses agent signatures on credential endpoints so revocation is a whole undo; (b) path-lease enforcement is **fail-open** with a documented asymmetry ("refusing to grant new authority is safe, refusing to accept completed work is not"); (c) idempotency replays the **handler's own verbatim response** rather than a reconstructed one.

5. **better-auth-rust is the missing identity spine and it is nearly ready.** 25+ SQLite tables including organizations, organization_members, invitations, teams, agents, capabilities, approval_requests, passkeys, 2FA, admin audit; OAuth; SSO/SAML; SCIM; x402; agent API-key auth; and a drop-in Axum `auth_router`. The work is **wiring and dialect-split maintenance**, not construction.

6. **Memory is the one place where Terraphim is ahead and should not be regressed.** ADF's per-agent `VersionedMemory` has short/long/working/episodic/semantic layers, importance promotion, versioned snapshots and an evolution timeline. OpenBot's memory has three layers (fact/observation/pinned) and `for:` visibility tags that a model cannot write. **Terraphim should adopt OpenBot's visibility-tag discipline as an access-control layer over its existing richer memory model** — that combination is strictly better than either.

7. **OpenBot's plugin-off contract is worth copying verbatim**: routes remain in the API and answer `503 {"_tag":"FeatureUnavailable"}`, and the OpenAPI document does not change. It is a small, high-leverage convention that makes capability negotiation honest.

### Relevant Prior Art

| Prior Art | Relevance |
|-----------|-----------|
| The Terraphim Gitea fork's own governance subsystems | The normative source for scoped agent identity, decision gate, leases, idempotency |
| `gtr` (`gitea-robot`) | The normative source for the client-side contract: uniform JSON envelopes, one failure shape, `doctor` probes, NIP-98 signing |
| `better-auth-rust` | The identity spine; org/member/invitation/capability/approval models already implemented |
| ADF `AgentDefinition` + prompt composition | The bot definition substrate; already has persona, skills, capabilities, budget, memory |
| `terraphim-llm-proxy` | The model plane; already has routing, circuit breakers, concurrency caps, `BudgetManager`, spend accounting |
| OpenBot `openbot-build/openbot` | The target semantics for durable execution, capability checks, grants, memory visibility, usage |
| Effect `Workflow`/`Activity`/`DurableDeferred` | The reference for durable-step semantics (command key, generation, takeover) — port the semantics, not the runtime |

### Technical Spikes Needed

| Spike | Purpose | Estimated Effort |
|-------|----------------|------------------|
| S1. Durable core on the KV store | Prove generation-checked writes, command-key idempotency, and a cursor event log on the OpenDAL KV substrate (the TinyClaw `CronStore` idiom: one JSON document per entity plus an index document, written whole through `DeviceStorage::fastest_op`). *Originally written as "on SQLite"; superseded by decision Q1 (KV store, no relational schema).* | 3–5 days |
| S2. better-auth-rust into terraphim_server | Prove `auth_router` merges cleanly, org routes work, and the SQLite dialect path is sound | 2–3 days |
| S3. Grant decision checks | Exercise [the owner’s 7 December grant decisions](https://git.terraphim.cloud/terraphim/terraphim-ai/issues/3590#issuecomment-128853) against the real Gitea decision source. Check the matching task, an unrelated task, repeat consumption, chat end and parent revocation. | 3–5 days |
| S4. ADF projection | Prove workspace documents → TOML → live agent without rewriting ADF | 3–5 days |
| S5. OpenBot payload-shape probe | Verify the exact **payload shapes** for the semantics Terraphim mirrors (grant, request, rule, memory) from the OpenBot source, not the docs prose. *Originally written as "verify the exact `/v1/*` paths"; superseded by decision Q6 — the paths are Terraphim-native, so the probe is about payloads, not routes.* | 1–2 days |

---

## Recommendations

### Proceed/No-Proceed

**Proceed.** The gap is real and large, but it is composed of mostly-**existing** Terraphim assets plus exactly **one** genuinely new substrate (durable execution). Attempting the wrong thing — OpenBot plugin parity or an AG-UI lane — would burn the programme on a capability of the wrong product.

### Scope Recommendations

Four phases, each independently shippable and gated:

- **Phase 1 — Durable execution core.** New crate `terraphim_execution` in `terraphim-ai`: `execution` (stable ID, owner, generation, org), `command_key` (idempotency), `execution_event` (append-only, cursor), `execution_limit`. Server routes migrate from `RwLock<HashMap>` to the store. Single-node; schema designed for takeover.
- **Phase 2 — Identity spine.** Wire `better-auth-rust` into `terraphim_server`: orgs, members, invitations, sessions, user tokens, roles, audit. Add a `Principal` extractor. Every route gains a principal.
- **Phase 3 — Workspace shell.** `/workspace/orgs`, `/workspace/bots` (CRUD, instructions, persona, skills, model), `/workspace/bots/{bot_id}/memory` (readable, with OpenBot's `for:` visibility tags over ADF's memory), bot list UI in the Svelte client, sharing and invitation flows. ADF projection so a workspace bot becomes a live agent.
- **Phase 4 — Governed capability plane.** `/workspace/bots/{bot_id}/grants` (Terraphim’s owner-approved task and chat scopes), `/workspace/requests` (the pending-result + owner-chain decider model), `/workspace/bots/{bot_id}/rules` (plain-language, model-judged with mandatory quoting), audit trail, then org-level `/workspace/orgs/{org_id}/usage` + `/workspace/orgs/{org_id}/budgets` in micro-USD wired to the proxy's `BudgetManager` interface.

### Risk Mitigation Recommendations

- **Spike S1 before committing to Phase 1 scope.** If a durable core on the KV store cannot meet the generation + cursor semantics in 5 days, escalate: the fallback is a dedicated `terraphim_execution` service with its own SQLite file and a narrow RPC, not a schema change to `terraphim_persistence`.
- **Port invariants, not code.** For each fork subsystem, write the invariant as a Rust doc-comment *and* a test before writing the implementation.
- **Storage verification.** Run the durable execution and workspace checks against the configured KV backend. Exercise SQLite for authentication and test the startup refusal for unsupported Postgres authentication.
- **Bind the Avoid-At-All-Cost list to each phase gate.** A phase that grows scope is sent back.

---

## Next Steps

1. **Owner decisions.** Eight were recorded on 17 November. See [the owner’s grant decisions](https://git.terraphim.cloud/terraphim/terraphim-ai/issues/3590#issuecomment-128853) for the 7 December resolution of Q5.
2. **Track the programme in Gitea via `gtr`** — one issue per phase, plus a scope issue for the deliberately excluded capabilities, and every Avoid-At-All-Cost marker naming a real issue (`owner/repo#issue`). **No `General:` markers remain.** Tracked as `terraphim/terraphim-ai#3592`.
3. **Run spike S1** (durable core on the KV store) and **spike S2** (better-auth-rust merge) in parallel as the highest-information next actions.
4. **Phase 2 design** via `disciplined-design`, consuming this document. Design must produce: file changes, public API signatures, test strategy, step sequence, rollback plan, and an Avoid-At-All-Cost list traced to Gitea issues.
5. **Correct the standing gap report** (`openbot-vs-terraphim-gap-2026-11-13.md`) — its AG-UI item and its OpenBot architecture description are wrong and will mislead future planning.

---

## Appendix

### Reference Materials

| Source | What it gave |
|--------|--------------|
| [openbot-vs-terraphim-gap-2026-11-13.md](openbot-vs-terraphim-gap-2026-11-13.md) | Prior capability audit (contains corrections noted above) |
| `/tmp/ob_llms_full.txt` (747 KB) | OpenBot full developer manual corpus, `openbot-build/openbot` |
| `terraphim-ai` `gitea/main` | Server structure, platform runtime vocabulary, workspace members |
| `terraphim/terraphim-agents` | ADF agent definition, prompt composition, memory, budgets, flows |
| `terraphim/gitea` `origin/main` | Nine fork-only governance subsystems |
| `terraphim/gitea-robot` `origin/main` | 43 MCP tools, 51 CLI verbs, client contract |
| `terraphim/terraphim-llm-proxy` | Model plane, routing, metering |
| `better-auth-rust` | Identity spine implementation, SQLite schema, Axum router |
| `terraphim-config-persistence` | `DeviceStorage` / `Persistable` / OpenDAL operators |

### Code Snippets

**Current in-memory workflow state** — the thing Phase 1 replaces:
```rust
// terraphim_server/src/workflows/mod.rs:204
pub type WorkflowSessions = RwLock<HashMap<String, WorkflowStatus>>;
```

**better-auth-rust's Axum entry point** — the drop-in Phase 2 uses:
```rust
// better-auth-rust/src/adapters/axum.rs:1749
pub fn auth_router(state: AppState) -> Router { /* csrf, signup, login, logout, refresh, me,
    oauth, email-otp, 2FA, passkey, SSO, SCIM, 20 organization routes, teams */ }
```

**ADF's agent definition** — the substrate Phase 3 projects:
```rust
// terraphim-agents/crates/terraphim_orchestrator/src/config.rs:859
pub struct AgentDefinition {
    pub name: String,
    pub layer: /* Safety | Core | Growth */,
    pub cli_tool: String,
    pub task: String,               // the prompt
    pub schedule: Option<String>,   // cron
    pub model: Option<String>,
    pub capabilities: Vec<String>,
    pub budget_monthly_cents: Option<u64>,
    pub persona: Option<String>,
    pub skill_chain: Vec<String>,
    // ...
}
```

**OpenBot's pending-result contract** — the shape Phase 4 must reproduce:
```json
{ "pending": "req_1a2b…", "note": "This call waits for a decision. The answer comes back to this Chat as a message." }
```

**OpenBot's plugin-off contract** — a convention worth copying:
```json
{ "_tag": "FeatureUnavailable", "feature": "triggers" }
```

---

## Research Techniques Used

- **Code archaeology** — `git show gitea/main:<path>` / `git cat-file -e` to read the authoritative tree rather than a divergent local checkout; `git ls-tree -r` to enumerate subsystems; multiline-aware route extraction.
- **Registry verification** — crates.io API for published versions and private status.
- **Documentation corpus analysis** — the 747 KB OpenBot manual parsed for section structure, plugin table, and targeted contract extraction (`requests`, `rules`, `memory`, `usage`, `architecture`, `plugins`).
- **Cross-repo convention analysis** — reading the fork's, `gtr`'s and `better-auth-rust`'s documented invariants to identify reusable semantics.
- **Parallel read-only investigation** — three bounded Flash-model research agents covering better-auth-rust, the Terraphim server/runtime map, and the OpenBot contract surface, each with file:line evidence requirements.

### Skill Augmentation Record

| Candidate | Reason | Host availability | Provenance | Phase | Status |
|-----------|--------|------------------|------------|-------|--------|
| `codebase-archaeology` | Existing behaviour and historical structure unclear across 7 repos | Not present in host catalogue | — | 1 | `skipped: unavailable to host` |
| `research-software` | Structured software-research pass | Not present in host catalogue | — | 1 | `skipped: unavailable to host` |
| `choose-the-best-skills-for-me-to-run-in-this-project` | Evidence-based skill selection | Not present in host catalogue | — | 1 | `skipped: unavailable to host` |

No augmenters used. Gate criteria and confidence unchanged.
