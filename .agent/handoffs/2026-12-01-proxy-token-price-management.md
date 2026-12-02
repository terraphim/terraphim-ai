# Handover: LLM proxy end-to-end token and price management

**Campaign completed**: 2026-12-01
**Handover written**: 2026-12-02T09:04:55Z
**Change Slug**: `proxy-token-price-management`
**Repository of record**: `terraphim/terraphim-llm-proxy` (this file is a pointer; the canonical handover lives there)

---

## Progress Summary

- **Completed work**: The LLM proxy's end-to-end token and price management goal is met on all eight criteria — every token class captured, a vendor-verified governed price book, every request settled as priced or explicitly counted-unpriced, budgets enforced under concurrency, spend attributed to the key that incurred it with both requested and served model identities preserved, durable Prometheus visibility, independent review and merge-blocking gates on every shipped surface, and the whole chain validated on real production traffic. Twelve pull requests were merged; the tracker closed at zero open pull requests and zero open issues.
- **Current implementation state**: Production runs the merged `main` build. The deployed governed price book is byte-identical to the repository's, so the binary and the price book ship together.
- **Working vs blocked**: The goal works. **Five** items remain: **four** need an owner or a date rather than more code, and **one** needs a code change — replacing the session budget's lifetime accounting with a rolling window, now tracked as proxy issue #789. The other four are not yet tracked, so "the goal is met" must not be read as "nothing is outstanding".

---

## Artifact Index

- **Proxy handover**: `terraphim/terraphim-llm-proxy` → `docs/handover-2026-12-01-proxy-token-price-management.md` — merged to `main` via PR #788.
- **Proxy normative lessons**: `terraphim/terraphim-llm-proxy` → `docs/lessons-learned-2026-12-01.md` — merged to `main` via PR #788.
- **Compressed lessons**: `terraphim/terraphim-skills` → `lessons-learned.md`, section `2026-12-01` — merged to `main` via PRs #138 and #139.
- **Sibling security campaign**: `terraphim/gitea` → `.agent/handoffs/2026-12-01-gitea-advisory-campaign.md` — merged to `main` via PR #319.
- **Executive handover and normative lessons**: committed locally in a private repository but not yet published. The repository and host state are intentionally omitted from this public pointer.

---

## Current State

### Known-good

- Token capture, price resolution, settlement, budget enforcement, key attribution, Prometheus visibility, and live-traffic validation all verified against the running service.
- Unpriced rows are counted explicitly rather than presented as free or assigned an invented price — historical rows without trustworthy provider identity stay unpriced.
- Three surfaces that had escaped coverage are now merge-blocking: the desktop crate compile, the conditional Windows-target cross-compile (compile only — no Windows binary is executed), and the ledger's historical-row coverage.

### Partially working

- One of the four token classes has no live observations, because no provider in use reports it. The capture path is complete; the data does not exist yet.
- Windows-target compilation is not uniform across runner hosts — it compiles where the target is provisioned and skips loudly where it is not.

### Risky or broken

- Nothing in the shipped proxy is broken. The remaining risks are ownership-level hardening items rather than defects, and they are listed under Next Steps. Operational detail is deliberately kept out of this public pointer.

---

## Resume Procedure

1. Read the canonical handover in `terraphim/terraphim-llm-proxy`; it carries the exact commands, the live smoke test and the rollback artefacts.
2. Read `docs/lessons-learned-2026-12-01.md` in the same repository before changing the deploy path, the price book, or the budget scopes.
3. Treat the ledger as read-only from any working branch; test against a temporary database.

---

## Next Steps

1. Replace the session budget's lifetime accounting with a rolling window — the current semantics refuse a long-running session permanently once it crosses the cap. Tracked as proxy issue #789.
2. Provision the Windows target on every runner host so the merge-blocking compile is uniform.
3. Re-read the published rate for the model whose promotional pricing is pinned, when that promotion lapses, rather than guessing the post-promotion number. As of 2026-12-01 the published rate still matched the pinned row, so the pin is not yet stale.
4. Complete the outstanding credential-storage hardening; operational details are intentionally omitted from this public pointer.
5. Complete publication of the private executive artefacts; private repository and host state are intentionally omitted.

Only item 1 is tracked by an issue; items 2 to 5 are not. "The goal is met" must not be read as "nothing is outstanding".

---

## Open Questions and Risks

- The raised session cap is a weaker runaway guard than the original; a per-key override is the better instrument for a known long-lived client.

---

## Notes for the Next Session

- The lessons that generalise beyond the proxy are recorded as hard rules in the lessons document. The two that would have prevented the worst outcomes here: **a deploy script that only reports its inputs is not a guard**, and **a migration that moves a service must move its access paths too — verify from the consumer's host, not the provider's.**
