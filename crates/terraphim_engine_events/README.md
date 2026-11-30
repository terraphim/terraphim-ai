# terraphim_engine_events

Deprecated one-release compatibility facade for the shared TACP
`EngineEvent` vocabulary. New code must depend on
[`protocol-engine-events`](https://git.terraphim.cloud/terraphim/agent-communication-protocol)
directly. The facade re-exports its canonical event types, while retaining
the original golden serialisation vectors in `tests/golden/`.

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
