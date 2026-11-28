//! Derived operational metrics for a durable world store.
//!
//! Metrics are *derived* from authoritative metadata: they never become an
//! independent source of truth. Collecting them re-reads branch summaries, so
//! a metrics scrape can be compared with `verify` but does not replace it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use ue_core::CoreResult;

use crate::commands::{BranchSummary, WorldSummary};
use crate::WorldStore;

pub const METRICS_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchMetrics {
    pub branch_id: String,
    pub status: String,
    pub head_seq: u64,
    pub event_count: u64,
    pub step_index: u64,
    pub entity_count: u64,
    pub state_hash: String,
    /// Bytes in the authoritative event log.
    pub log_bytes: u64,
    pub snapshot_count: usize,
    pub recovery_warnings: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorldMetrics {
    pub world_id: String,
    pub name: String,
    pub manifest_hash: String,
    pub ruleset_hash: String,
    pub created_at_ms: u64,
    pub branches: Vec<BranchMetrics>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreMetrics {
    pub schema_version: u32,
    pub world_count: usize,
    pub branch_count: usize,
    pub entity_count_total: u64,
    pub event_count_total: u64,
    pub warning_count: usize,
    pub failed_world_count: usize,
    pub failures: BTreeMap<String, String>,
    pub worlds: Vec<WorldMetrics>,
}

impl StoreMetrics {
    pub fn collect(store: &WorldStore) -> CoreResult<Self> {
        let mut metrics = StoreMetrics {
            schema_version: METRICS_SCHEMA_VERSION,
            world_count: store.worlds.len(),
            branch_count: 0,
            entity_count_total: 0,
            event_count_total: 0,
            warning_count: 0,
            failed_world_count: store.failures.len(),
            failures: store.failures.clone(),
            worlds: Vec::with_capacity(store.worlds.len()),
        };
        for world in store.worlds.values() {
            metrics.worlds.push(world_metrics(&world.summary()?)?);
        }
        for world in &metrics.worlds {
            metrics.branch_count += world.branches.len();
            for branch in &world.branches {
                metrics.entity_count_total = metrics
                    .entity_count_total
                    .saturating_add(branch.entity_count);
                metrics.event_count_total =
                    metrics.event_count_total.saturating_add(branch.event_count);
                metrics.warning_count += branch.recovery_warnings;
            }
        }
        Ok(metrics)
    }

    /// Prometheus text exposition. Stable metric names are part of the
    /// observability contract; add new series rather than renaming.
    pub fn prometheus(&self) -> String {
        let mut out = String::with_capacity(2048);
        out.push_str("# HELP ue_worlds Number of worlds successfully opened.\n");
        out.push_str("# TYPE ue_worlds gauge\n");
        out.push_str(&format!("ue_worlds {}\n", self.world_count));
        out.push_str("# HELP ue_world_failures Worlds that failed to open.\n");
        out.push_str("# TYPE ue_world_failures gauge\n");
        out.push_str(&format!("ue_world_failures {}\n", self.failed_world_count));
        out.push_str("# HELP ue_branches Number of branches.\n");
        out.push_str("# TYPE ue_branches gauge\n");
        out.push_str(&format!("ue_branches {}\n", self.branch_count));
        out.push_str("# HELP ue_entities Sum of entity counts across branch heads.\n");
        out.push_str("# TYPE ue_entities gauge\n");
        out.push_str(&format!("ue_entities {}\n", self.entity_count_total));
        out.push_str("# HELP ue_events Sum of authoritative event counts across branches.\n");
        out.push_str("# TYPE ue_events gauge\n");
        out.push_str(&format!("ue_events {}\n", self.event_count_total));
        out.push_str("# HELP ue_recovery_warnings Branch recovery warnings observed at open.\n");
        out.push_str("# TYPE ue_recovery_warnings gauge\n");
        out.push_str(&format!("ue_recovery_warnings {}\n", self.warning_count));
        for world in &self.worlds {
            let w = escape_label(&world.world_id);
            out.push_str(&format!(
                "ue_world_branches{{world=\"{w}\"}} {}\n",
                world.branches.len()
            ));
            for branch in &world.branches {
                let b = escape_label(&branch.branch_id);
                out.push_str(&format!(
                    "ue_branch_head_seq{{world=\"{w}\",branch=\"{b}\"}} {}\n",
                    branch.head_seq
                ));
                out.push_str(&format!(
                    "ue_branch_step_index{{world=\"{w}\",branch=\"{b}\"}} {}\n",
                    branch.step_index
                ));
                out.push_str(&format!(
                    "ue_branch_entities{{world=\"{w}\",branch=\"{b}\"}} {}\n",
                    branch.entity_count
                ));
                out.push_str(&format!(
                    "ue_branch_events{{world=\"{w}\",branch=\"{b}\"}} {}\n",
                    branch.event_count
                ));
                out.push_str(&format!(
                    "ue_branch_log_bytes{{world=\"{w}\",branch=\"{b}\"}} {}\n",
                    branch.log_bytes
                ));
            }
        }
        out
    }
}

fn world_metrics(summary: &WorldSummary) -> CoreResult<WorldMetrics> {
    Ok(WorldMetrics {
        world_id: summary.world_id.clone(),
        name: summary.name.clone(),
        manifest_hash: summary.manifest_hash.to_hex(),
        ruleset_hash: summary.ruleset_hash.to_hex(),
        created_at_ms: summary.created_at_ms,
        branches: summary.branches.iter().map(branch_metrics).collect(),
    })
}

fn branch_metrics(summary: &BranchSummary) -> BranchMetrics {
    BranchMetrics {
        branch_id: summary.branch_id.clone(),
        status: format!("{:?}", summary.status).to_ascii_lowercase(),
        head_seq: summary.head_seq,
        event_count: summary.head_seq.saturating_add(1),
        step_index: summary.step_index,
        entity_count: summary.entity_count,
        state_hash: summary.state_hash.to_hex(),
        log_bytes: summary.log_bytes,
        snapshot_count: summary.snapshot_count,
        recovery_warnings: summary.recovery_warnings.len(),
    }
}

fn escape_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}
