//! Asset-driven Farmable crop placement inspector.
//!
//! This is deliberately diagnostic-only. It never adds a crop, changes a
//! weight, retries a placement, or special-cases Vanilla names such as wheat or
//! cotton. It traces ObjectPool -> ObjectDatabase semantics and reports where
//! `objectType = farmable` candidates disappear.

use crate::{
    root::RustRoot,
    worldgen::{
        biome_placement::BiomeItemDistribution,
        PlantDistributionManifest,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FarmableCropPlacingInspection {
    pub world: String,
    pub primary_biome: String,
    pub raw_reachable_farmables: usize,
    pub compiled_reachable_farmables: usize,
    pub selected_farmable_candidates: usize,
    pub placed_farmables: usize,
    pub rejected_farmables: usize,
    pub farmables: Vec<FarmableCropEntry>,
    #[serde(default)]
    pub resolution_errors: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FarmableCropEntry {
    pub object_name: String,
    pub raw_pool_occurrences: usize,
    pub compiled_pool_occurrences: usize,
    pub selected: usize,
    pub placed: usize,
    pub rejected: usize,
    #[serde(default)]
    pub rejection_reasons: BTreeMap<String, usize>,
    #[serde(default)]
    pub rejection_samples: Vec<String>,
    pub surface: bool,
    pub underground: bool,
    pub biome_names: Vec<String>,
    pub growth_stage_count: usize,
    pub parameter_samples: Vec<JsonValue>,
}

#[derive(Default)]
struct EntryBuilder {
    value: FarmableCropEntry,
    biomes: BTreeSet<String>,
}

impl FarmableCropPlacingInspection {
    pub(crate) fn build(
        root: &RustRoot,
        world: &str,
        primary_biome: &str,
        threat_level: f32,
        manifests: &[PlantDistributionManifest],
        distributions: &[BiomeItemDistribution],
    ) -> Self {
        let mut rows = BTreeMap::<String, EntryBuilder>::new();
        let mut errors = Vec::new();

        // First inspect every source objectSet in the resolved biome placeable
        // configuration. This answers "could the patched assets ever select a
        // Farmable here?" independently of this seed's variant construction.
        for (distribution_index, manifest) in manifests.iter().enumerate() {
            let Some(config) = manifest.config.as_object() else { continue; };
            if !config.get("type").and_then(JsonValue::as_str)
                .is_some_and(|value| value.eq_ignore_ascii_case("object"))
            {
                continue;
            }
            let Some(object_sets) = config.get("objectSets").and_then(JsonValue::as_array) else { continue; };
            for (set_index, object_set) in object_sets.iter().enumerate() {
                let Some(object_set) = object_set.as_object() else { continue; };
                let parameters = object_set.get("parameters").cloned()
                    .unwrap_or_else(|| JsonValue::Object(Default::default()));
                let Some(pool) = object_set.get("pool").and_then(JsonValue::as_array) else { continue; };
                for pair in pool {
                    let Some(pair) = pair.as_array() else { continue; };
                    if pair.len() != 2 { continue; }
                    let Some(weight) = pair[0].as_f64() else { continue; };
                    if weight <= 0.0 { continue; }
                    let Some(object_name) = pair[1].as_str() else { continue; };
                    match resolve_farmable(root, object_name, &parameters, threat_level, manifest.seed) {
                        Ok(Some(stage_count)) => {
                            let row = rows.entry(object_name.to_ascii_lowercase()).or_default();
                            initialize_row(row, object_name, manifest, stage_count, &parameters);
                            row.value.raw_pool_occurrences = row.value.raw_pool_occurrences.saturating_add(1);
                        }
                        Ok(None) => {}
                        Err(error) => errors.push(format!(
                            "raw distribution {distribution_index} objectSet {set_index} object '{object_name}': {error}"
                        )),
                    }
                }
            }
        }

        // Then inspect the exact ObjectPools produced by the direct
        // BiomeItemDistribution constructor for this world's seeds. This
        // exposes a second failure boundary: raw assets may contain crops while
        // the constructed variants for this planet contain none.
        for (index, distribution) in distributions.iter().enumerate() {
            let Some(manifest) = manifests.get(index) else { continue; };
            for entry in distribution.object_pool_entries() {
                match resolve_farmable(
                    root,
                    entry.object_name.as_ref(),
                    &entry.parameters,
                    threat_level,
                    manifest.seed,
                ) {
                    Ok(Some(stage_count)) => {
                        let row = rows.entry(entry.object_name.as_ref().to_ascii_lowercase()).or_default();
                        initialize_row(row, entry.object_name.as_ref(), manifest, stage_count, &entry.parameters);
                        row.value.compiled_pool_occurrences = row.value.compiled_pool_occurrences.saturating_add(1);
                    }
                    Ok(None) => {}
                    Err(error) => errors.push(format!(
                        "compiled distribution {index} object '{}': {error}", entry.object_name
                    )),
                }
            }
        }

        let mut farmables = rows.into_values().map(|mut builder| {
            builder.value.biome_names = builder.biomes.into_iter().collect();
            builder.value
        }).collect::<Vec<_>>();
        farmables.sort_by_key(|entry| entry.object_name.to_ascii_lowercase());
        let raw_reachable_farmables = farmables.iter().map(|entry| entry.raw_pool_occurrences).sum();
        let compiled_reachable_farmables = farmables.iter().map(|entry| entry.compiled_pool_occurrences).sum();

        Self {
            world: world.to_owned(),
            primary_biome: primary_biome.to_owned(),
            raw_reachable_farmables,
            compiled_reachable_farmables,
            selected_farmable_candidates: 0,
            placed_farmables: 0,
            rejected_farmables: 0,
            farmables,
            resolution_errors: errors,
        }
    }

    pub(crate) fn record_rejection(
        &mut self,
        object_name: &str,
        reason: &str,
        sample: Option<String>,
    ) {
        let Some(row) = self.farmables.iter_mut()
            .find(|entry| entry.object_name.eq_ignore_ascii_case(object_name))
        else { return; };
        *row.rejection_reasons.entry(reason.to_owned()).or_default() += 1;
        if let Some(sample) = sample {
            if row.rejection_samples.len() < 4 && !row.rejection_samples.contains(&sample) {
                row.rejection_samples.push(sample);
            }
        }
    }

    pub(crate) fn finish_counts(
        &mut self,
        selected: &BTreeMap<String, usize>,
        placed: &BTreeMap<String, usize>,
        rejected: &BTreeMap<String, usize>,
    ) {
        for row in &mut self.farmables {
            row.selected = lookup_count(selected, &row.object_name);
            row.placed = lookup_count(placed, &row.object_name);
            row.rejected = lookup_count(rejected, &row.object_name);
        }
        self.selected_farmable_candidates = self.farmables.iter().map(|entry| entry.selected).sum();
        self.placed_farmables = self.farmables.iter().map(|entry| entry.placed).sum();
        self.rejected_farmables = self.farmables.iter().map(|entry| entry.rejected).sum();
    }

    pub fn concise_summary(&self) -> String {
        let active = self.farmables.iter().filter(|entry| {
            entry.raw_pool_occurrences > 0 || entry.compiled_pool_occurrences > 0 || entry.selected > 0
        }).map(|entry| {
            let reasons = if entry.rejection_reasons.is_empty() {
                String::new()
            } else {
                format!(" reasons={:?}", entry.rejection_reasons)
            };
            format!(
                "{} raw={} compiled={} selected={} placed={} rejected={}{}",
                entry.object_name,
                entry.raw_pool_occurrences,
                entry.compiled_pool_occurrences,
                entry.selected,
                entry.placed,
                entry.rejected,
                reasons,
            )
        }).collect::<Vec<_>>();
        if active.is_empty() {
            format!(
                "FarmableCropPlacing: no farmable ObjectPool entries reachable for world '{}' primary biome '{}'",
                self.world, self.primary_biome
            )
        } else {
            format!("FarmableCropPlacing: {}", active.join("; "))
        }
    }
}

fn initialize_row(
    row: &mut EntryBuilder,
    object_name: &str,
    manifest: &PlantDistributionManifest,
    stage_count: usize,
    parameters: &JsonValue,
) {
    if row.value.object_name.is_empty() { row.value.object_name = object_name.to_owned(); }
    row.value.surface |= !manifest.underground;
    row.value.underground |= manifest.underground;
    row.value.growth_stage_count = row.value.growth_stage_count.max(stage_count);
    row.biomes.insert(manifest.biome_name.clone());
    if row.value.parameter_samples.len() < 4
        && !row.value.parameter_samples.iter().any(|sample| sample == parameters)
    {
        row.value.parameter_samples.push(parameters.clone());
    }
}

fn resolve_farmable(
    root: &RustRoot,
    object_name: &str,
    parameters: &JsonValue,
    _threat_level: f32,
    _seed: u64,
) -> anyhow::Result<Option<usize>> {
    let resolved = root.object_database().resolve_config(object_name, parameters.clone())?;
    let object_type = resolved.config.get("objectType").and_then(JsonValue::as_str).unwrap_or("object");
    if !object_type.eq_ignore_ascii_case("farmable") { return Ok(None); }
    let stages = resolved.config.get("stages").and_then(JsonValue::as_array).map_or(0, Vec::len);
    Ok(Some(stages))
}

fn lookup_count(values: &BTreeMap<String, usize>, name: &str) -> usize {
    values.iter().find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(*value)).unwrap_or(0)
}
