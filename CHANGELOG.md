# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### 3.0.0 release train (terraphim-ai#3720)

- **Every train crate in terraphim-ai is 3.0.0** (the `[[crate]]` members of release-train.toml), and train crates depend on each other with exact `=3.0.0` requirements. Crates outside the train keep their own versions: the `[[excluded]]` crates (for example terraphim_symphony 1.13.0 and terraphim_gitea_runner 0.1.0) and unpublished ones; their dependencies on train crates are `=3.0.0`.
- **Crates that moved out of terraphim-ai:**
  - terraphim_tools and terraphim_mcp moved to terraphim-clients.
  - terraphim_lsp_core moved to terraphim-editor.
  - terraphim_mcp_search moved to terraphim-mcp-search.
  - terraphim_yaml now comes from terraphim-core.
  - terraphim_lsp carries its own copy of the five test fixtures it read from terraphim_lsp_core.
- **Storage is the plain-file store** (terraphim-ai#3756, ADR-3756 revision 2). The profile schemes are `memory` and `file` (alias `fs`, with `root`: one checksummed file per key, replaced atomically, with no locks), and `s3` behind a build feature. A profile with any other scheme, including `sqlite`, `redb`, `dashmap`, `sled`, `redis`, `rocksdb`, `ipfs`, `postgresql` and `atomicserver`, is a start-up error that names the profile. Up to terraphim_persistence 1.23.1, a profile whose scheme was not compiled in fell back to an in-memory store with a warning. The redb backend of the 3.0 development line never shipped. Storage opens lazily, so terraphim_server probes it at start-up: a file store whose root cannot be created or written stops the server with the reason. How each removed scheme was supported in the published terraphim_persistence crates (read from each version's Cargo.toml `[features]` and `src/settings.rs` on crates.io, 0.1.0 to 1.23.1), and what to do:
  - **`sqlite`:** the default persistent store from 1.0.0 to 1.23.1. **`redb`:** opt-in from 1.0.0. Move either once with `terraphim-store-migrate (--sqlite FILE | --redb FILE) --store DIR` (the target directory must not exist yet; the source is never changed, and every copied entry is checked), then change the profile to `type = "file"` with `root` set to the new directory.
  - **`dashmap`:** use `type = "memory"`, which, like dashmap, keeps nothing across restarts.
  - **`redis`:** an opt-in feature (`redis`, `services-redis`, or `all-backends`) in every published version. **`ipfs`:** the same (`ipfs`, `services-ipfs`, `all-backends`). **`rocksdb`:** opt-in in 0.1.0 to 1.5.2, gone from 1.10.0. A build with one of these features stored data there. There is no migrator: re-create the data on 3.0, as below.
  - **`sled` and `atomicserver`:** default features of 0.1.0 only. From 1.0.0, `sled` was never compiled in and `atomicserver` fell back to memory ("Atomic Server not supported in opendal 0.54+"), so a 1.x profile naming either stored nothing. **`postgresql`:** never supported by any published version; it always fell back to memory. For all three, delete the profile or change it to `file`. A 0.1.0 store under `sled` or `atomicserver` has no migrator.
  - **Shipped settings files hold only `memory` and/or `file`** (owner decision), and every one must load and pass the storage probe on terraphim_server's default build (`shipped_settings_test`). A persistent profile is `[profiles.file]` with `root = "${TERRAPHIM_DATA_PATH:-~/.terraphim}/store"`: the CLI, the server and the MCP server on one host share that store. Where a file had only a dashmap, sled or atomicserver profile it has `memory`, which keeps its 1.x behaviour (nothing persisted); a real sqlite or redb profile became `file`.
  - **The role selection** is shared by every Terraphim process on the host in `<default_data_path>/selection`, one record per field (the host's role, and each project's choice), and takes precedence over the persisted configuration's `selected_role`. terraphim_server adopts a role chosen there (by `terraphim-agent`, for example) before each request. `POST /config/selected_role` writes the role there and no longer rewrites the persisted configuration; `POST /config` with a changed role writes it there first, and puts it back if the configuration then fails to persist, unless another process has chosen a role since. Known limitation (terraphim-ai#3775): a role another process writes in the moment between that check and the put-back is overwritten; the plain-file store has no compare-and-swap or lock.
  - **`s3` (S3 or SeaweedFS):** still supported, but not in the default build, so no shipped file carries it. To use it, add its profile to your settings and build with `cargo build -p terraphim_server --features s3` (or `--features full-db`, now the same). A crate using terraphim_persistence directly enables its `s3` feature. Enabling s3 brings in opendal and its S3 dependencies. terraphim_server's `redb` and `dashmap` features remain only so builds that name them still resolve: they do nothing in 3.0, and `redb` is no longer a default feature.
  - **Re-creating data on 3.0:** compiled thesauri are rebuilt from the knowledge graph (`terraphim-agent cache export` saves them first), documents are re-indexed from their haystacks, and the role configuration is reloaded from `role_config` or with `config reload`. Anything held only in the old store, such as saved conversations, is not carried over.
- **Nested workspaces:**
  - crates/terraphim_symphony takes terraphim_tracker and terraphim_yaml at `=3.0.0`, and its rust-version rises to 1.91, the floor of terraphim_tracker 3.0.0.
  - vs-code-terraphim-it/rust-lib takes terraphim_automata and terraphim_types at `=3.0.0`.
- **vscode-extension package job: red on the train-3.0 branch until the crates.io publish** (owner decision). The legacy link-replacement WASM builds only from public crates.io sources, now pinned to terraphim_automata 3.0.0, which is not on crates.io until the train publishes. Until then:
  - `npm run build-rust` exits 1 with "legacy_assets: Legacy WASM must build from public locked crates.io dependencies";
  - `npm run test:assets` fails 23 of its 34 tests with the same ValueError, from `legacy_assets.inputs()` via `verify_vsix_test.py:37` and `:100`.

  Both must be green after the publish; this is on the #3720 publish checklist.
- **python-bindings `maturin develop`: red on the train-3.0 branch until the crates.io publish** (owner decision). crates/terraphim_automata_py sits outside the workspace with no lockfile and no `[patch]`, and takes terraphim_automata and terraphim_types at `=3.0.0` from crates.io. Until 3.0.0 is published there, resolution fails with `failed to select a version for terraphim_automata = "=3.0.0"` (crates.io has up to 2.2.3). It must build and pass after the publish, alongside the two vscode steps above; this is on the #3720 publish checklist.

### Changed

- **Breaking: the Firecracker executor moved out of `terraphim_rlm` into the new registry-only crate `terraphim_rlm_firecracker`** (release train 3.0.0, #3720). `terraphim_rlm` goes to crates.io and no longer depends on `fcctl-core` or `terraphim-firecracker`. To migrate:
  - Remove `features = ["firecracker"]` from your `terraphim_rlm` dependency; the feature no longer exists.
  - Add `terraphim_rlm_firecracker = { version = "=3.0.0", registry = "terraphim" }` and import `terraphim_rlm_firecracker::FirecrackerExecutor` in place of `terraphim_rlm::executor::FirecrackerExecutor`. Its constructor and behaviour are unchanged.
  - `select_executor` and `TerraphimRlm::new` no longer select Firecracker. They record `firecracker (not built into terraphim_rlm; use terraphim_rlm_firecracker)` and move to the next backend in `backend_preference`. Build the executor yourself: `FirecrackerExecutor::new(config.clone(), build_validator_for_executor(&config))?`, then `initialize().await?`, then `TerraphimRlm::with_executor(config, executor)?`. There is no automatic fallback if Firecracker fails to initialise.
  - `terraphim_rlm::executor::build_validator_for_executor` is now public, so an external executor gets the validator `select_executor` gives the built-in ones.
  - `terraphim_rlm_firecracker` is Apache-2.0; through `terraphim-firecracker` a binary that links it falls under AGPL-3.0-or-later.

### Security

- **terraphim_server config plane** (#3543). `/config*` needs `TERRAPHIM_SERVER_API_KEY` as a bearer key, except in loopback mode (loopback bind, no key, `TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK=1`), which the desktop app and all development start paths use (`scripts/run-dev-server.sh`, `yarn run server:dev`). Loopback mode refuses a `Host` that is not loopback or listed in `TERRAPHIM_SERVER_ALLOWED_HOSTS` (DNS rebinding); writes accept only `application/json` (415). Responses redact secrets as `"[REDACTED]"`, which writes send back unchanged to keep the stored value. `GET /config` carries an `ETag`; writes need it as `If-Match` (428 missing, 412 stale). CORS is an allow-list: Tauri origins plus `http://localhost:5173` and `http://127.0.0.1:5173`. The desktop UI uses one shared config client (`desktop/src/lib/configClient.ts`) for all of this and never sends a config key (a `VITE_*` value would be public in the bundle); remote deployments are out of scope for the browser UI. A whole-config save is sent only with the ETag of the snapshot this client read; without one it reloads and reports a conflict. The ETag is an opaque per-process HMAC. The TUI client (terraphim-clients) does not send `If-Match` yet, so its role writes get 428 until it is updated.

### Added

- **terraphim-lsp 1.24.0: opt-in Acora diagnostics mode** (#3645, step 1 of terraphim/acora#281). With `acora.enabled`, a `.acora` document or a Markdown file of an Acora module is checked by the real compiler (`<acora.command> check <entry> --json`, no shell, bounded by `acora.timeoutMs` and 1 MiB of output) on open, on save and, when the open buffers equal the files on disk, after a debounced change. The result is one diagnostic with source `acora`, published against the file the compiler names. A compiler that is missing, times out, prints too much or fails without a diagnostic is reported with its own code and never as a clean result. Off by default.
- **terraphim-lsp 1.22.0-rc.3 and terraphim_lsp_core 1.23.0** (Zed editing of the terraphim-alternatives block; Refs terraphim/zed-terraphim#1). New since rc.2:
  - "Ghost it" and "Revive" code actions (`refactor.terraphim.ghost`, #3458).
  - Lab mark actions as command-only code actions, "Lab: Mark …" and "Lab: Clear marks" (`refactor.terraphim.lab`, #3460).
  - A hover that lists the stored alternatives with their provenance (`original`, `human`, `ai`, or `ai, <model>`) and the KG synonyms (`kg`), marking the active one. "Replace with X (provenance)" makes a stored alternative active (`refactor.terraphim.alternative`). KG rewrites that would change text inside a stored span or ghost are no longer offered (#3462).
  - Block folding, `terraphim.export` (clean Markdown, written to `<stem>.clean.md`) and re-anchoring of the block on save, controlled by the `reanchorOnSave` setting (#3463).
  - "Stash in Overflow", "Pull back: «excerpt»" (`refactor.terraphim.overflow`) and the "Export clean Markdown" source action (`source.terraphim.export`, #3466). A stash that would touch a span is refused (the editor detaches the span instead).
  - `terraphim-lsp` now exits on the `exit` notification even while the client keeps stdin open, with code 0 after `shutdown` and 1 without, as LSP 3.17 requires (#3469).
  - "Pull back" copies the paragraph into the body (the overflow keeps it, as in the editor) and puts it in its own paragraph, with a blank line each side, at a line start, a line end or a blank line, and still inserts inline in the middle of a line (#3470).
  - The core gains `stored_span_at`, `select_alternative`, `stored_anchor_ranges`, the ghost, overflow and export edits, and re-anchoring. It is versioned 1.23.0 because the registry's 1.22.0 predates all of these (2026-10-07).
- **Apple Container RLM backend** `terraphim_rlm` gains `BackendType::AppleContainer` and an argv-safe, session-affine `AppleContainerExecutor` driving Apple's `container` CLI (one lightweight Linux VM per container on Apple silicon / macOS 26). Feature-gated by `apple-container-backend` (included in `full`, no new dependency); availability requires macOS/aarch64 plus a healthy `container system version`/`status` and never auto-starts the host service; timeouts kill the CLI child and destroy the session container, as does a `container exec` that fails with a host I/O error (which can be raised after the child was spawned, so it is no proof that no guest process ran). Exactly one `container exec` is issued per call — a session container reported missing is discarded and the failure returned, never re-run — and session teardown carries an explicit lifecycle state plus an executor-wide gate so no interleaving can leave an untracked container behind: `end_session` is terminal for a session id (a retained tombstone stops any concurrent or later resurrection), deletion failures propagate to the caller — including through the public `TerraphimRlm::destroy_session` — and stay tracked for `cleanup` to retry and aggregate, a name is tracked before `container run` can create anything and blocks a replacement until its deletion is confirmed, and execution ownership is runtime-independent from the start: once the lifecycle permit is held and the container is resolved — and **before the guest command is launched** — the permit and the whole `container exec` operation are moved into a dedicated owner thread driving its own current-thread runtime, which owns the CLI child, its stdout/stderr drains, the outcome and every recovery, while the caller only awaits a result channel. If that runtime cannot be built or the thread cannot be spawned, the call returns `BackendInitFailed` before any `container exec`, so no guest command was launched and there is nothing to recover (any session container created by the preceding resolution stays tracked and reusable). Cancelling an execution future therefore fails closed by construction: the drop claims the outcome, quarantines the session slot and signals the CLI call — it spawns nothing and hands nothing over — and the pre-established owner awaits the process runner's return unconditionally (it never aborts or drops the future holding the child and drain handles, since only that return proves the child was killed **and reaped** and the readers stopped; a runner that violates this contract holds the permit indefinitely and blocks `cleanup` fail-closed rather than reporting an unobserved terminal state), then force-deletes the container and only then releases the permit, even when the future is dropped on a non-runtime thread and even when the runtime that started the execution has already been shut down (that runtime never owned the child, the drains or the permit). Lifecycle coordination is a single invariant rather than a protocol: an owned lifecycle read permit is acquired **before** an operation can create, use or reclaim a container — before `container run`, before `container exec` — and is held, by the owner of the work, until that operation and every recovery it triggers has finished (the permit never leaves that owner, so there is no spawn/register gap on any path). `cleanup` sets the closing flag and takes the write side, and acquiring it is by itself the proof that every earlier execution, creation, teardown and recovery has completed — so terminal cleanup cannot overtake a recovery that has not started yet, and its drained map cannot be repopulated after it returns, by a recovery, a later caller or an `end_session` (which checks the closing flag after taking its permit, while still tearing down any container that is already tracked). There is no recovery registry and no bounded join rounds; the trade-off is that `cleanup` waits for in-flight executions. Per-container CPU and memory are configurable via `apple_container_cpus`/`apple_container_memory` (validated, defaulting to `1`/`512M`). See `crates/terraphim_rlm/docs/apple-container-backend.md` (Refs #3192, 2026-08-10)
- **`RUNNER_POLL_TIMEOUT` env var** `terraphim_gitea_runner` now reads `RUNNER_POLL_TIMEOUT` (default `2h`) to control how long a runner waits for a job before timing out; prevents silent hangs during long builds (PR #2978, 2026-06-25)
- **Spawner post-exit fallback** `terraphim_spawner` detects early process exits and falls back gracefully via `post_exit_fallback` + `ExitDetected` event, reducing silent failures during agent restarts (2026-06-23)
- **Weather report markdown output** `terraphim_weather_report` CLI now accepts `--format markdown` to emit a human-readable tier table alongside the existing JSON and table formats (2026-06-23)
- **ADF taxonomy additions** `kimi-k2.7-coding` added to implementation tier; `GLM-5.2` and `MiniMax-M3` added to ADF routing tiers; pi-rust routes added for kimi-for-coding models (2026-06-22/23)
- **KG-driven dynamic command allowlist** `terraphim_gitea_runner` derives its shell command allowlist at runtime from the tier-taxonomy KG, eliminating the static hardcoded set (PR #2804, 2026-06-22)
- **Rustdoc gaps resolved** doc comments added to all public items and struct/enum fields in `terraphim_rlm` (`RlmError` variants and their named fields, `LocalExecutor`, `DockerExecutor`, `SessionStats`, MCP response types), `terraphim_lsp` (module-level `//!` headers for `kg_analysis` and `server` modules), `terraphim_merge_coordinator` (`ExitCode` variants, `PrEvaluation` fields, `PrSummary` fields, `MergeOutcome` variant fields, `MergeCoordinatorError` variant fields), and `terraphim_workspace` (`WorkspaceError` variant fields) -- all four crates now build with `--warn missing-docs` at zero warnings (2026-06-18)
- **Thesaurus matching in robot mode** `thesaurus_matched` field added to `SearchResultsData`; populated from Thesaurus entries that match query terms in both offline and server search paths (Refs #851, 2026-05-31)
- **Context rot detection** `RotStatus` enum with `Fresh`/`Warning`/`Critical` states; `Conversation::with_token_budget()` and `Conversation::check_rot()` methods for monitoring token budget utilization in `terraphim_types` (Refs #1443, 2026-05-31)
- **Rustdoc CI gate** `RUSTDOCFLAGS=-D warnings` enforcement added to PR validation pipeline; fixed broken intra-doc links in `terraphim_persistence`, `terraphim_rolegraph`, and `terraphim_orchestrator` (Refs #1362, 2026-05-31)
- **pr-reviewer agent** scaffolding and initial agent work (2026-06-01)
- **ADF direct-dispatch remediation** project-aware routing, synthetic event context, and shell hardening in `adf-ctl --local trigger --direct` (Refs #1890, PR#1885, 2026-05-30)
- **adf-ctl Unix socket dispatch** `adf-ctl trigger --local --direct` via UDS (`/tmp/adf-ctl.sock`, 0600 permissions) for zero-latency local agent dispatch without SSH (PR#1876, 2026-05-28)
- **terraphim_grep hybrid searcher** complete implementation: parallel KG + grep execution via `tokio::spawn`, CLI with thesaurus discovery, `Serialize` on `GrepResult`/`GrepStats`/`SufficiencyState` (Refs #1743, PR#1825, 2026-05-24)
- **terraphim_merge_coordinator** minimal skeleton proving crate structure (Refs #1805, PR#1823, 2026-05-23)
- **Config-error circuit-breaker** `ExitClass::ConfigError` quarantines agents after 3 consecutive config failures; `AgentDefinition.enabled` field; memory watchdog systemd units; `bigbox-sync.sh` (Refs #1817, PR#1822, 2026-05-23)
- **Rustdoc gaps resolved** doc comments added to all public items in `terraphim_types` (`LlmUsage`, `LlmResult`, `ModelPricing`, `ReviewFinding`, `ReviewAgentOutput`, `FindingSeverity`, `FindingCategory`, `DocumentType`, `MarkdownDirectives`, `Scorer`, `Query`, `Similarity`, `ScoreError`, and score sub-modules) -- 93 warnings eliminated (2026-05-30)
- **terraphim_rlm CLI binary** with 6 commands (code, bash, query, context, snapshot, status) for stateless RLM execution (Refs #RLM-CLI, 2026-05-18)
- **MCP server RLM integration** via process spawning — 6 new tools exposed without linking terraphim_rlm (avoids static init hang) (Refs #RLM-CLI, 2026-05-18)
- **Session search capability** enabled in `terraphim_agent` binary (2026-05-17)
- **Evolution integration** `terraphim_agent_evolution` wired into ADF orchestrator (Refs #1487, 2026-05-15)
- **Ranking regression gate** Kendall-tau snapshot tests added to prevent ranking regressions (Refs #1454, 2026-05-16)
- **Phase 1 robot mode tests** complete test suite for robot CLI output format (Refs #1473, 2026-05-16)
- **cargo-nextest** per-test slow-timeout support added to CI pipeline (Refs #1475, 2026-05-16)
- **Rustdoc gaps resolved** doc comments added to public items in `terraphim_automata`, `terraphim_rolegraph`, `terraphim_middleware`, and `terraphim_sessions` (2026-05-18)

### Fixed

- **terraphim-lsp 1.24.1: no prose feature on an Acora program** (#3648). A document opened with the language identifier `acora`, or named `*.acora`, gets no hover, inlay hint, completion, folding range or code action, no Lab run and no diagnostic other than the Acora compiler's, whether `acora.enabled` is on or off; every `workspace/executeCommand` command that names such a document is refused with `InvalidParams`. Before, "Trim: Make the cuts" sent a `workspace/applyEdit` that deleted program text. Markdown files, including those of an Acora module, are unchanged.
- **Unsafe `set_var` SAFETY comment** added explicit `SAFETY` comment to `set_var` call in `terraphim_tinyclaw` test, documenting the single-threaded invariant (Refs #2492, PR #2971, 2026-06-25)
- **Merge-coordinator const asserts** runtime `assert!()` calls in `merge_coordinator/gitea.rs` converted to compile-time `const {}` blocks, eliminating clippy `assertions_on_constants` warnings (2026-06-25)
- **Weather report clippy fix** nested `if` collapsed to satisfy `clippy::collapsible_if` (2026-06-25)
- **Validation vacuous assert** `assert!(true)` removed and nested `if` collapsed in `terraphim_validation` (2026-06-25)
- **Spawner source files restored** `terraphim_spawner` re-included in workspace after missing source files were restored (2026-06-23)
- **Taxonomy stale model IDs** `openai-codex/opencode` routes replaced with `openai/gpt-5.5`; `MiniMax-3` corrected to `MiniMax-M3` (2026-06-22/23)
- **`list_open_prs` limit** raised from 50 to 300 in `merge_coordinator` to avoid silently missing PRs in large repositories (Refs #2850, PR #2854, 2026-06-21)
- **`rust-version` field** declared as `1.85.0` in workspace and all published crates, aligning with the clippy MSRV configuration (Refs #2770, PR #2774, 2026-06-22)
- **`.sessions/` gitignore** existing tracked `.sessions/` files removed from the git index after the `gitignore` entry was added (Refs #2893, PR #2896, 2026-06-22)
- **Redis security exposure** Docker Compose Redis service now binds to `127.0.0.1:6379` instead of `0.0.0.0:6379` to prevent unintended public exposure of the cache (Refs #1313, 2026-05-31)
- **Nested `cargo run` in exit-code tests** replaced with `cargo_bin!` macro to avoid file-lock deadlock under concurrent `cargo test` (2026-06-01)
- **ADF KG-router fallback respawn loop** closed after quota exit — agents no longer re-routed to `anthropic/sonnet` indefinitely when per-agent config or quota-fallback chose another provider (Refs #1793, PR#1794, 2026-05-22)
- **terraphim_service genai dependency** switched from GitHub fork to crates.io release (PR#1844, 2026-05-24)
- **`publish = false`** removed from `terraphim_service`; publishing constraints hardened workspace-wide (PR#1843, 2026-05-24)
- **`ProxyConfig` and `LlmConfig` api_key** redacted from `Debug` output (Refs #1667, 2026-05-18)
- **`llm_api_key` and `atomic_server_secret`** redacted from `Debug` output (Refs #1661, 2026-05-18)
- **Credential fields** in `Debug` output hardened across config structs (Refs #1667, 2026-05-18)
- **`watch()` init errors** now propagated via oneshot channel instead of being swallowed (Refs #814, 2026-05-17)
- **UTF-8 char-boundary panic** in KG snippet extraction replaced with char-safe helper (Refs #1557, 2026-05-17)
- **`TrackerConfig` api_key** redacted from `Debug` output (Refs #1300, 2026-05-16)
- **`GiteaOutputConfig` token and secret** redacted from `Debug` output (Refs #1300, 2026-05-16)
- **`unsafe ptr::read`** replaced with `arc_memory_only()` in multi_agent examples (Refs #1497, 2026-05-16)
- **Deprecated `tempfile::into_path()`** replaced with `keep()` across workspace (2026-05-16)
- **RLM executor surface** hardened; agent search envelope and OpenCode hook fixed (Refs #870, 2026-05-16)

### CI

- **Native CI build gate repaired** non-existent `terraphim_gitea_runner` test step dropped from `ci-native.yml`; clippy errors blocking `native-ci/build` resolved (PR #2973, 2026-06-25)
- **Bigbox deployment rules** documented in `docs/`: git pull/push only; no cp/scp between machines (2026-06-23)
- **`rust-format` gate** added to `ci-main.yml` with pre-existing clippy error fixes (Refs #1390, 2026-05-16)

- **`QualityScore` type** added to `IndexedDocument` and `Document` in `terraphim_types`, carrying `logic_score`, `structure_score`, and `composite` (NaN-guarded) fields for downstream ranking (Refs #547)
- **Rustdoc on `terraphim_server`** added `//!` crate-level doc, struct/enum/field docs and function doc-comments across `src/lib.rs`, `src/error.rs`, `src/api.rs`, and all `src/workflows/` sub-modules -- `RUSTDOCFLAGS="-W missing-docs" cargo doc --no-deps` now produces zero warnings
- **Rustdoc on core public types** added doc comments to `ServiceError`, `TerraphimService`, middleware `Error`, rolegraph `Error`, `split_paragraphs`, `DocumentType`, `RouteDirective`, `MarkdownDirectives`, `Edge`, `ChatMessage`, and `Priority` across four crates (Refs #547)
- **Orchestrator webhook fix** resolves project from repo for unqualified `@adf:` mentions

### Security

- **World-readable sensitive config files** now emit tracing error/warn at load time via `warn_if_world_readable()` in orchestrator config and all `conf.d` include files (Refs #826)

### Docs

- **`BUILD.md`** build instructions and troubleshooting guide
- **`CONTRIBUTING.md`** contribution guidelines and code of conduct
- **Architecture Decision Records (ADRs)** in `docs/architecture/`
- **API documentation** auto-generated and published

## [0.2.3] - 2024-03-15

### Added

- **Docker Compose** setup for local development
- **Redis caching** support
- **Nginx reverse proxy** configuration
- **Health check endpoints**

## [0.2.2] - 2024-02-28

### Added

- **Knowledge Graph** routing and search
- **Multi-agent coordination** via `terraphim_multi_agent`
- **Session management** with persistence

## [0.2.1] - 2024-02-14

### Added

- **Thesaurus** support for term expansion
- **Document indexing** with quality scores
- **Search API** with ranking

## [0.2.0] - 2024-01-31

### Added

- **Initial release** of Terraphim AI platform
- **Agent spawning** via `terraphim_spawner`
- **LLM routing** with provider fallback
- **Web interface** for search and chat
