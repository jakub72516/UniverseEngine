# Architecture

Universe Engine separates **authority** (event history) from **derived
execution state** (engines, snapshots, indexes, metrics) and keeps deployment
placement outside immutable world content.

## Component graph

```
                manifest + initial_state (immutable, content-hashed)
                              |
                              v
  ue-core  ────────────►  ue-runtime  ◄──── ue-engine-ffi ──── C++ engine
  (schema, hashes,         (worlds,                 (safe ABI)      (physics)
   ruleset, event,          branches,
   ueasm, scenarios)        submit, verify)
                              |  |
              ┌───────────────┘  └───────────────┐
              v                                  v
        ue-store (log, snapshots)          ue-verifier (independent replay)
              ^
              |
    ue-worker (identity, sharding, replication, failover)
              ^
              |
        ue-cli / ue-api / ue-client (operators and integrations)
```

## Authority and derived state

- `manifest.json` and `initial_state.json` are immutable for a world.
  Their canonical hashes are recorded in the manifest/lineage and event log.
- Each branch has one append-only `events.uelog`. Frames carry sequence,
  payload length, CRC32 and a SHA-256 hash chain bound to
  `(world_id, branch_id)`.
- `lineage.json` records branch metadata (head, step index, state hash) but is
  repaired from logs on open. It is not authority.
- Snapshots are checked caches. A missing or corrupt snapshot falls back to
  the previous snapshot or full replay.
- `World` keeps an in-memory engine at the branch head. `state_at(seq)`
  materializes historical state by replaying from the nearest snapshot.
- Metrics are recomputed from summaries on each scrape.

## Determinism

The strict numeric mode is bit-reproducible for a fixed manifesto/ruleset,
initial state and event log:

- Fixed ruleset constants are hashed into the manifest; `threads` is an
  execution hint and is excluded from the ruleset hash.
- Neighbor candidates are sorted deterministically in strict mode; thread
  count and layout never change the resulting bits.
- Canonical state is `SHA-256("UE-STATE-v1\0" || canonical bytes)` with a
  documented field order. C++ and the Rust verifier implement the same
  encoding independently.
- Simulation never consults wall-clock time. Event timestamps are metadata,
  not physics inputs.
- JSON persistence enables `float_roundtrip` so initial-state hashes survive
  save/reopen.
- Owned entities and ghosts are tracked separately; ghosts are force sources
  and are excluded from canonical state.
- `ueasm` execution is bounded (instructions, memory, output). Runtime and
  verifier each have an independent interpreter; recorded actions and usage
  must match re-execution exactly.

Fast numeric mode is permitted for throughput, but its tradeoffs are
documented and independent replay rejects it.

## Verification claims

Replay verifies that, under strict-mode rules:

1. sequences are contiguous and hash-chain frames are intact at the log
   layer;
2. each event is valid for the state at its sequence;
3. step checkpoints and final canonical hashes match re-execution;
4. historical/query state is reproducible;
5. agent actions are exactly the bounded VM output;
6. ownership/ghost canonicalization agrees with the engine.

It does **not** prove that the physics model matches nature, that a manifest
describes the intended universe, or that an operator-supplied hash is
trustworthy. Hash equality means producer and independent verifier agree.

## Cluster model

- A world's manifest is deployment-independent. Cluster identity lives in
  `<store>/cluster.json` so content hashes never depend on infrastructure.
- `(cluster_id, shard_count, nodes)` is immutable for a cluster generation.
  World -> shard is a hash; shard -> node is modulo the sorted node list.
  Every node computes the same placement without a coordinator.
- Each node store holds only its owned worlds. `distribute` performs offline
  placement and verifies each target opens exactly its planned set.
- Replication syncs whole world directories. A follower may promote a replica
  when the leader world is absent and its lease is absent/expired. The lease
  is a guard, not quorum election.
- All cluster operations are explicit/offline except the follower poll loop.
  There is no live migration, network transport, consensus or automatic
  rebalancing.

## Failure model

| Layer | Failure | Result |
| --- | --- | --- |
| Log | torn tail | automatic recovery with warning |
| Log | corrupt complete frame | fatal open error |
| Snapshot | missing/corrupt | fallback/replay |
| Runtime | duplicate request | original outcome or conflict |
| Replica | behind leader | sync |
| Replica | ahead of leader | refuse sync, promote |
| Cluster | leader loss | lease-guarded promotion |
| Cluster | split visibility | possible split brain (documented) |
| API | process restart | store reopens from logs |

## Out of scope (this slice)

Network consensus, TLS/auth, multi-tenant isolation, live migration, network
replication, distributed transactions across worlds, GPU/MPI execution, and
million-entity production tuning. Benchmarks are single-process unless stated.
