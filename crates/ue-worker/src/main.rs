//! Worker entry point.
//!
//! Roles:
//! - default: discover worlds, report branch summaries, advance owned worlds
//!   by one step (subject to cluster shard ownership when `cluster.json`
//!   exists);
//! - `init-cluster`: write the node's immutable cluster identity;
//! - `shard-map`: print the deterministic world placement for this cluster;
//! - `cluster`: leader/follower replication loop with promotion on leader loss.
//!
//! The worker is a single-node process by design; multiple workers coordinate
//! through shared durable stores and the identity file, not a consensus
//! protocol. See `docs/operations.md` for the honest operational scope.

use std::path::{Path, PathBuf};

use ue_core::CoreResult;
use ue_runtime::commands::SubmitCommand;
use ue_runtime::commands::SubmitRequest;
use ue_runtime::{RuntimeOptions, WorldStore, DEFAULT_DATA_DIR};
use ue_worker::identity::{parse_nodes, ClusterIdentity};
use ue_worker::sharding::ShardPlan;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("init-cluster") => run_init_cluster(&args[1..]),
        Some("shard-map") => run_shard_map(&args[1..]),
        Some("distribute") => run_distribute(&args[1..]),
        Some("sync") => run_sync(&args[1..]),
        Some("promote") => run_promote(&args[1..]),
        Some("cluster") => run_cluster(&args[1..]),
        Some(other) if !other.starts_with("--") => {
            Err(format!(
                "unknown worker command '{other}' (expected init-cluster, shard-map, distribute, sync, promote or cluster)"
            ))
        }
        _ => run_worker(),
    };
    if let Err(err) = result {
        eprintln!("worker: {err}");
        std::process::exit(1);
    }
}

fn arg_value(args: &[String], index: &mut usize) -> Result<String, String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("{} requires a value", args[*index - 1]))
}

fn run_init_cluster(args: &[String]) -> Result<(), String> {
    let mut store = String::new();
    let mut cluster = String::new();
    let mut node = String::new();
    let mut nodes = String::new();
    let mut shards: u32 = 8;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--store" => store = arg_value(args, &mut i)?,
            "--cluster" => cluster = arg_value(args, &mut i)?,
            "--node" => node = arg_value(args, &mut i)?,
            "--nodes" => nodes = arg_value(args, &mut i)?,
            "--shards" => {
                shards = arg_value(args, &mut i)?
                    .parse()
                    .map_err(|_| "--shards must be an integer".to_string())?
            }
            other => return Err(format!("unknown init-cluster argument {other}")),
        }
        i += 1;
    }
    if store.is_empty() || cluster.is_empty() || node.is_empty() || nodes.is_empty() {
        return Err(
            "init-cluster requires --store, --cluster, --node, --nodes and optional --shards"
                .to_string(),
        );
    }
    let root = PathBuf::from(store);
    let identity = ClusterIdentity::load_or_create(
        &root,
        cluster,
        node,
        shards,
        parse_nodes(&nodes).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    println!(
        "{}",
        serde_json::to_string_pretty(&identity).map_err(|e| e.to_string())?
    );
    Ok(())
}

fn run_shard_map(args: &[String]) -> Result<(), String> {
    let mut store_dir = String::new();
    let mut worlds_arg: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--store" => store_dir = arg_value(args, &mut i)?,
            "--worlds" => worlds_arg = Some(arg_value(args, &mut i)?),
            other => return Err(format!("unknown shard-map argument {other}")),
        }
        i += 1;
    }
    if store_dir.is_empty() {
        return Err("shard-map requires --store".to_string());
    }
    let root = PathBuf::from(&store_dir);
    let identity = ClusterIdentity::load(&root)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("no {}/cluster.json; run init-cluster first", root.display()))?;
    let store = WorldStore::open(&root, RuntimeOptions::default()).map_err(|e| e.to_string())?;
    let worlds: Vec<String> = match worlds_arg {
        Some(value) => value
            .split(',')
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(ToString::to_string)
            .collect(),
        None => store.list(),
    };
    let plan = ShardPlan::build(identity.clone(), &worlds);
    plan.check(&worlds).map_err(|e| e.to_string())?;
    let output = serde_json::json!({
        "cluster": identity.cluster_id,
        "node": identity.node_id,
        "shards": identity.shard_count,
        "nodes": identity.nodes,
        "placement": identity.placement(&worlds),
        "by_node": plan.by_node,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&output).map_err(|e| e.to_string())?
    );
    Ok(())
}

fn run_sync(args: &[String]) -> Result<(), String> {
    let mut leader_root = String::new();
    let mut store = String::new();
    let mut world = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--leader-root" => leader_root = arg_value(args, &mut i)?,
            "--store" => store = arg_value(args, &mut i)?,
            "--world" => world = arg_value(args, &mut i)?,
            other => return Err(format!("unknown sync argument {other}")),
        }
        i += 1;
    }
    if leader_root.is_empty() || store.is_empty() || world.is_empty() {
        return Err("sync requires --leader-root, --store and --world".to_string());
    }
    let copied = ue_worker::replication::sync_world(
        Path::new(&leader_root),
        Path::new(&store),
        &world,
    )
    .map_err(|e| e.to_string())?;
    let replica = WorldStore::open(Path::new(&store), RuntimeOptions::default())
        .map_err(|e| e.to_string())?;
    let head = replica
        .world(&world)
        .and_then(|w| w.branch("main"))
        .map(|b| b.head_seq())
        .map_err(|e| e.to_string())?;
    println!("synced world {world}: {copied} file(s) copied, head {head}");
    Ok(())
}

fn run_promote(args: &[String]) -> Result<(), String> {
    let mut replica_root = String::new();
    let mut store = String::new();
    let mut world = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--replica-root" => replica_root = arg_value(args, &mut i)?,
            "--store" => store = arg_value(args, &mut i)?,
            "--world" => world = arg_value(args, &mut i)?,
            other => return Err(format!("unknown promote argument {other}")),
        }
        i += 1;
    }
    if replica_root.is_empty() || store.is_empty() || world.is_empty() {
        return Err("promote requires --replica-root, --store and --world".to_string());
    }
    ue_worker::replication::promote(
        Path::new(&replica_root),
        Path::new(&store),
        &world,
    )
    .map_err(|e| e.to_string())?;
    let promoted = WorldStore::open(Path::new(&store), RuntimeOptions::default())
        .map_err(|e| e.to_string())?;
    let head = promoted
        .world(&world)
        .and_then(|w| w.branch("main"))
        .map(|b| b.head_seq())
        .map_err(|e| e.to_string())?;
    println!("promoted world {world}: head {head}");
    Ok(())
}

fn run_distribute(args: &[String]) -> Result<(), String> {
    let mut source = String::new();
    let mut targets_arg = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--source" => source = arg_value(args, &mut i)?,
            "--targets" => targets_arg = arg_value(args, &mut i)?,
            other => return Err(format!("unknown distribute argument {other}")),
        }
        i += 1;
    }
    if source.is_empty() || targets_arg.is_empty() {
        return Err("distribute requires --source and --targets node=path,...".to_string());
    }
    let source = PathBuf::from(source);
    let identity = ClusterIdentity::load(&source)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("no {}/cluster.json; run init-cluster first", source.display()))?;
    let mut targets = std::collections::BTreeMap::new();
    for entry in targets_arg.split(',').filter(|e| !e.trim().is_empty()) {
        let (node, path) = entry
            .split_once('=')
            .ok_or_else(|| format!("target '{entry}' must be node=path"))?;
        if !identity.nodes.iter().any(|member| member == node.trim()) {
            return Err(format!("target node '{}' is not a cluster member", node.trim()));
        }
        targets.insert(node.trim().to_string(), PathBuf::from(path.trim()));
    }
    let report = ue_worker::sharding::distribute(&source, &identity, &targets)
        .map_err(|e| e.to_string())?;
    let output = serde_json::json!({
        "cluster": identity.cluster_id,
        "moved": report.moved,
        "placement": report.placement,
        "targets": report.targets,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&output).map_err(|e| e.to_string())?
    );
    Ok(())
}

/// Minimal cluster runner: follower syncs the leader and promotes on leader
/// loss; leader reports its head. Testable via `cluster_step`.
fn run_cluster(args: &[String]) -> Result<(), String> {
    let mut world = String::new();
    let mut leader_root = String::new();
    let mut store = String::new();
    let mut role = ue_worker::cluster::Role::Follower;
    let mut duration_s: u64 = 30;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--world" => world = arg_value(args, &mut i)?,
            "--leader-root" => leader_root = arg_value(args, &mut i)?,
            "--store" => store = arg_value(args, &mut i)?,
            "--role" => {
                role = match arg_value(args, &mut i)?.as_str() {
                    "leader" => ue_worker::cluster::Role::Leader,
                    "follower" => ue_worker::cluster::Role::Follower,
                    other => return Err(format!("unknown role '{other}'")),
                }
            }
            "--duration-s" => {
                duration_s = arg_value(args, &mut i)?
                    .parse()
                    .map_err(|_| "--duration-s must be an integer".to_string())?
            }
            other => return Err(format!("unknown cluster argument {other}")),
        }
        i += 1;
    }
    if world.is_empty() || leader_root.is_empty() || store.is_empty() {
        return Err("cluster needs --world, --leader-root, --store".to_string());
    }
    let leader_root = PathBuf::from(&leader_root);
    let store_root = PathBuf::from(&store);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(duration_s);
    loop {
        let (head, promoted) = ue_worker::cluster::cluster_step(
            &world,
            &leader_root,
            &store_root,
            &store_root,
            role,
        )
        .map_err(|e| e.to_string())?;
        println!(
            "cluster {} head {}",
            if promoted { "promoted" } else { "ok" },
            head
        );
        if std::time::Instant::now() >= deadline {
            return Ok(());
        }
        std::thread::sleep(ue_worker::cluster::poll_interval());
    }
}

fn load_identity(root: &Path) -> CoreResult<Option<ClusterIdentity>> {
    ClusterIdentity::load(root)
}

fn run_worker() -> Result<(), String> {
    let root = std::env::var("UE_DATA").unwrap_or_else(|_| DEFAULT_DATA_DIR.to_string());
    let mut store =
        WorldStore::open(Path::new(&root), RuntimeOptions::default()).map_err(|e| e.to_string())?;
    let identity = load_identity(Path::new(&root)).map_err(|e| e.to_string())?;
    let owned: Option<Vec<String>> = identity.as_ref().map(|identity| {
        store
            .list()
            .into_iter()
            .filter(|world| identity.owns_world(world))
            .collect()
    });
    for id in store.list() {
        let world = match store.world(&id) {
            Ok(world) => world,
            Err(err) => {
                eprintln!("worker: open world {id}: {err}");
                continue;
            }
        };
        let summary = world.summary().expect("summary");
        let ownership = match (&identity, &owned) {
            (Some(identity), Some(owned)) => {
                if owned.contains(&id) {
                    format!(" owned by {}", identity.node_id)
                } else {
                    format!(
                        " owned by {} (skipped)",
                        identity.owner_of(&id)
                    )
                }
            }
            _ => String::new(),
        };
        for branch in &summary.branches {
            println!(
                "worker: world {} branch {} seq {} step {} entities {} state {}{}",
                id,
                branch.branch_id,
                branch.head_seq,
                branch.step_index,
                branch.entity_count,
                branch.state_hash,
                ownership
            );
        }
    }
    for id in store.list() {
        if let Some(owned) = &owned {
            if !owned.contains(&id) {
                continue;
            }
        }
        if let Err(err) = store.world_mut(&id).and_then(|w| {
            w.submit(
                "main",
                SubmitRequest {
                    request_id: Some(format!("worker-step-{id}")),
                    author: "worker".to_string(),
                    timestamp_ms: None,
                    command: SubmitCommand::Step { steps: 1 },
                },
            )
        }) {
            eprintln!("worker: step world {id}: {err}");
        }
    }
    Ok(())
}
