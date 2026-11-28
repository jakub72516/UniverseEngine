use std::path::PathBuf;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use serde_json::json;
use ue_core::event::EventKind;
use ue_core::hash::Hash;
use ue_core::manifest::WorldManifest;
use ue_core::scenarios::demo_world;
use ue_core::state::InitialState;
use ue_runtime::commands::{
    CreateWorldRequest, EntityQuery, EntityView, SubmitCommand, SubmitRequest,
};
use ue_runtime::metrics::StoreMetrics;
use ue_runtime::{RuntimeOptions, WorldStore, DEFAULT_DATA_DIR};
use ue_worker::identity::ClusterIdentity;
use ue_worker::sharding::ShardPlan;

#[derive(Parser)]
#[command(
    name = "ue-cli",
    version,
    about = "Universe Engine command line",
    long_about = "Create, simulate, branch and independently verify persistent particle worlds."
)]
struct Cli {
    #[arg(long, global = true, default_value = DEFAULT_DATA_DIR, env = "UE_DATA")]
    data: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a deterministic demo world from the built-in template.
    CreateDemo {
        #[arg(long)]
        world: String,
        #[arg(long, default_value_t = 42)]
        seed: u64,
        #[arg(long, default_value_t = 240)]
        entities: u64,
        /// Run this many steps immediately after creation.
        #[arg(long, default_value_t = 0)]
        steps: u64,
        /// Independently verify the world after stepping.
        #[arg(long)]
        verify: bool,
    },
    /// Create a world from manifest and initial-state JSON files.
    Create {
        #[arg(long)]
        world: String,
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        initial: PathBuf,
    },
    /// List worlds and branches.
    List,
    /// Show detailed world metadata.
    Show {
        #[arg(long)]
        world: String,
    },
    /// Advance a branch by simulation steps.
    Step {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        steps: u64,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Spawn entities from a JSON array (EntitySpec objects).
    Spawn {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Remove entities by comma-separated id list.
    Remove {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        ids: String,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Apply impulses from a JSON array (Impulse objects).
    Impulse {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Mark entities as owned by the given shard ids (JSON array of {id, owner}).
    SetOwners {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Mark entities as ghosts by id (comma-separated list).
    SetGhosts {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        ids: String,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Attach an annotation event to history.
    Annotate {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        value: String,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Register a `ueasm` agent program bound to an existing entity id.
    RegisterAgent {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        entity_id: u64,
        #[arg(long)]
        name: String,
        #[arg(long)]
        program: PathBuf,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Run a registered agent: append its authoritative VM actions to history.
    RunAgent {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        agent: String,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Read current or historical state.
    State {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        branch: String,
        /// Historical event sequence. Defaults to branch head.
        #[arg(long)]
        seq: Option<u64>,
        #[arg(long, num_args = 3, value_names = ["X", "Y", "Z"])]
        min: Option<Vec<f64>>,
        #[arg(long, num_args = 3, value_names = ["X", "Y", "Z"])]
        max: Option<Vec<f64>>,
        #[arg(long, default_value_t = 1000)]
        limit: u32,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Show event history.
    History {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long, default_value_t = 0)]
        from: u64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Independently replay and verify a branch.
    Verify {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        branch: String,
        /// Trusted final state hash. Defaults to the runtime engine hash.
        #[arg(long)]
        expect: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Create a branch at a historical sequence.
    Branch {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        source: String,
        #[arg(long)]
        seq: u64,
        #[arg(long)]
        id: String,
        #[arg(long)]
        name: Option<String>,
    },
    /// Fast-forward merge a descendant branch into its ancestor.
    Merge {
        #[arg(long)]
        world: String,
        #[arg(long)]
        target: String,
        #[arg(long)]
        source: String,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// List snapshots for a branch.
    Snapshots {
        #[arg(long)]
        world: String,
        #[arg(long, default_value = "main")]
        branch: String,
    },
    /// Print derived store metrics (JSON or Prometheus text).
    Metrics {
        #[arg(long, default_value = "json", value_parser = ["json", "prometheus"])]
        format: String,
    },
    /// Check a remote API's health endpoint using the client SDK.
    Ping {
        #[arg(long, default_value = "127.0.0.1:8080")]
        api: String,
    },
    /// Measure create/step/verify throughput on a temporary demo world.
    Bench {
        #[arg(long, default_value_t = 2000)]
        entities: u64,
        #[arg(long, default_value_t = 200)]
        steps: u64,
        #[arg(long, default_value_t = 10)]
        batches: u64,
    },
    /// Measure sharded throughput across node threads (one durable store per
    /// node) using deterministic cluster placement.
    ClusterBench {
        #[arg(long, default_value_t = 2000)]
        entities: u64,
        #[arg(long, default_value_t = 200)]
        steps: u64,
        #[arg(long, default_value_t = 4)]
        nodes: u32,
        #[arg(long, default_value_t = 4)]
        batches: u64,
    },
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    if let Command::Ping { api } = &cli.command {
        let client = ue_client::Client::new(api)
            .with_context(|| format!("invalid API address {api}"))?;
        let health = client.health()?;
        println!("{} health {}", client.base_url(), health);
        return Ok(());
    }
    if let Command::Bench {
        entities,
        steps,
        batches,
    } = cli.command
    {
        return bench(entities, steps, batches);
    }
    if let Command::ClusterBench {
        entities,
        steps,
        nodes,
        batches,
    } = cli.command
    {
        return cluster_bench(entities, steps, nodes, batches);
    }
    let mut store = WorldStore::open(&cli.data, RuntimeOptions::default())
        .with_context(|| format!("open data directory {}", cli.data.display()))?;
    match cli.command {
        Command::CreateDemo {
            world,
            seed,
            entities,
            steps,
            verify,
        } => {
            let (manifest, initial) = demo_world(&world, seed, entities);
            let summary = store.create(CreateWorldRequest {
                world_id: Some(world.clone()),
                manifest,
                initial,
            })?;
            println!("created world {} with {} entities", summary.world_id, entities);
            if steps > 0 {
                let outcome = submit(
                    &mut store,
                    &world,
                    "main",
                    SubmitCommand::Step { steps },
                    Some(format!("demo-{steps}")),
                )?;
                println!(
                    "stepped {} -> seq {}, step {}, state {}",
                    steps, outcome.seq, outcome.step_index, outcome.state_hash
                );
            }
            if verify {
                print_verification(&store, &world, "main", None, false)?;
            }
        }
        Command::Create {
            world,
            manifest,
            initial,
        } => {
            let manifest_text = std::fs::read_to_string(&manifest)
                .with_context(|| format!("read {}", manifest.display()))?;
            let manifest: WorldManifest = serde_json::from_str(&manifest_text)
                .with_context(|| format!("parse {}", manifest.display()))?;
            let initial_text = std::fs::read_to_string(&initial)
                .with_context(|| format!("read {}", initial.display()))?;
            let initial: InitialState = serde_json::from_str(&initial_text)
                .with_context(|| format!("parse {}", initial.display()))?;
            let summary = store.create(CreateWorldRequest {
                world_id: Some(world),
                manifest,
                initial,
            })?;
            println!("{}", serde_json::to_string_pretty(&summary)?);
        }
        Command::List => {
            let worlds = store.list();
            if worlds.is_empty() {
                println!("no worlds");
            }
            for id in worlds {
                let world = store.world(&id)?;
                let summary = world.summary()?;
                println!(
                    "{}  {} branch(es)  manifest {}",
                    summary.world_id,
                    summary.branches.len(),
                    summary.manifest_hash
                );
                for branch in summary.branches {
                    println!(
                        "  {:<20} seq {:<8} step {:<10} entities {:<8} {}",
                        branch.branch_id,
                        branch.head_seq,
                        branch.step_index,
                        branch.entity_count,
                        branch.state_hash
                    );
                }
            }
            for (id, error) in &store.failures {
                println!("failed world {id}: {error}");
            }
        }
        Command::Show { world } => {
            let summary = store.world(&world)?.summary()?;
            println!("{}", serde_json::to_string_pretty(&summary)?);
        }
        Command::Step {
            world,
            branch,
            steps,
            request_id,
        } => {
            let outcome = submit(
                &mut store,
                &world,
                &branch,
                SubmitCommand::Step { steps },
                request_id,
            )?;
            println!(
                "seq {} step {} entities {} state {} duplicate={}",
                outcome.seq,
                outcome.step_index,
                outcome.entity_count,
                outcome.state_hash,
                outcome.duplicate
            );
        }
        Command::Spawn {
            world,
            branch,
            file,
            request_id,
        } => {
            let entities: Vec<ue_core::EntitySpec> =
                serde_json::from_slice(&std::fs::read(&file)?)
                    .with_context(|| format!("parse {}", file.display()))?;
            let outcome = submit(
                &mut store,
                &world,
                &branch,
                SubmitCommand::Spawn { entities },
                request_id,
            )?;
            println!(
                "seq {} entities {} state {}",
                outcome.seq, outcome.entity_count, outcome.state_hash
            );
        }
        Command::Remove {
            world,
            branch,
            ids,
            request_id,
        } => {
            let ids: Vec<u64> = ids
                .split(',')
                .map(|s| s.trim().parse::<u64>())
                .collect::<std::result::Result<_, _>>()
                .context("parse --ids as comma-separated integers")?;
            let outcome = submit(
                &mut store,
                &world,
                &branch,
                SubmitCommand::Remove { ids },
                request_id,
            )?;
            println!(
                "seq {} entities {} state {}",
                outcome.seq, outcome.entity_count, outcome.state_hash
            );
        }
        Command::Impulse {
            world,
            branch,
            file,
            request_id,
        } => {
            let impulses: Vec<ue_core::Impulse> =
                serde_json::from_slice(&std::fs::read(&file)?)
                    .with_context(|| format!("parse {}", file.display()))?;
            let outcome = submit(
                &mut store,
                &world,
                &branch,
                SubmitCommand::Impulse { impulses },
                request_id,
            )?;
            println!(
                "seq {} step {} state {}",
                outcome.seq, outcome.step_index, outcome.state_hash
            );
        }
        Command::Annotate {
            world,
            branch,
            key,
            value,
            request_id,
        } => {
            let outcome = submit(
                &mut store,
                &world,
                &branch,
                SubmitCommand::Annotate { key, value },
                request_id,
            )?;
            println!("seq {} state {}", outcome.seq, outcome.state_hash);
        }
        Command::SetOwners {
            world,
            branch,
            file,
            request_id,
        } => {
            let assignments: Vec<(u64, u32)> = serde_json::from_slice(
                &std::fs::read(&file).with_context(|| format!("read {}", file.display()))?,
            )
            .with_context(|| format!("parse {} as [{{id: u64, owner: u32}}]", file.display()))?;
            let outcome = submit(
                &mut store,
                &world,
                &branch,
                SubmitCommand::SetOwners { assignments },
                request_id,
            )?;
            println!("seq {} entities {} state {}", outcome.seq, outcome.entity_count, outcome.state_hash);
        }
        Command::SetGhosts {
            world,
            branch,
            ids,
            request_id,
        } => {
            let ids: Vec<u64> = ids
                .split(',')
                .map(|s| s.trim().parse::<u64>())
                .collect::<std::result::Result<_, _>>()
                .context("parse --ids as comma-separated integers")?;
            let outcome = submit(
                &mut store,
                &world,
                &branch,
                SubmitCommand::SetGhosts { ids },
                request_id,
            )?;
            println!("seq {} entities {} state {}", outcome.seq, outcome.entity_count, outcome.state_hash);
        }
        Command::RegisterAgent {
            world,
            branch,
            entity_id,
            name,
            program,
            request_id,
        } => {
            let program: ue_core::AgentProgram = serde_json::from_slice(
                &std::fs::read(&program)
                    .with_context(|| format!("read {}", program.display()))?,
            )
            .with_context(|| format!("parse agent program {}", program.display()))?;
            let outcome = submit(
                &mut store,
                &world,
                &branch,
                SubmitCommand::RegisterAgent {
                    agent_id: name,
                    entity_id,
                    program,
                },
                request_id,
            )?;
            println!("seq {} state {}", outcome.seq, outcome.state_hash);
        }
        Command::RunAgent {
            world,
            branch,
            agent,
            request_id,
        } => {
            let outcome = submit(
                &mut store,
                &world,
                &branch,
                SubmitCommand::RunAgent { agent_id: agent },
                request_id,
            )?;
            let events = store.world(&world)?.branch_events(&branch)?;
            let event = events.last().expect("event just appended");
            if let EventKind::AgentActions {
                agent_id,
                usage,
                actions,
                ..
            } = &event.kind
            {
                println!("agent {agent_id}");
                println!("seq {}", outcome.seq);
                println!("{}", serde_json::to_string_pretty(usage)?);
                println!("{}", serde_json::to_string_pretty(actions)?);
            } else {
                anyhow::bail!("expected AgentActions, got {}", event.kind.as_name());
            }
        }
        Command::State {
            world,
            branch,
            seq,
            min,
            max,
            limit,
            json,
            output,
        } => {
            let world_ref = store.world(&world)?;
            let branch_ref = world_ref.branch(&branch)?;
            let bounds_min = world_ref.manifest.ruleset.bounds_min;
            let bounds_max = world_ref.manifest.ruleset.bounds_max;
            let query = EntityQuery {
                min: min.map(|v| [v[0], v[1], v[2]]).unwrap_or(bounds_min),
                max: max.map(|v| [v[0], v[1], v[2]]).unwrap_or(bounds_max),
                limit,
                include_ghosts: false,
            };
            let value = match seq {
                None => serde_json::to_value(branch_ref.state_view(query)?)?,
                Some(seq) => {
                    let materialized = branch_ref.state_at(seq)?;
                    let selected = filter_entities(&materialized.state.entities, &query);
                    json!({
                        "world_id": world,
                        "branch_id": branch,
                        "seq": seq,
                        "step_index": materialized.step_index,
                        "state_hash": materialized.state_hash,
                        "entity_count": materialized.entity_count,
                        "truncated": selected.len() as u32 >= query.limit,
                        "entities": selected,
                    })
                }
            };
            if let Some(path) = output {
                std::fs::write(&path, serde_json::to_vec_pretty(&value)?)
                    .with_context(|| format!("write {}", path.display()))?;
                println!("wrote {}", path.display());
            } else if json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                print_state(&value);
            }
        }
        Command::History {
            world,
            branch,
            from,
            limit,
            json,
        } => {
            let events = store.world(&world)?.history(&branch, from, limit)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&events)?);
            } else {
                for event in events {
                    let kind = event
                        .kind
                        .as_name()
                        .to_string();
                    println!(
                        "{:>8}  {:<18} {:<16} {}",
                        event.seq,
                        kind,
                        event.author,
                        event.hash()
                    );
                }
            }
        }
        Command::Verify {
            world,
            branch,
            expect,
            json,
        } => {
            let expected = match expect {
                Some(value) => Some(
                    Hash::from_hex(&value).map_err(|e| anyhow::anyhow!("invalid --expect: {e}"))?,
                ),
                None => None,
            };
            print_verification(&store, &world, &branch, expected, json)?;
        }
        Command::Branch {
            world,
            source,
            seq,
            id,
            name,
        } => {
            let name = name.unwrap_or_else(|| id.clone());
            let summary = store.create_branch(&world, &source, seq, &id, &name)?;
            println!("{}", serde_json::to_string_pretty(&summary)?);
        }
        Command::Merge {
            world,
            target,
            source,
            note,
        } => {
            let summary = store.merge(&world, &target, &source, &note)?;
            println!("{}", serde_json::to_string_pretty(&summary)?);
        }
        Command::Snapshots { world, branch } => {
            let snapshots = store.snapshots(&world, &branch)?;
            println!("{}", serde_json::to_string_pretty(&snapshots)?);
        }
        Command::Metrics { format } => {
            let metrics = StoreMetrics::collect(&store)?;
            if format == "prometheus" {
                print!("{}", metrics.prometheus());
            } else {
                println!("{}", serde_json::to_string_pretty(&metrics)?);
            }
        }
        Command::Bench { .. } | Command::ClusterBench { .. } => unreachable!(),
        Command::Ping { .. } => unreachable!(),
    }
    Ok(())
}

fn submit(
    store: &mut WorldStore,
    world: &str,
    branch: &str,
    command: SubmitCommand,
    request_id: Option<String>,
) -> Result<ue_runtime::SubmitOutcome> {
    Ok(store.world_mut(world)?.submit(
        branch,
        SubmitRequest {
            request_id,
            author: "cli".to_string(),
            timestamp_ms: None,
            command,
        },
    )?)
}

fn print_verification(
    store: &WorldStore,
    world: &str,
    branch: &str,
    expected: Option<Hash>,
    json_output: bool,
) -> Result<()> {
    let report = store.world(world)?.verify(branch, expected)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!("world:            {}", report.world_name);
    println!("events verified:  {}", report.events_verified);
    println!("steps executed:   {}", report.steps_executed);
    println!("final step:       {}", report.final_step_index);
    println!("final entities:   {}", report.final_entity_count);
    println!("final state hash: {}", report.final_state_hash);
    println!("hash checkpoints: {}", report.hash_checkpoints_checked);
    println!("claimed guarantees:");
    for claim in &report.proven_claims {
        println!("  - {claim}");
    }
    println!("limitations:");
    for limitation in &report.limitations {
        println!("  - {limitation}");
    }
    Ok(())
}

fn print_state(value: &serde_json::Value) {
    println!(
        "seq {} step {} entities {} hash {}",
        value["seq"], value["step_index"], value["entity_count"], value["state_hash"]
    );
    if let Some(entities) = value["entities"].as_array() {
        println!("{:>8}  {:>4}  {:>10} {:>10}  {:>9} {:>9}", "id", "mat", "x", "y", "vx", "vy");
        for entity in entities.iter().take(50) {
            println!(
                "{:>8}  {:>4}  {:>10.3} {:>10.3}  {:>9.3} {:>9.3}",
                entity["id"],
                entity["material"],
                entity["position"][0].as_f64().unwrap_or(0.0),
                entity["position"][1].as_f64().unwrap_or(0.0),
                entity["velocity"][0].as_f64().unwrap_or(0.0),
                entity["velocity"][1].as_f64().unwrap_or(0.0)
            );
        }
        if entities.len() > 50 {
            println!("... {} more", entities.len() - 50);
        }
    }
}

fn filter_entities(entities: &[ue_core::EntitySpec], query: &EntityQuery) -> Vec<EntityView> {
    entities
        .iter()
        .filter(|e| {
            (0..3).all(|axis| {
                e.position[axis] >= query.min[axis] && e.position[axis] <= query.max[axis]
            })
        })
        .take(query.limit as usize)
        .map(|e| EntityView {
            id: e.id,
            material: e.material,
            owned: true,
            owner: 0,
            position: e.position,
            velocity: e.velocity,
            mass: e.mass,
            radius: e.radius,
            charge: e.charge,
        })
        .collect()
}

fn cluster_bench(entities: u64, steps: u64, nodes: u32, batches: u64) -> Result<()> {
    if batches == 0 || steps == 0 || entities == 0 || nodes == 0 {
        bail!("cluster-bench requires positive entities, steps, nodes and batches");
    }
    if nodes > 16 {
        bail!("cluster-bench supports at most 16 node threads in one process");
    }
    if entities > 100_000 {
        bail!("demo template limits worlds to 100000 entities");
    }
    let root = std::env::temp_dir().join(format!(
        "ue-cluster-bench-{}-{}",
        std::process::id(),
        ue_core::now_ms()
    ));
    let result = (|| -> Result<()> {
        let node_ids: Vec<String> = (0..nodes).map(|i| format!("n{i}")).collect();
        let identity = ClusterIdentity::new(
            "bench-cluster".to_string(),
            node_ids[0].clone(),
            nodes * 4,
            node_ids.clone(),
        )?;
        let worlds: Vec<String> = (0..nodes * 4)
            .map(|i| format!("bench-{i}"))
            .collect();
        let plan = ShardPlan::build(identity.clone(), &worlds);
        plan.check(&worlds)?;

        // Each node persists the same membership with its own node id.
        for node in &identity.nodes {
            let mut local = identity.clone();
            local.node_id = node.clone();
            local.save(&root.join(node))?;
        }
        for node in &identity.nodes {
            std::fs::create_dir_all(root.join(node))?;
        }

        let t0 = Instant::now();
        for (node, owned) in &plan.by_node {
            if owned.is_empty() {
                continue;
            }
            let mut store = WorldStore::open(root.join(node), RuntimeOptions::default())?;
            for world in owned {
                let index = worlds
                    .iter()
                    .position(|candidate| candidate == world)
                    .unwrap_or(0) as u64;
                let (manifest, initial) =
                    demo_world(world, 42 + index, entities);
                store.create(CreateWorldRequest {
                    world_id: Some(world.clone()),
                    manifest,
                    initial,
                })?;
            }
        }
        let create_secs = t0.elapsed().as_secs_f64();

        let mut jobs = Vec::new();
        for node in &identity.nodes {
            let owned = plan.by_node.get(node).cloned().unwrap_or_default();
            jobs.push((node.clone(), root.join(node), owned));
        }
        let t1 = Instant::now();
        let joined = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for (node, node_root, owned) in jobs {
                handles.push(scope.spawn(
                    move || -> Result<(String, f64, u64, Vec<(String, u64, String)>)> {
                        let mut store =
                            WorldStore::open(&node_root, RuntimeOptions::default())?;
                        let start = Instant::now();
                        let mut completed_steps = 0u64;
                        let per_batch = (steps + batches - 1) / batches;
                        for world in &owned {
                            let mut done = 0u64;
                            for batch_index in 0..batches {
                                let batch = per_batch.min(steps - done);
                                if batch == 0 {
                                    break;
                                }
                                submit(
                                    &mut store,
                                    world,
                                    "main",
                                    SubmitCommand::Step { steps: batch },
                                    Some(format!(
                                        "cluster-bench-{node}-{world}-{batch_index}"
                                    )),
                                )?;
                                done += batch;
                            }
                            completed_steps += done;
                        }
                        let elapsed = start.elapsed().as_secs_f64();
                        let mut heads = Vec::new();
                        for world in &owned {
                            let branch = store.world(world)?.branch("main")?;
                            heads.push((
                                world.clone(),
                                branch.head_seq(),
                                branch.meta.state_hash.to_hex(),
                            ));
                        }
                        Ok((node, elapsed, completed_steps, heads))
                    },
                ));
            }
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .map_err(|_| anyhow::anyhow!("cluster-bench node thread panicked"))?
                })
                .collect::<Result<Vec<_>>>()
        })?;
        let wall_secs = t1.elapsed().as_secs_f64();

        let mut per_node = joined;
        per_node.sort_by(|a, b| a.0.cmp(&b.0));
        let completed: u64 = per_node.iter().map(|(_, _, steps, _)| steps).sum();
        let expected = worlds.len() as u64 * steps;
        if completed != expected {
            bail!(
                "cluster-bench completed {completed} steps, expected {expected}"
            );
        }
        let entity_steps = completed as f64 * entities as f64;
        println!("nodes:                          {nodes}");
        println!("worlds:                         {}", worlds.len());
        println!("shards:                         {}", identity.shard_count);
        println!("entities/world:                 {entities}");
        println!("steps/world:                    {steps}");
        println!("batches/world:                  {batches}");
        println!("create (s):                     {create_secs:.3}");
        println!("simulate wall (s):              {wall_secs:.3}");
        println!(
            "aggregate entity-steps/s:       {:.0}",
            entity_steps / wall_secs
        );
        println!("per-node:");
        for (node, elapsed, completed, heads) in &per_node {
            let rate = if *elapsed > 0.0 {
                *completed as f64 * entities as f64 / elapsed
            } else {
                0.0
            };
            println!(
                "  {node:<4} worlds {:<2} steps {:<6} elapsed {:.3}s entity-steps/s {:.0}",
                heads.len(),
                completed,
                elapsed,
                rate
            );
            for (world, head, state) in heads {
                println!("    {world:<16} head {head} state {state}");
            }
        }
        println!(
            "note: single-process node threads over separate durable stores; not a multi-host network benchmark."
        );
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&root);
    result
}

fn bench(entities: u64, steps: u64, batches: u64) -> Result<()> {
    if batches == 0 || steps == 0 || entities == 0 {
        bail!("bench requires positive entities, steps and batches");
    }
    let root = std::env::temp_dir().join(format!(
        "ue-bench-{}-{}",
        std::process::id(),
        ue_core::now_ms()
    ));
    let result = (|| -> Result<()> {
        let mut store = WorldStore::open(&root, RuntimeOptions::default())?;
        let (manifest, initial) = demo_world("bench", 42, entities);
        let t0 = Instant::now();
        store.create(CreateWorldRequest {
            world_id: Some("bench".to_string()),
            manifest,
            initial,
        })?;
        let create_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let per_batch = (steps + batches - 1) / batches;
        let t1 = Instant::now();
        let mut done = 0u64;
        for i in 0..batches {
            let batch = per_batch.min(steps - done);
            if batch == 0 {
                break;
            }
            submit(
                &mut store,
                "bench",
                "main",
                SubmitCommand::Step { steps: batch },
                Some(format!("bench-{i}")),
            )?;
            done += batch;
        }
        let step_secs = t1.elapsed().as_secs_f64();
        let world = store.world("bench")?;
        let branch = world.branch("main")?;
        let t2 = Instant::now();
        let report = world.verify("main", Some(branch.meta.state_hash))?;
        let verify_secs = t2.elapsed().as_secs_f64();
        let entity_steps = entities as f64 * done as f64;
        println!("entities:             {entities}");
        println!("steps:                {done}");
        println!("batches:              {batches}");
        println!("create+snapshot (ms): {create_ms:.2}");
        println!("simulate (s):         {step_secs:.3}");
        println!("entity-steps/s:       {:.0}", entity_steps / step_secs);
        println!("verify (s):           {verify_secs:.3}");
        println!("verified events:      {}", report.events_verified);
        println!("final state hash:     {}", report.final_state_hash);
        println!("final entities:       {}", report.final_entity_count);
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&root);
    result
}
