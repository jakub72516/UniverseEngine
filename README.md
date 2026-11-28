# Universe Engine

A persistent digital universe platform: a Rust control plane (runtime, API,
CLI, worker) driving a C++ high-performance, deterministic simulation engine
over a versioned, strictly reproducible particle ruleset.

## Layout

- `engine/` — C++ engine (`ue_engine` static lib), ABI in `engine/include/ue_engine.h`.
- `crates/ue-core` — versioned data model: world manifests, rulesets, event
  schema, canonical state encoding, `Limits`, scenarios/templates, and the
  deterministic `ueasm` agent-program interpreter.
- `crates/ue-engine-ffi` — safe Rust wrapper over the C ABI.
- `crates/ue-store` — durable event log (hash-chained append-only frames,
  torn-tail recovery), checked snapshot cache, atomic writes.
- `crates/ue-verifier` — independent replay verifier: reference physics
  re-execution plus authoritative history replay. Includes a second,
  independent `ueasm` interpreter for agent programs.
- `crates/ue-runtime` — durable world runtime: manifests, world/branch
  creation, crash recovery from logs and snapshots, event submission with
  request-id idempotency, time travel, fast-forward branches, agent VM
  coordination.
- `crates/ue-api` — axum HTTP server (API, dashboard, `/metrics`,
  `/api/metrics`).
- `crates/ue-cli` — `ue-cli`: create, simulate, branch, merge, verify, state,
  history, agents, metrics, single and sharded benchmarks.
- `crates/ue-worker` — worker: shard identity/placement/distribution, durable
  hot-replica sync + promotion, leader/follower failover loop.
- `crates/ue-client` — dependency-light HTTP client SDK for the API.
- `docs/operations.md` — build, deployment, sharding, replication,
  observability, backup and honest limits.
- `docs/architecture.md` — authority/derived-state model, determinism and
  verification claims, cluster topology.

## Build and test

Use `scripts/cargo.cmd` on Windows to set up the MSVC/CMake toolchain env:

```
cmake --build engine\build --config Release --parallel 4
engine\build\Release\ue_engine_tests.exe
.\scripts\cargo.cmd test --workspace
.\scripts\cargo.cmd run -p ue-cli -- bench --entities 2000 --steps 200 --batches 10
```

Current suite: **97 C++ engine checks** and **50 Rust tests**, all passing.
Rust coverage includes canonical encoding/round-trip, log corruption and
torn-tail recovery, request idempotency/conflicts, time travel, branch/merge
semantics, independent replay and agent verification, ownership/ghost
canonicalization, replication/promotion, lease-guarded failover, shard
placement/distribution, API routes and metrics, and the HTTP client.

## Quickstart (CLI)

```
# Create a deterministic demo world (2D periodic particles, gravity + Coulomb).
ue-cli --data data create-demo --world demo --entities 240 --steps 50 --verify

# Step, branch, time travel, merge.
ue-cli --data data step --world demo --steps 10
ue-cli --data data branch --world demo --source main --seq 5 --id alternative
ue-cli --data data state --world demo --seq 5
ue-cli --data data set-ghosts --world demo --ids "1,2"
ue-cli --data data set-owners --world demo --file owners.json
ue-cli --data data verify --world demo
ue-cli --data data metrics --format prometheus
```

### Cluster sharding, replication, failover

```powershell
# Deterministic shard identity (same immutable tuple on every node).
ue-worker init-cluster --store data --cluster demo --node n0 `
  --nodes n0,n1,n2 --shards 12
ue-worker shard-map --store data

# Offline placement into per-node stores.
ue-worker distribute --source data --targets "n0=data,n1=D:\n1,n2=D:\n2"

# Durable hot replica + explicit promotion.
ue-worker sync --leader-root data --store D:\replica --world demo
ue-worker promote --replica-root D:\replica --store D:\recovered --world demo

# Follower loop: sync while the leader exists, promote when it is gone.
ue-worker cluster --world demo --leader-root data --store D:\replica `
  --role follower --duration-s 60
```

Workers advance only worlds owned by their node when `cluster.json` is
present. Placement is deterministic but there is no quorum-based election,
live migration or network transport; see `docs/operations.md` for the exact
failure semantics.

### Observability

`ue-api` serves `GET /metrics` (Prometheus) and `GET /api/metrics` (JSON).
Metrics are derived from authoritative metadata and API counters; they do not
replace independent verification. Set `RUST_LOG` for structured runtime and
worker traces.

The `ue-client` crate provides a typed plain-HTTP SDK. The CLI uses it for a
quick endpoint check:

```
ue-cli ping --api 127.0.0.1:8080
```

### Agents (`ueasm`)

Agents are deterministic, bounded, sandboxed programs. Each agent is bound to
one entity; `impulse` only ever targets that entity.

```
# prog.json — bundle of AgentProgram
ue-cli --data data create-demo --world demo --entities 10
ue-cli --data data register-agent --world demo --entity-id 1 --name a1 --program prog.json
ue-cli --data data run-agent --world demo --agent a1
ue-cli --data data verify --world demo
```

## Guarantees (and what they do not prove)

See `crates/ue-verifier/src/replay.rs::limitations` and
`crates/ue-verifier/src/reference.rs`. Short version:

- Replay proves internal consistency of the authoritative log with the
  published strict-mode semantics (contiguous sequences, hash-chain integrity
  at the log layer, step checkpoints, agent actions, ghost-aware canonical
  state).
- Hash equality proves producer and verifier agree; it does **not** prove the
  ruleset is a physically correct model of nature (that would need ground
  truth: measured trajectories, cross-verification, acceptance tests).
- Ownership is modeled via ghost flags on entities (not separate replicas).

## Measured benchmarks

Debug build, one development machine, commands run as shown. Numbers are
examples, not guarantees; re-measure on your hardware.

| Workload | Result |
| --- | --- |
| 1 world, 500 entities × 50 steps | ~0.06 s simulate, ~394k entity-steps/s |
| 1 world, 2,000 entities × 200 steps | ~7.17 s simulate, ~56k entity-steps/s |
| 16 worlds/4 node threads, 500 entities × 50 steps | ~0.46 s wall, ~877k aggregate entity-steps/s |
| Independent verify, 2,000 entities × 200 steps | ~51 s |

The 2,000-entity case is much slower per entity-step than the 500-entity case
because interaction work grows with density; do not scale either number to
millions. The cluster figure is single-process threads over separate durable
stores, explicitly **not** a multi-host benchmark. `cluster-bench` prints
per-node placement and elapsed times so imbalance is visible.

## V1+ scope status

Implemented: engine C++ (physics, ABI), Rust control plane, runtime with
durable logs + snapshots + branches/time travel/fast-forward merge, agent VM
with runtime + independent verifier, HTTP API + dashboard, CLI, worker entry
point, ownership/ghost sharding, durable hot-replica sync + promotion,
leader/follower failover (lease-guarded promote on leader loss), cluster
identity with deterministic shard placement and offline distribution,
store/API metrics (Prometheus + JSON), sharded cluster benchmarks, tracing,
differential tests vs C++.

Still open: quorum-based leader election and fencing, live migration,
network replication transport, API authentication/TLS, and demonstrated
million-entity / multi-host scale. Published throughput numbers are
single-process measurements only; see `docs/operations.md`.
