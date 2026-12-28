//! Asset-driven Starbound `.spawntypes` catalogue.
//!
//! This module compiles the data required by Vanilla's `Spawner` without
//! embedding a closed creature list in Flux. v0.25 uses it for deterministic
//! initial planet population; the same definitions are retained for the later
//! live cell-spawner and respawn budget implementation.

use crate::{
    assets::{star_json::StarJsonExt, AssetDatabase},
    worldgen::random::{self, StaticPart},
};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::{json, Value as JsonValue};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SpawnArea {
    Surface,
    Ceiling,
    Air,
    Liquid,
    Solid,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnTypeDefinition {
    pub name: Arc<str>,
    pub source_path: Arc<str>,
    pub monster_pool: Arc<[(f64, String)]>,
    pub monster_parameters: Arc<JsonValue>,
    pub group_size: [i32; 2],
    pub spawn_chance: f32,
    pub day_level_adjustment: [f32;2],
    pub night_level_adjustment: [f32;2],
    pub areas: Arc<[SpawnArea]>,
    pub region: Arc<str>,
    pub time: Arc<str>,
    pub seed_mix: u64,
}

impl SpawnTypeDefinition {
    pub fn supports_surface(&self) -> bool {
        self.areas.iter().any(|area| *area == SpawnArea::Surface)
    }

    pub fn select_monster(&self, seed: u64) -> Option<&str> {
        if self.monster_pool.is_empty() {
            return None;
        }
        let total = self.monster_pool.iter().map(|entry| entry.0).sum::<f64>();
        if total <= 0.0 {
            return None;
        }
        let sample = random::static_f64(&[StaticPart::U64(seed)]);
        let mut accumulated = 0.0;
        for (weight, name) in self.monster_pool.iter() {
            accumulated += *weight / total;
            if sample <= accumulated {
                return Some(name.as_str());
            }
        }
        self.monster_pool.last().map(|entry| entry.1.as_str())
    }

    pub fn deterministic_group_size(&self, seed: u64) -> i32 {
        random::static_i32_range(
            self.group_size[0],
            self.group_size[1],
            &[StaticPart::U64(seed), StaticPart::Str("GroupSize")],
        )
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnTypeDatabaseReport {
    pub spawn_types: usize,
    pub rejected_spawn_types: usize,
}

#[derive(Clone, Default)]
pub struct SpawnTypeDatabase {
    definitions: Arc<BTreeMap<String, SpawnTypeDefinition>>,
    report: SpawnTypeDatabaseReport,
}

impl SpawnTypeDatabase {
    pub fn compile(assets: &AssetDatabase) -> Result<Self> {
        let mut definitions = BTreeMap::new();
        let mut report = SpawnTypeDatabaseReport::default();
        let mut implicit_seed_mix = 0u64;
        for path in assets.scan_suffix(".spawntypes") {
            let value = match assets.read_json(&path) {
                Ok(value) => value,
                Err(error) => {
                    report.rejected_spawn_types = report.rejected_spawn_types.saturating_add(1);
                    tracing::warn!(asset = %path, error = %format!("{error:#}"), "spawn-type asset rejected");
                    continue;
                }
            };
            let entries = match value.as_array() {
                Some(entries) => entries,
                None => {
                    report.rejected_spawn_types = report.rejected_spawn_types.saturating_add(1);
                    tracing::warn!(asset = %path, "spawn-type asset rejected because it is not an array");
                    continue;
                }
            };
            for (index, entry) in entries.iter().enumerate() {
                if entry.get("seedMix").is_none() {
                    implicit_seed_mix = implicit_seed_mix.wrapping_add(1);
                }
                match compile_spawn_type(
                    entry,
                    &path,
                    index,
                    if entry.get("seedMix").is_none() { implicit_seed_mix } else { 0 },
                ) {
                    Ok(definition) => {
                        let key = definition.name.to_ascii_lowercase();
                        if let Some(previous) = definitions.insert(key, definition) {
                            bail!(
                                "spawn type '{}' is defined by both '{}' and '{}'",
                                previous.name,
                                previous.source_path,
                                path
                            );
                        }
                    }
                    Err(error) => {
                        report.rejected_spawn_types = report.rejected_spawn_types.saturating_add(1);
                        tracing::warn!(asset = %path, entry = index, error = %format!("{error:#}"), "spawn-type definition rejected");
                    }
                }
            }
        }
        report.spawn_types = definitions.len();
        Ok(Self { definitions: Arc::new(definitions), report })
    }

    pub fn report(&self) -> SpawnTypeDatabaseReport { self.report }

    pub fn get(&self, name: &str) -> Option<&SpawnTypeDefinition> {
        self.definitions.get(name.trim().to_ascii_lowercase().as_str())
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.definitions.values().map(|value| value.name.as_ref())
    }
}

fn compile_spawn_type(
    value: &JsonValue,
    path: &str,
    index: usize,
    implicit_seed_mix: u64,
) -> Result<SpawnTypeDefinition> {
    let object = value
        .as_object()
        .with_context(|| format!("{path}[{index}] must be an object"))?;
    let name = object
        .get("name")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .with_context(|| format!("{path}[{index}].name must be a non-empty string"))?;
    let monster_type = object
        .get("monsterType")
        .with_context(|| format!("{path}[{index}].monsterType is required"))?;
    let monster_pool = if let Some(name) = monster_type.as_str() {
        vec![(1.0, name.to_owned())]
    } else {
        weighted_string_pool(monster_type, &format!("{path}[{index}].monsterType"))?
    };
    if monster_pool.is_empty() {
        bail!("{path}[{index}].monsterType contains no positive-weight monster");
    }
    let group_size = match object.get("groupSize") {
        Some(value) => json_i32_pair(value, &format!("{path}[{index}].groupSize"))?,
        None => [1, 1],
    };
    // SpawnTypeDatabase reads groupSize unchecked; a 0 member group is a
    // valid "spawn nothing" entry.
    if group_size[0] < 0 || group_size[1] < group_size[0] {
        bail!("{path}[{index}].groupSize must be a non-negative ordered range");
    }
    let spawn_chance = object
        .get("spawnChance")
        .context("spawnChance is required")?
        .star_f32()?;
    // Vanilla: getFloat("spawnChance"), unchecked (above 1 always spawns).
    if !spawn_chance.is_finite() {
        bail!("{path}[{index}].spawnChance must be finite");
    }
    let spawn_parameters = object.get("spawnParameters");
    let areas = parse_areas(spawn_parameters)?;
    let region = spawn_parameters
        .and_then(|value| value.get("region"))
        .and_then(JsonValue::as_str)
        .unwrap_or("all")
        .to_ascii_lowercase();
    let time = spawn_parameters
        .and_then(|value| value.get("time"))
        .and_then(JsonValue::as_str)
        .unwrap_or("all")
        .to_ascii_lowercase();
    let seed_mix = object
        .get("seedMix")
        .map(JsonValue::star_u64)
        .transpose()?
        .unwrap_or(implicit_seed_mix);
    let adjustment = |key: &str| -> Result<[f32;2]> {
        let Some(value) = object.get(key) else { return Ok([0.0,0.0]); };
        let values = value.as_array().with_context(|| format!("{path}.{key} must be a pair"))?;
        if values.len()!=2 { bail!("{path}.{key} must be a pair"); }
        let pair=[values[0].star_f32()?,values[1].star_f32()?];
        if !pair[0].is_finite() || !pair[1].is_finite() || pair[1]<pair[0] { bail!("{path}.{key} must be a finite ordered range"); }
        Ok(pair)
    };
    Ok(SpawnTypeDefinition {
        name: Arc::from(name),
        source_path: Arc::from(path),
        monster_pool: monster_pool.into(),
        monster_parameters: Arc::new(
            object
                .get("monsterParameters")
                .cloned()
                .unwrap_or_else(|| json!({})),
        ),
        group_size,
        spawn_chance,
        day_level_adjustment: adjustment("dayLevelAdjustment")?,
        night_level_adjustment: adjustment("nightLevelAdjustment")?,
        areas: areas.into(),
        region: Arc::from(region),
        time: Arc::from(time),
        seed_mix,
    })
}

fn parse_areas(config: Option<&JsonValue>) -> Result<Vec<SpawnArea>> {
    let Some(config) = config else {
        return Ok(vec![
            SpawnArea::Surface,
            SpawnArea::Ceiling,
            SpawnArea::Air,
            SpawnArea::Liquid,
            SpawnArea::Solid,
        ]);
    };
    if config.is_null() {
        return Ok(vec![
            SpawnArea::Surface,
            SpawnArea::Ceiling,
            SpawnArea::Air,
            SpawnArea::Liquid,
            SpawnArea::Solid,
        ]);
    }
    let object = config.as_object().context("spawnParameters must be an object or null")?;
    if object.get("area").and_then(JsonValue::as_str) == Some("all") {
        return Ok(vec![
            SpawnArea::Surface,
            SpawnArea::Ceiling,
            SpawnArea::Air,
            SpawnArea::Liquid,
            SpawnArea::Solid,
        ]);
    }
    let names = if let Some(area) = object.get("area").and_then(JsonValue::as_str) {
        vec![area.to_owned()]
    } else {
        object
            .get("areas")
            .and_then(JsonValue::as_array)
            .map(|values| {
                values
                    .iter()
                    .map(|value| value.as_str().context("spawnParameters.areas entry must be a string").map(str::to_owned))
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?
            .unwrap_or_default()
    };
    let mut areas = Vec::new();
    for name in names {
        areas.push(match name.to_ascii_lowercase().as_str() {
            "surface" => SpawnArea::Surface,
            "ceiling" => SpawnArea::Ceiling,
            "air" => SpawnArea::Air,
            "liquid" => SpawnArea::Liquid,
            "solid" => SpawnArea::Solid,
            "all" => {
                areas.extend([
                    SpawnArea::Surface,
                    SpawnArea::Ceiling,
                    SpawnArea::Air,
                    SpawnArea::Liquid,
                    SpawnArea::Solid,
                ]);
                continue;
            }
            other => bail!("unknown spawn area '{other}'"),
        });
    }
    Ok(areas)
}

fn weighted_string_pool(value: &JsonValue, path: &str) -> Result<Vec<(f64, String)>> {
    let values = value.as_array().with_context(|| format!("{path} must be an array"))?;
    let mut output = Vec::new();
    for (index, entry) in values.iter().enumerate() {
        let (weight, item) = if let Some(pair) = entry.as_array() {
            if pair.len() < 2 {
                bail!("{path}[{index}] must contain weight and item");
            }
            (pair[0].star_f64()?, pair[1].as_str())
        } else {
            let object = entry.as_object().with_context(|| format!("{path}[{index}] must be an array or object"))?;
            (
                object.get("weight").context("weighted entry is missing weight")?.star_f64()?,
                object.get("item").and_then(JsonValue::as_str),
            )
        };
        if weight <= 0.0 {
            continue;
        }
        output.push((
            weight,
            item.with_context(|| format!("{path}[{index}].item must be a string"))?.to_owned(),
        ));
    }
    Ok(output)
}

fn json_i32_pair(value: &JsonValue, path: &str) -> Result<[i32; 2]> {
    let values = value.as_array().with_context(|| format!("{path} must be [min, max]"))?;
    if values.len() != 2 {
        bail!("{path} must contain exactly two integers");
    }
    Ok([values[0].star_i32()?, values[1].star_i32()?])
}
