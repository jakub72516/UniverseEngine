//! Independent history replay.
//!
//! The verifier is intentionally a separate implementation from both the C++
//! engine and the Rust runtime. It consumes the authoritative event list,
//! applies the documented rules, and recomputes canonical state hashes.
//!
//! It proves that a history is *internally consistent with the published
//! strict-mode semantics*. It does not prove the physical model is correct,
//! and it cannot reconstruct ghost/ownership details that are not part of the
//! canonical state or event history.

use std::collections::HashMap;

use ue_core::agent::{AgentAction, AgentProgram, AgentUsage};
use ue_core::event::{Event, EventKind, GENESIS_SEQ};
use ue_core::hash::Hash;
use ue_core::manifest::WorldManifest;
use ue_core::state::{InitialState, Impulse};
use ue_core::ueasm::AgentContext;
use ue_core::{CoreError, CoreResult};

use crate::reference::ReferenceState;
use crate::ueasm;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VerificationReport {
    pub world_name: String,
    pub events_verified: u64,
    pub steps_executed: u64,
    pub spawned_entities: u64,
    pub removed_entities: u64,
    pub impulses_applied: u64,
    pub agent_runs_replayed: u64,
    pub agent_actions_applied: u64,
    pub hash_checkpoints_checked: u64,
    pub final_step_index: u64,
    pub final_entity_count: u64,
    pub final_state_hash: Hash,
    /// Checks the verifier actually performed. Reported verbatim in API and CLI
    /// output so operators cannot mistake hash equality for a broader proof.
    pub proven_claims: Vec<String>,
    pub limitations: Vec<String>,
}

fn limitations() -> Vec<String> {
    vec![
        "Replay proves strict-mode particle semantics for a single-owner world; it does not \
         independently model cluster ghost replicas, which are not present in canonical state."
            .to_string(),
        "AgentActions are re-executed with the independent `ueasm` interpreter in the verifier; \
         recorded actions and usage must equal the re-execution exactly. RegisterAgent events \
         validate that the bound entity exists, the program is bounded and the budget is within \
         world limits."
            .to_string(),
        "Hash equality proves the producer and verifier agree on the published deterministic \
         rules. It does not prove those rules are a physically correct model of nature."
            .to_string(),
        "Collision handling is discrete. Fast bodies can tunnel; the verifier accepts that \
         documented limitation rather than treating it as corruption."
            .to_string(),
        "Fast numeric mode is not bit-reproducible and is rejected by independent replay."
            .to_string(),
    ]
}

fn proven_claims() -> Vec<String> {
    vec![
        "Event sequence order is contiguous from genesis and every event passes schema and \
         world-limit validation."
            .to_string(),
        "Genesis references match the supplied manifest, ruleset and initial state."
            .to_string(),
        "Every spawn, removal, impulse and step was applied with the published strict numeric \
         semantics in canonical entity-id order."
            .to_string(),
        "Every registered agent program is bounded, its registered entity exists, and its \
         registered hash matches the program hash."
            .to_string(),
        "Every AgentActions event was re-executed with the independent `ueasm` interpreter: the \
         recorded actions and usage must equal the re-execution exactly."
            .to_string(),
        "Every recorded step checkpoint hash and the final state hash equal independently \
         recomputed hashes."
            .to_string(),
    ]
}

pub struct ReplayVerifier<'a> {
    manifest: &'a WorldManifest,
    initial: &'a InitialState,
    state: ReferenceState,
    agents: HashMap<String, (u64, AgentProgram)>,
}

impl<'a> ReplayVerifier<'a> {
    pub fn new(manifest: &'a WorldManifest, initial: &'a InitialState) -> CoreResult<Self> {
        manifest.validate()?;
        initial.validate(&manifest.ruleset)?;
        if initial.hash() != manifest.initial_state.hash {
            return Err(CoreError::integrity(
                "manifest initial-state hash does not match the supplied initial state",
            ));
        }
        let state = ReferenceState::from_entities(
            manifest.ruleset.clone(),
            manifest.seed,
            initial.entities.clone(),
        )
        .map_err(CoreError::integrity)?;
        Ok(Self {
            manifest,
            initial,
            state,
            agents: HashMap::new(),
        })
    }

    pub fn state(&self) -> &ReferenceState {
        &self.state
    }

    /// Replay the complete event list. `expected_final_hash` should come from
    /// an independently trusted snapshot/checkpoint, not from the same log
    /// being checked.
    pub fn replay(
        &mut self,
        events: &[Event],
        expected_final_hash: Option<Hash>,
    ) -> CoreResult<VerificationReport> {
        if events.is_empty() {
            return Err(CoreError::integrity("history contains no genesis event"));
        }
        let mut expected_next_seq = 0u64;
        let mut report = VerificationReport {
            world_name: self.manifest.name.clone(),
            events_verified: 0,
            steps_executed: 0,
            spawned_entities: 0,
            removed_entities: 0,
            impulses_applied: 0,
            agent_runs_replayed: 0,
            agent_actions_applied: 0,
            hash_checkpoints_checked: 0,
            final_step_index: 0,
            final_entity_count: 0,
            final_state_hash: Hash::ZERO,
            proven_claims: proven_claims(),
            limitations: limitations(),
        };

        for (position, event) in events.iter().enumerate() {
            if event.seq != expected_next_seq {
                return Err(CoreError::integrity(format!(
                    "event at position {position} has sequence {} but {expected_next_seq} was expected",
                    event.seq
                )));
            }
            expected_next_seq = event
                .seq
                .checked_add(1)
                .ok_or_else(|| CoreError::integrity("event sequence overflow"))?;
            event.validate(self.manifest)?;

            match &event.kind {
                EventKind::Genesis {
                    manifest_hash,
                    initial_state_hash,
                    initial_entities,
                } => {
                    if position != 0 || event.seq != GENESIS_SEQ {
                        return Err(CoreError::integrity(
                            "genesis may only appear at sequence zero",
                        ));
                    }
                    let actual_manifest = self.manifest.hash();
                    if *manifest_hash != actual_manifest {
                        return Err(CoreError::integrity(format!(
                            "genesis manifest hash {manifest_hash} does not match {actual_manifest}"
                        )));
                    }
                    let actual_initial = self.initial.hash();
                    if *initial_state_hash != actual_initial {
                        return Err(CoreError::integrity(format!(
                            "genesis initial-state hash {initial_state_hash} does not match \
                             {actual_initial}"
                        )));
                    }
                    if *initial_entities != self.initial.entities.len() as u64 {
                        return Err(CoreError::integrity(
                            "genesis entity count does not match the initial state",
                        ));
                    }
                }
                EventKind::Spawn { entities } => {
                    if position == 0 {
                        return Err(CoreError::integrity(
                            "first history event must be genesis",
                        ));
                    }
                    report.spawned_entities += entities.len() as u64;
                    self.state
                        .add_entities(entities.clone())
                        .map_err(CoreError::integrity)?;
                }
                EventKind::Remove { ids } => {
                    report.removed_entities += ids.len() as u64;
                    self.state
                        .remove_entities(ids)
                        .map_err(CoreError::integrity)?;
                }
                EventKind::Impulse { impulses } => {
                    report.impulses_applied += impulses.len() as u64;
                    self.state
                        .apply_impulses(impulses)
                        .map_err(CoreError::integrity)?;
                }
                EventKind::Step {
                    steps,
                    expected_state_hash,
                } => {
                    self.state.step(*steps).map_err(CoreError::integrity)?;
                    report.steps_executed += *steps;
                    if let Some(expected) = expected_state_hash {
                        let actual = self.state.state_hash();
                        if actual != *expected {
                            return Err(CoreError::integrity(format!(
                                "state hash mismatch after event {}: log records {expected}, \
                                 independent replay produced {actual}",
                                event.seq
                            )));
                        }
                        report.hash_checkpoints_checked += 1;
                    }
                }
                EventKind::Annotate { .. } => {}
                EventKind::AgentActions {
                    agent_id,
                    program_hash,
                    usage,
                    actions,
                } => {
                    self.apply_agent_actions(agent_id, program_hash, usage, actions, &mut report)?;
                }
                EventKind::RegisterAgent {
                    agent_id,
                    entity_id,
                    program,
                } => {
                    if !self.manifest.has_agents() {
                        return Err(CoreError::integrity(
                            "manifest does not permit the agent-vm extension",
                        ));
                    }
                    program.validate(&self.manifest.limits)?;
                    if *entity_id == 0 {
                        return Err(CoreError::integrity(
                            "agent registration entity id 0 is reserved",
                        ));
                    }
                    if self.state.find(*entity_id).is_none() {
                        return Err(CoreError::integrity(format!(
                            "agent '{agent_id}' registered bound entity {entity_id} does not exist"
                        )));
                    }
                    if let Some(prev) = self.agents.insert(agent_id.clone(), (*entity_id, program.clone())) {
                        let _ = prev;
                        return Err(CoreError::integrity(format!(
                            "agent '{agent_id}' is registered more than once"
                        )));
                    }
                }
                EventKind::SetOwners { ids, owners } => {
                    self.state
                        .set_owners(ids, owners)
                        .map_err(CoreError::integrity)?;
                }
                EventKind::SetGhosts { ids } => {
                    self.state
                        .set_ghosts(ids)
                        .map_err(CoreError::integrity)?;
                }
                EventKind::Merge { .. } => {
                    // Merge provenance does not alter this branch's canonical
                    // state; merged suffixes are replayed as ordinary events.
                }
            }
            report.events_verified += 1;
        }

        if events[0].seq != GENESIS_SEQ || !events[0].is_genesis() {
            return Err(CoreError::integrity(
                "history must begin with a genesis event",
            ));
        }

        report.final_step_index = self.state.step_index;
        report.final_entity_count = self.state.entity_count() as u64;
        report.final_state_hash = self.state.state_hash();
        if let Some(expected) = expected_final_hash {
            if expected != report.final_state_hash {
                return Err(CoreError::integrity(format!(
                    "final state hash {expected} does not match independently recomputed {}",
                    report.final_state_hash
                )));
            }
            report.hash_checkpoints_checked += 1;
        }
        Ok(report)
    }

    fn apply_agent_actions(
        &mut self,
        agent_id: &str,
        program_hash: &Hash,
        usage: &AgentUsage,
        actions: &[AgentAction],
        report: &mut VerificationReport,
    ) -> CoreResult<()> {
        let Some((entity_id, program)) = self.agents.get(agent_id).cloned() else {
            return Err(CoreError::integrity(format!(
                "AgentActions reference unregistered agent '{agent_id}'"
            )));
        };
        if program.hash() != *program_hash {
            return Err(CoreError::integrity(format!(
                "agent '{agent_id}' recorded program hash {program_hash} does not match the \
                 registered program hash {}",
                program.hash()
            )));
        }
        let context = self.agent_context(agent_id, entity_id, &program)?;
        // Re-execute with the independent interpreter; recorded output must
        // equal it exactly (see `ueasm::matches_recorded`).
        ueasm::matches_recorded(&program, &context, actions, usage)?;

        for action in actions {
            action.validate(self.manifest)?;
            match action {
                AgentAction::Impulse { id, delta_velocity } => {
                    self.state
                        .apply_impulses(&[Impulse {
                            id: *id,
                            delta_velocity: *delta_velocity,
                        }])
                        .map_err(CoreError::integrity)?;
                    report.impulses_applied += 1;
                }
                AgentAction::Spawn { entity } => {
                    self.state
                        .add_entities(vec![entity.clone()])
                        .map_err(CoreError::integrity)?;
                    report.spawned_entities += 1;
                }
                AgentAction::Remove { id } => {
                    self.state
                        .remove_entities(&[*id])
                        .map_err(CoreError::integrity)?;
                    report.removed_entities += 1;
                }
                AgentAction::Message { .. } => {}
            }
            report.agent_actions_applied += 1;
        }
        report.agent_runs_replayed += 1;
        Ok(())
    }

    fn agent_context(
        &self,
        agent_id: &str,
        entity_id: u64,
        _program: &AgentProgram,
    ) -> CoreResult<AgentContext> {
        let entity = self
            .state
            .entities()
            .iter()
            .find(|e| e.id == entity_id)
            .ok_or_else(|| {
                CoreError::integrity(format!(
                    "agent '{agent_id}' bound entity {entity_id} disappeared during replay"
                ))
            })?;
        Ok(AgentContext {
            agent_id: agent_id.to_string(),
            entity_id,
            step_index: self.state.step_index,
            entity_count: self.state.entities().len() as u64,
            position: entity.position,
            velocity: entity.velocity,
            mass: entity.mass,
            charge: entity.charge,
        })
    }
}

/// Convenience entry point for a complete history.
pub fn verify_history(
    manifest: &WorldManifest,
    initial: &InitialState,
    events: &[Event],
    expected_final_hash: Option<Hash>,
) -> CoreResult<VerificationReport> {
    ReplayVerifier::new(manifest, initial)?.replay(events, expected_final_hash)
}
