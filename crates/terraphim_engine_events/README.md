# terraphim_engine_events

Deprecated one-release compatibility facade for the shared TACP
`EngineEvent` vocabulary. New code must depend on
[`protocol-engine-events`](https://git.terraphim.cloud/terraphim/agent-communication-protocol)
directly. The facade re-exports its canonical event types, while retaining
the original golden serialisation vectors in `tests/golden/`.

## API breaks from 0.1.0

- `TrustLevel` is now `protocol_engine_events::TrustLevel`, rather than
  `terraphim_types::shared_learning::TrustLevel`. The variants (`L0` to `L3`)
  and the serde form (`"L0"` to `"L3"`) are unchanged, but the protocol type
  has no inherent methods and fewer traits. Lost: `as_str`, `weight`,
  `allows_wiki_sync`, `display_name`, `Default` (was `L1`), `Display`,
  `FromStr` (with `TrustLevelError`) and `PartialOrd` (ordered by weight).
  Gained: `Hash`. Code that compares levels, parses them or relies on the
  default must convert to `terraphim_types::shared_learning::TrustLevel` (for
  example through its serde form) or match on the variants.
- `EngineEvent::message_type()` now returns `protocol_core::MessageType`,
  rather than `&str`.
- `EngineEvent` now has additional protocol event variants. Existing
  exhaustive matches over the four evolution variants must add a wildcard arm
  or handle the new variants.
- The legacy `EVO_*_TYPE` constants remain with their string values but are
  deprecated. Use `MessageType` values instead.

Stable Rust cannot deprecate a glob re-export. This crate-level documentation
and the deprecated shim-owned constants are therefore the migration notice.

The canonical contract carries the evolution lifecycle family (`evo.*`) from
the Terraphim Agent Communication Protocol specification, section 5.1:

| Wire name     | Variant             |
|---------------|---------------------|
| `evo.propose` | `EvolutionProposed` |
| `evo.approve` | `EvolutionApproved` |
| `evo.reject`  | `EvolutionRejected` |
| `evo.applied` | `EvolutionApplied`  |

Serialisation uses a `type` tag with the exact dotted TACP message-type name
for evolution payloads and preserves the original vector format.

`EvolutionApplied` retains private identity fields and its
`EvolutionApplied::from_approval` constructor, which requires an
`EvolutionApprove` reference.
