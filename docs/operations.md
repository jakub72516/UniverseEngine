# Operations Guide

This guide describes how to build, run, shard, replicate and observe Universe
Engine. It states the operational limits explicitly; the system does not hide
them behind aspirational claims.

## Build

Requirements: Rust 1.85+, CMake 3.20+, a C++20 compiler (MSVC 2022 on
Windows), and a platform that can build the engine static library.

```powershell
# Windows (sets up the MSVC/CMake environment)
.\scripts\cargo.cmd build --release
cmake --build engine\build --config Release --parallel 4
engine\build\Release\ue_engine_tests.exe
.\scripts\cargo.cmd test --workspace
```

Release artifacts:

| Binary | Purpose |
| --- | --- |
| `target/release/ue-cli` | create/simulate/branch/verify/benchmark |
| `target/release/ue-api` | HTTP API and dashboard |
| `target/release/ue-worker` | shard worker, replication and failover loop |

The engine is linked statically into the Rust binaries through
`ue-engine-ffi`; no engine DLL/`.so` needs to be deployed separately.

The full suite currently reports **97 C++ engine checks** and **50 Rust
tests**, all passing. No test is skipped or ignored.

Create a distributable zip (release binaries plus docs) with:

```powershell
.\scripts\package.cmd            # writes dist/universe-engine.zip
```

## Data layout

A store root is a directory (`--data`, `UE_DATA`, or `UE_API_DATA`):

```
<root>/
  cluster.json                  # optional cluster identity (worker)
  worlds/
    <world-id>/
      manifest.json             # immutable world definition + hashes
      initial_state.json        # immutable initial entities
      lineage.json              # derived branch metadata (rebuilt on open)
      branches/
        <branch-id>/
          events.uelog          # authoritative hash-chained event log
          snapshots/            # checked, rebuildable snapshots
```

`events.uelog` is the source of truth. `lineage.json` and snapshots are
derived caches: deleting a snapshot is safe, and a stale lineage file is
repaired from the logs on open. Only a torn *tail frame* is recovered
automatically; corruption in a complete frame is fatal and must be restored
from a replica or backup.

## Single-node workflow

```powershell
ue-cli --data data create-demo --world demo --entities 240 --steps 50
ue-cli --data data verify --world demo
ue-cli --data data metrics --format prometheus
ue-api                              # UE_API_DATA defaults to ./data
```

The API is read/write and intentionally has no authentication in this slice.
Bind it behind a trusted gateway; do not expose it directly to untrusted
networks.

## Observability

`ue-api` exposes:

- `GET /health` — liveness only (does not prove a world replays).
- `GET /api/metrics` — JSON store and API counters.
- `GET /metrics` — Prometheus text exposition.

Stable series include `ue_worlds`, `ue_world_failures`, `ue_branches`,
`ue_entities`, `ue_events`, `ue_recovery_warnings`,
`ue_branch_{head_seq,step_index,entities,events,log_bytes}`,
`ue_api_requests_total`, `ue_api_errors_total`, `ue_api_mutations_total` and
`ue_api_verifications_total`.

Metrics are derived from authoritative metadata on each scrape. They are
gauges for state and counters for process activity; they do not replace
`verify`. A warning count above zero means a branch was repaired at open and
should be investigated.

The runtime and worker emit `tracing` events. Set `RUST_LOG` (for example
`RUST_LOG=ue_runtime=debug,ue_worker=debug`) to control verbosity. The worker
also prints one line per replication/failover iteration.

## Cluster sharding

Sharding is deterministic placement, not a consensus protocol. Every node
persists the same immutable `(cluster_id, shard_count, nodes)` tuple; world
ownership is `hash(cluster_id, world_id) % shard_count`, mapped onto the
sorted node list.

```powershell
# 1. Write the identity into every store root (one node id per invocation).
ue-worker init-cluster --store D:\n0 --cluster prod --node n0 `
  --nodes n0,n1,n2 --shards 48

# 2. Inspect the placement computed from any node.
ue-worker shard-map --store D:\n0

# 3. Offline: move worlds from a build/staging root into per-node stores.
#    The staging root must already carry the cluster identity (run
#    init-cluster on it with node n0 first). Target stores must be empty.
#    node=path entries must cover every cluster member.
ue-worker distribute --source D:\staging `
  --targets "n0=D:\n0,n1=D:\n1,n2=D:\n2"

# 4. Each worker advances only worlds it owns.
$env:UE_DATA = "D:\n0"; ue-worker
```

`distribute` is an offline placement tool: stop workers first. It moves world
directories, rewrites each target's `cluster.json` with the correct node id,
reopens every target store, and fails if the resulting world sets do not
exactly match the shard plan. There is no live migration or automatic
rebalancing. Changing `shard_count` or membership requires an explicit
reconfiguration and redistribution; `init-cluster` refuses to silently change
immutable values.

Limits:

- `shard_count` is 1..=4096 and node count is 1..=64.
- The assignment is uniform-ish by hash, not weighted by world size.
- A node with zero assigned worlds is valid and prints as such.
- Shards are placement units for *whole worlds*. Entity-level sharding uses
  owner/ghost events inside a world and is independent of cluster shards.

## Replication and failover

Phase 1 uses durable hot replicas:

```powershell
# Sync one world from a leader store into a replica store (idempotent).
ue-worker sync --leader-root D:\n0 --store D:\replica --world demo
# Promote the replica when the leader is gone.
ue-worker promote --replica-root D:\replica --store D:\recovered --world demo
```

If your build exposes the cluster loop instead:

```powershell
ue-worker cluster --world demo --leader-root D:\n0 --store D:\replica `
  --role follower --duration-s 60
```

A follower polls every five seconds, byte-syncs the world, and promotes its
replica when the leader world directory is absent **and** the leader lease
(`cluster-leader.json`) is absent or expired. Leaders renew a 10-second lease
with a monotonically increasing epoch on every iteration; promotion writes
the next epoch. Promotion verifies the promoted world opens and its logs
replay.

Honest limits:

- The lease reduces accidental double promotion but is not quorum-based
  election or fencing. If two nodes can both write while unable to see each
  other for longer than the TTL, split brain remains possible.
- Detection is world-directory availability plus the lease file, not a
  network heartbeat. Replication copies whole world directories over a shared
  filesystem or a directory synchronizer. There is no network protocol,
  compression, delta transfer, TLS or authentication.
- Replica ahead of its leader is rejected; promote it instead of syncing it.
- No automatic reintegration after failover.

Use this for single-machine durability and manual disaster recovery, not as a
replacement for a consensus-backed database.

## Backup and restore

Stop writers (or snapshot the filesystem atomically), then copy the entire
store root. To restore, copy it back and run `ue-cli --data <root> list` and
`ue-cli --data <root> verify --world <id>`. Snapshots can be deleted; logs
cannot. Keep replicas on a different physical device if durability matters.

## Benchmarks

All benchmarks are single-process unless stated. Report the machine and
profile alongside numbers.

```powershell
# Single world: create + step + independent verify.
ue-cli --data <tmp> bench --entities 2000 --steps 200 --batches 10

# Sharded placement: one thread and one durable store per node.
ue-cli cluster-bench --entities 2000 --steps 200 --nodes 4 --batches 4
```

`cluster-bench` creates `4 * nodes` worlds, places them with the same
deterministic shard function, and advances each node's worlds in its own
thread. Its throughput number is a **single-machine multi-store** number, not
a multi-host network benchmark. It reports per-node elapsed time and final
heads so uneven placement is visible.

The debug-profile baseline recorded during development is roughly
`56,000 entity-steps/s` for a 2,000-entity world and `394,000 entity-steps/s`
for a 500-entity world, with independent replay verification much slower than
simulation. A 4-node/16-world debug run at 500 entities and 50 steps measured
about `877,000 aggregate entity-steps/s` in ~0.46 s wall time. Release builds
are faster; re-run the command on your hardware rather than extrapolating. No
claim of millions of entities, thousands of worlds or a specific production
scale is made: the demo template caps worlds at 100,000 entities and all
published numbers come from the commands above.

## Failure semantics

| Failure | Behavior |
| --- | --- |
| Torn last log frame | Recovered automatically at open; warning recorded |
| Corrupt complete frame | Open fails; world listed under `failures` |
| Missing/corrupt snapshot | Falls back to the previous snapshot or log replay |
| Duplicate request id | Returns the original outcome; conflicting payload is rejected |
| Replica behind leader | Sync copies missing files, verifies branch heads |
| Replica ahead of leader | Sync refused; operator must promote |
| Leader gone (cluster mode) | Follower promotes its replica |
| Shard identity mismatch | Worker refuses to trust the store; explicit reconfiguration required |

## Security scope

No authentication, authorization, TLS, multi-tenant isolation or sandboxing
beyond the bounded `ueasm` VM is implemented. Manifest/event validation,
bounded reads and request limits are present. Treat the API and worker as
trusted-local components in this slice.
