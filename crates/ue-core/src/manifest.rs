use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};
use crate::hash::{hash_parts, Hash};
use crate::limits::Limits;
use crate::ruleset::{push_f64, push_str, push_u32, push_u64, Ruleset};

pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Material {
    pub id: u32,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_color")]
    pub color: String,
    #[serde(default = "default_density")]
    pub density: f64,
    #[serde(default = "default_radius")]
    pub default_radius: f64,
    #[serde(default)]
    pub default_charge: f64,
    #[serde(default = "default_one")]
    pub restitution: f64,
}

fn default_color() -> String {
    "#8ab4f8".to_string()
}
fn default_density() -> f64 {
    1.0
}
fn default_radius() -> f64 {
    0.5
}
fn default_one() -> f64 {
    1.0
}

impl Material {
    pub fn validate(&self) -> CoreResult<()> {
        if self.name.trim().is_empty() || self.name.len() > 96 {
            return Err(CoreError::validation(
                "material name must contain 1..=96 characters",
            ));
        }
        if !self.density.is_finite() || self.density < 0.0 {
            return Err(CoreError::validation(format!(
                "material {} density must be finite and non-negative",
                self.id
            )));
        }
        if !self.default_radius.is_finite() || self.default_radius < 0.0 {
            return Err(CoreError::validation(format!(
                "material {} default_radius must be finite and non-negative",
                self.id
            )));
        }
        if !self.default_charge.is_finite() {
            return Err(CoreError::validation(format!(
                "material {} default_charge must be finite",
                self.id
            )));
        }
        if !(0.0..=1.0).contains(&self.restitution) {
            return Err(CoreError::validation(format!(
                "material {} restitution must be in [0,1]",
                self.id
            )));
        }
        if !self.color.starts_with('#') || self.color.len() != 7 {
            return Err(CoreError::validation(format!(
                "material {} color must be #RRGGBB",
                self.id
            )));
        }
        if !self.color[1..].bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(CoreError::validation(format!(
                "material {} color must be #RRGGBB",
                self.id
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExtensionKind {
    /// Deterministic bounded agent virtual machine. Actions proposed by
    /// agents are validated by the coordinator before they become events.
    AgentVm,
    /// Read-only historical/query APIs. This extension is always available to
    /// readers; listing it documents that a world permits published queries.
    Query,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Extension {
    pub kind: ExtensionKind,
    pub version: u32,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

impl Extension {
    fn validate(&self) -> CoreResult<()> {
        if self.version != 1 {
            return Err(CoreError::unsupported(format!(
                "extension {:?} version {} is not supported",
                self.kind, self.version
            )));
        }
        let allowed: BTreeSet<&str> = match self.kind {
            ExtensionKind::AgentVm => ["read-state-summary", "propose-actions", "emit-message"]
                .into_iter()
                .collect(),
            ExtensionKind::Query => ["read-current-state", "read-history"]
                .into_iter()
                .collect(),
        };
        for capability in &self.capabilities {
            if !allowed.contains(capability.as_str()) {
                return Err(CoreError::validation(format!(
                    "extension {:?} capability '{capability}' is not supported",
                    self.kind
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InitialStateRef {
    pub file: String,
    pub hash: Hash,
    pub entity_count: u64,
}

impl InitialStateRef {
    pub fn validate(&self) -> CoreResult<()> {
        if self.file != "initial_state.json" {
            return Err(CoreError::validation(
                "initial_state.file must be 'initial_state.json' in schema v1",
            ));
        }
        if self.hash.is_zero() {
            return Err(CoreError::validation(
                "initial_state.hash must be a non-zero SHA-256",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldManifest {
    pub schema_version: u32,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    /// Deterministic simulation seed. It is part of the versioned manifest
    /// even though the current `particles` ruleset uses no random decisions.
    #[serde(default)]
    pub seed: u64,
    pub created_at_ms: u64,
    pub ruleset: Ruleset,
    pub materials: Vec<Material>,
    pub initial_state: InitialStateRef,
    pub limits: Limits,
    #[serde(default)]
    pub extensions: Vec<Extension>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

impl WorldManifest {
    pub fn validate(&self) -> CoreResult<()> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(CoreError::unsupported(format!(
                "manifest schema {} is not supported (expected {})",
                self.schema_version, MANIFEST_SCHEMA_VERSION
            )));
        }
        if self.name.trim().is_empty() || self.name.len() > 200 {
            return Err(CoreError::validation(
                "world name must contain 1..=200 characters",
            ));
        }
        if self.description.len() > 10_000 {
            return Err(CoreError::validation("description is too long"));
        }
        if self.author.len() > 200 {
            return Err(CoreError::validation("author is too long"));
        }
        self.ruleset.validate()?;
        self.limits.validate()?;
        self.initial_state.validate()?;
        if self.limits.max_entities > self.ruleset.max_entities {
            return Err(CoreError::validation(
                "limits.max_entities must not exceed ruleset.max_entities",
            ));
        }
        if self.initial_state.entity_count > self.limits.max_entities {
            return Err(CoreError::validation(
                "initial entity count exceeds limits.max_entities",
            ));
        }
        if self.materials.is_empty() {
            return Err(CoreError::validation(
                "at least one material must be declared",
            ));
        }
        let mut material_ids = BTreeSet::new();
        let mut material_names = BTreeSet::new();
        for material in &self.materials {
            material.validate()?;
            if !material_ids.insert(material.id) {
                return Err(CoreError::validation(format!(
                    "duplicate material id {}",
                    material.id
                )));
            }
            if !material_names.insert(material.name.to_ascii_lowercase()) {
                return Err(CoreError::validation(format!(
                    "duplicate material name '{}'",
                    material.name
                )));
            }
        }

        let mut extension_kinds = BTreeSet::new();
        for extension in &self.extensions {
            extension.validate()?;
            if !extension_kinds.insert(extension.kind) {
                return Err(CoreError::validation(format!(
                    "duplicate extension {:?}",
                    extension.kind
                )));
            }
        }
        if self.tags.len() > 64 {
            return Err(CoreError::validation("too many tags"));
        }
        for tag in &self.tags {
            if tag.is_empty() || tag.len() > 64 {
                return Err(CoreError::validation("tag length must be 1..=64"));
            }
        }
        if self.metadata.len() > 128 {
            return Err(CoreError::validation("too many metadata entries"));
        }
        for (key, value) in &self.metadata {
            if key.is_empty() || key.len() > 96 {
                return Err(CoreError::validation(
                    "metadata key length must be 1..=96",
                ));
            }
            if value.len() > 4096 {
                return Err(CoreError::validation("metadata value is too long"));
            }
        }
        Ok(())
    }

    pub fn has_agents(&self) -> bool {
        self.extensions
            .iter()
            .any(|e| e.kind == ExtensionKind::AgentVm)
    }

    pub fn check_material(&self, material: u32) -> CoreResult<()> {
        if self.materials.iter().any(|m| m.id == material) {
            Ok(())
        } else {
            Err(CoreError::validation(format!(
                "material id {material} is not declared in the manifest"
            )))
        }
    }

    /// Canonical encoding for the manifest hash. Packaging details such as the
    /// initial-state filename are excluded; the initial-state digest is
    /// included.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(2048);
        out.extend_from_slice(b"UEMANIFEST");
        push_u32(&mut out, self.schema_version);
        push_str(&mut out, &self.name);
        push_str(&mut out, &self.description);
        push_str(&mut out, &self.author);
        push_u64(&mut out, self.seed);
        push_u64(&mut out, self.created_at_ms);
        let ruleset_bytes = self.ruleset.canonical_bytes();
        push_u32(&mut out, ruleset_bytes.len() as u32);
        out.extend_from_slice(&ruleset_bytes);

        push_u32(&mut out, self.initial_state.entity_count as u32);
        out.extend_from_slice(&self.initial_state.hash.0);

        let mut materials: Vec<&Material> = self.materials.iter().collect();
        materials.sort_by_key(|m| m.id);
        push_u32(&mut out, materials.len() as u32);
        for material in materials {
            push_u32(&mut out, material.id);
            push_str(&mut out, &material.name);
            push_str(&mut out, &material.description);
            push_str(&mut out, &material.color);
            push_f64(&mut out, material.density);
            push_f64(&mut out, material.default_radius);
            push_f64(&mut out, material.default_charge);
            push_f64(&mut out, material.restitution);
        }

        push_limits(&mut out, &self.limits);

        let mut extensions: Vec<&Extension> = self.extensions.iter().collect();
        extensions.sort_by_key(|e| e.kind);
        push_u32(&mut out, extensions.len() as u32);
        for extension in extensions {
            push_u32(&mut out, match extension.kind {
                ExtensionKind::AgentVm => 1,
                ExtensionKind::Query => 2,
            });
            push_u32(&mut out, extension.version);
            let mut caps: Vec<&String> = extension.capabilities.iter().collect();
            caps.sort();
            push_u32(&mut out, caps.len() as u32);
            for cap in caps {
                push_str(&mut out, cap);
            }
        }

        let mut tags: Vec<&String> = self.tags.iter().collect();
        tags.sort();
        push_u32(&mut out, tags.len() as u32);
        for tag in tags {
            push_str(&mut out, tag);
        }

        push_u32(&mut out, self.metadata.len() as u32);
        for (key, value) in &self.metadata {
            push_str(&mut out, key);
            push_str(&mut out, value);
        }
        out
    }

    pub fn hash(&self) -> Hash {
        hash_parts(b"UE-MANIFEST-v1", &[&self.canonical_bytes()])
    }

    pub fn ruleset_hash(&self) -> Hash {
        self.ruleset.hash()
    }
}

fn push_limits(out: &mut Vec<u8>, limits: &Limits) {
    push_u64(out, limits.max_entities);
    push_u32(out, limits.max_event_entities);
    push_u64(out, limits.max_steps_per_event);
    push_u32(out, limits.max_events_per_second);
    push_u64(out, limits.max_history_events);
    push_u32(out, limits.max_annotation_bytes);
    push_u32(out, limits.max_agents);
    push_u64(out, limits.agent_instruction_budget);
    push_u64(out, limits.agent_memory_bytes);
    push_u64(out, limits.agent_output_bytes);
    push_u64(out, limits.snapshot_every_steps);
    push_u32(out, limits.keep_snapshots);
    push_u32(out, limits.max_query_results);
    push_u64(out, limits.verification_max_entities);
}
