//! Vanilla-compatible treasure pools and treasure-chest set compilation.

use crate::{
    assets::AssetDatabase,
    item::{ItemBag, ItemDatabase, ItemStack},
    root::ItemDescriptor,
    worldgen::random::{process_u64, static_f32, static_f64, static_i32_range, static_u64, StaticPart},
};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value as JsonValue;
use std::{collections::{BTreeMap, BTreeSet}, sync::Arc};

#[derive(Debug, Clone)]
enum TreasureEntry {
    Pool(Arc<str>),
    Item(ItemDescriptor),
}

#[derive(Debug, Clone)]
struct WeightedEntry<T> {
    weight: f64,
    value: T,
}

#[derive(Debug, Clone)]
struct ItemPool {
    fill: Arc<[TreasureEntry]>,
    pool: Arc<[WeightedEntry<TreasureEntry>]>,
    pool_rounds: Arc<[WeightedEntry<i32>]>,
    level_variance: [f32; 2],
    allow_duplication: bool,
}

#[derive(Debug, Clone)]
struct ParametricPool {
    entries: Arc<[(f32, ItemPool)]>,
}

impl ParametricPool {
    fn get(&self, level: f32) -> Result<&ItemPool> {
        if self.entries.is_empty() { bail!("get called on empty TreasurePool"); }
        // Star ParametricTable::get uses lower_bound and then the point to its
        // left, including the slightly surprising exact-boundary behaviour.
        let lower = self.entries.partition_point(|(start, _)| *start < level);
        let index = if lower == 0 { 0 } else { lower - 1 };
        Ok(&self.entries[index].1)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreasureChestDefinition {
    pub containers: Arc<[Arc<str>]>,
    pub treasure_pool: Arc<str>,
    pub minimum_level: f32,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreasureDatabaseReport {
    pub pool_files: usize,
    pub chest_files: usize,
    pub pools: usize,
    pub chest_sets: usize,
}

#[derive(Clone)]
pub struct TreasureDatabase {
    item_database: Arc<ItemDatabase>,
    pools: Arc<BTreeMap<Arc<str>, ParametricPool>>,
    chest_sets: Arc<BTreeMap<Arc<str>, Arc<[TreasureChestDefinition]>>>,
    report: TreasureDatabaseReport,
}

impl TreasureDatabase {
    pub fn compile(assets: &AssetDatabase, item_database: Arc<ItemDatabase>) -> Result<Self> {
        let pool_files = assets.scan_suffix(".treasurepools");
        let chest_files = assets.scan_suffix(".treasurechests");
        let mut pools = BTreeMap::<Arc<str>, ParametricPool>::new();
        for path in &pool_files {
            let value = assets.read_json(path).with_context(|| format!("load treasure pools {path}"))?;
            let object = value.as_object().with_context(|| format!("{path} must contain an object"))?;
            for (name, definition) in object {
                if pools.contains_key(name.as_str()) {
                    bail!("Duplicate TreasurePool config '{name}' from file '{path}'");
                }
                let array = definition.as_array().with_context(|| format!("TreasurePool '{name}' must be an array"))?;
                let mut entries = Vec::with_capacity(array.len());
                        for (index, entry) in array.iter().enumerate() {
                    let pair = entry.as_array().with_context(|| format!("{path}.{name}[{index}] must be an array"))?;
                    if pair.len() != 2 { bail!("Wrong size for TreasurePool entry, list must be 2"); }
                    let start_level = parse_f32(&pair[0], &format!("{path}.{name}[{index}][0]"))?;
                    if entries.iter().any(|(existing, _)| *existing == start_level) {
                        bail!("duplicate start level {start_level} in TreasurePool '{name}'");
                    }
                    let config = pair[1].as_object().with_context(|| format!("{path}.{name}[{index}][1] must be an object"))?;
                    let fill = parse_entries(config.get("fill"), false, &format!("{path}.{name}[{index}].fill"))?;
                    let pool = parse_weighted_entries(config.get("pool"), &format!("{path}.{name}[{index}].pool"))?;
                    let pool_rounds = parse_pool_rounds(config.get("poolRounds"), &format!("{path}.{name}[{index}].poolRounds"))?;
                    let level_variance = parse_vec2(config.get("levelVariance"), [0.0, 0.0], &format!("{path}.{name}[{index}].levelVariance"))?;
                    let allow_duplication = match config.get("allowDuplication") {
                        // Json::getBool(key, default): null counts as absent.
                        None | Some(JsonValue::Null) => true,
                        Some(JsonValue::Bool(value)) => *value,
                        Some(_) => bail!("{path}.{name}[{index}].allowDuplication must be boolean"),
                    };
                    entries.push((start_level, ItemPool {
                        fill: fill.into(), pool: pool.into(), pool_rounds: pool_rounds.into(),
                        level_variance, allow_duplication,
                    }));
                }
                entries.sort_by(|left, right| left.0.total_cmp(&right.0));
                pools.insert(Arc::from(name.as_str()), ParametricPool { entries: entries.into() });
            }
        }

        let mut chest_sets = BTreeMap::<Arc<str>, Arc<[TreasureChestDefinition]>>::new();
        for path in &chest_files {
            let value = assets.read_json(path).with_context(|| format!("load treasure chests {path}"))?;
            let object = value.as_object().with_context(|| format!("{path} must contain an object"))?;
            for (name, definition) in object {
                if chest_sets.contains_key(name.as_str()) {
                    bail!("Duplicate TreasureChestSet config '{name}' from file '{path}'");
                }
                let array = definition.as_array().with_context(|| format!("TreasureChestSet '{name}' must be an array"))?;
                let mut entries = Vec::with_capacity(array.len());
                for (index, entry) in array.iter().enumerate() {
                    let object = entry.as_object().with_context(|| format!("{path}.{name}[{index}] must be an object"))?;
                    let containers = object.get("containers").and_then(JsonValue::as_array)
                        .with_context(|| format!("{path}.{name}[{index}].containers must be an array"))?
                        .iter().enumerate().map(|(container_index, value)| {
                            value.as_str().map(Arc::<str>::from).with_context(|| format!("{path}.{name}[{index}].containers[{container_index}] must be a string"))
                        }).collect::<Result<Vec<_>>>()?;
                    if containers.is_empty() { tracing::warn!("{path}.{name}[{index}].containers is empty: this chest never appears"); }
                    let treasure_pool = object.get("treasurePool").and_then(JsonValue::as_str)
                        .with_context(|| format!("{path}.{name}[{index}].treasurePool must be a string"))?;
                    if !pools.contains_key(treasure_pool) {
                        bail!("No such TreasurePool '{treasure_pool}' for TreasureChestSet named '{name}' in file '{path}'");
                    }
                    let minimum_level = object.get("minimumLevel")
                        .map(|value| parse_f32(value, &format!("{path}.{name}[{index}].minimumLevel")))
                        .transpose()?.unwrap_or(0.0);
                    entries.push(TreasureChestDefinition {
                        containers: containers.into(), treasure_pool: Arc::from(treasure_pool), minimum_level,
                    });
                }
                chest_sets.insert(Arc::from(name.as_str()), entries.into());
            }
        }
        let report = TreasureDatabaseReport {
            pool_files: pool_files.len(), chest_files: chest_files.len(),
            pools: pools.len(), chest_sets: chest_sets.len(),
        };
        Ok(Self { item_database, pools: Arc::new(pools), chest_sets: Arc::new(chest_sets), report })
    }

    pub fn report(&self) -> TreasureDatabaseReport { self.report.clone() }
    pub fn pool_names(&self) -> impl Iterator<Item = &str> { self.pools.keys().map(AsRef::as_ref) }
    pub fn chest_set_names(&self) -> impl Iterator<Item = &str> { self.chest_sets.keys().map(AsRef::as_ref) }
    pub fn is_treasure_pool(&self, name: &str) -> bool { self.pools.contains_key(name) }
    pub fn is_treasure_chest_set(&self, name: &str) -> bool { self.chest_sets.contains_key(name) }

    /// Vanilla `TreasureDatabase::createTreasure(pool, level)` consumes one
    /// process-global random u64 and delegates to the seeded overload.
    pub fn create_treasure_random(&self, pool: &str, level: f32) -> Result<Vec<ItemStack>> {
        self.create_treasure(pool, level, process_u64())
    }

    pub fn create_treasure(&self, pool: &str, level: f32, seed: u64) -> Result<Vec<ItemStack>> {
        self.create_treasure_inner(pool, level, seed, BTreeSet::new())
    }

    fn create_treasure_inner(&self, pool: &str, level: f32, seed: u64, mut visited: BTreeSet<String>) -> Result<Vec<ItemStack>> {
        let parametric = self.pools.get(pool).with_context(|| format!("Unknown treasure pool '{pool}'"))?;
        if !visited.insert(pool.to_owned()) {
            bail!("Loop detected in treasure pool generation - set already contains '{pool}'");
        }
        let item_pool = parametric.get(level)?;
        let mut treasure = Vec::<ItemStack>::new();
        let mut previous = BTreeSet::<String>::new();
        let mut mix = 0i32;
        for entry in item_pool.fill.iter() {
            match entry {
                TreasureEntry::Pool(child) => {
                    mix += 1;
                    for item in self.create_treasure_inner(child, level, seed.wrapping_add(mix as u64), visited.clone())? {
                        append_unique(&mut treasure, &mut previous, item, item_pool.allow_duplication);
                    }
                }
                TreasureEntry::Item(descriptor) => {
                    mix += 1;
                    let item_level = level + item_pool.level_variance[0]
                        + static_f32(&[StaticPart::U64(seed), StaticPart::I32(mix), StaticPart::Str("FillLevelVariance")])
                            * (item_pool.level_variance[1] - item_pool.level_variance[0]);
                    mix += 1;
                    let item = self.item_database.create_with_context(descriptor, Some(item_level as f64), Some(seed.wrapping_add(mix as u64)))?;
                    append_unique(&mut treasure, &mut previous, item, item_pool.allow_duplication);
                }
            }
        }
        if !item_pool.pool.is_empty() {
            let rounds_seed = static_u64(&[StaticPart::U64(seed), StaticPart::Str("TreasurePoolRounds")]);
            let rounds = select_weighted(&item_pool.pool_rounds, rounds_seed).copied().unwrap_or(0).max(0);
            for index in 0..rounds {
                let selection_seed = static_u64(&[StaticPart::U64(seed), StaticPart::I32(index), StaticPart::Str("TreasureItem")]);
                let Some(entry) = select_weighted(&item_pool.pool, selection_seed) else { continue; };
                match entry {
                    TreasureEntry::Pool(child) => {
                        let recursion_seed = static_u64(&[StaticPart::U64(seed), StaticPart::I32(index), StaticPart::Str("TreasureSeedRecursion")]);
                        for item in self.create_treasure_inner(child, level, recursion_seed, visited.clone())? {
                            append_unique(&mut treasure, &mut previous, item, item_pool.allow_duplication);
                        }
                    }
                    TreasureEntry::Item(descriptor) => {
                        // Vanilla checks the selected descriptor before the item
                        // builder runs. Builder-generated parameter changes must
                        // not alter duplicate suppression for weighted pool rounds.
                        let key = descriptor_key(&descriptor.singular());
                        if item_pool.allow_duplication || previous.insert(key) {
                            let level_seed = static_u64(&[StaticPart::U64(seed), StaticPart::I32(index), StaticPart::Str("TreasureLevelSeedMixer")]);
                            let item_level = level + item_pool.level_variance[0]
                                + static_f32(&[StaticPart::U64(level_seed), StaticPart::Str("PoolLevelVariance")])
                                    * (item_pool.level_variance[1] - item_pool.level_variance[0]);
                            mix += 1;
                            let item = self.item_database.create_with_context(
                                descriptor,
                                Some(item_level as f64),
                                Some(seed.wrapping_add(mix as u64)),
                            )?;
                            treasure.push(item);
                        }
                    }
                }
            }
        }
        Ok(treasure)
    }

    pub fn fill_with_treasure(&self, bag: &mut ItemBag, pool: &str, level: f32, seed: u64) -> Result<Vec<ItemStack>> {
        let mut overflow = Vec::new();
        for item in self.create_treasure(pool, level, seed)? {
            if let Some(item) = bag.add_items(item) { overflow.push(item); }
        }
        Ok(overflow)
    }

    pub fn select_treasure_chest(&self, set: &str, level: f32, seed: u64) -> Result<Option<(String, String)>> {
        let entries = self.chest_sets.get(set).with_context(|| format!("Unknown treasure chest set '{set}'"))?;
        let eligible = entries.iter().filter(|entry| level >= entry.minimum_level).collect::<Vec<_>>();
        if eligible.is_empty() { return Ok(None); }
        let chest_index = static_i32_range(
            0,
            i32::try_from(eligible.len() - 1).context("treasure chest candidate count exceeds i32")?,
            &[StaticPart::U64(seed), StaticPart::Str("TreasureChest")],
        );
        let chest = eligible.get(chest_index as usize)
            .context("Vanilla staticRandomFrom selected a treasure chest index outside the candidate set")?;
        // Vanilla only fails when it picks such a chest, not at startup.
        if chest.containers.is_empty() { return Ok(None); }
        let container_index = static_i32_range(
            0,
            i32::try_from(chest.containers.len() - 1).context("treasure chest container count exceeds i32")?,
            &[StaticPart::U64(seed), StaticPart::Str("ContainerName")],
        );
        let container = chest.containers.get(container_index as usize)
            .context("Vanilla staticRandomFrom selected a container index outside the chest definition")?;
        Ok(Some((container.to_string(), chest.treasure_pool.to_string())))
    }
}

fn descriptor_key(descriptor: &ItemDescriptor) -> String {
    serde_json::to_string(&descriptor.to_json()).expect("item descriptor serializes")
}

fn append_unique(output: &mut Vec<ItemStack>, previous: &mut BTreeSet<String>, item: ItemStack, allow_duplication: bool) {
    let key = descriptor_key(&item.descriptor().singular());
    if allow_duplication || previous.insert(key) { output.push(item); }
}

fn select_weighted<T>(entries: &[WeightedEntry<T>], seed: u64) -> Option<&T> {
    if entries.is_empty() { return None; }
    let total = entries.iter().map(|entry| entry.weight).sum::<f64>();
    if total <= 0.0 { return None; }
    let target = static_f64(&[StaticPart::U64(seed)]);
    let mut accumulated = 0.0;
    for entry in entries {
        accumulated += entry.weight / total;
        if target <= accumulated { return Some(&entry.value); }
    }
    entries.last().map(|entry| &entry.value)
}

fn parse_entries(value: Option<&JsonValue>, required: bool, context: &str) -> Result<Vec<TreasureEntry>> {
    let Some(value) = value else {
        if required { bail!("{context} is required"); }
        return Ok(Vec::new());
    };
    value.as_array().with_context(|| format!("{context} must be an array"))?.iter().enumerate()
        .map(|(index, value)| parse_entry(value, &format!("{context}[{index}]"))).collect()
}

fn parse_weighted_entries(value: Option<&JsonValue>, context: &str) -> Result<Vec<WeightedEntry<TreasureEntry>>> {
    let Some(value) = value else { return Ok(Vec::new()); };
    let mut output = Vec::new();
    for (index, value) in value.as_array().with_context(|| format!("{context} must be an array"))?.iter().enumerate() {
        let object = value.as_object().with_context(|| format!("{context}[{index}] must be an object"))?;
        let weight = object.get("weight").and_then(JsonValue::as_f64)
            .with_context(|| format!("TreasurePool entry '{value}' did not specify a weight"))?;
        if !weight.is_finite() { bail!("{context}[{index}].weight must be finite"); }
        if weight <= 0.0 { continue; }
        output.push(WeightedEntry { weight, value: parse_entry(value, &format!("{context}[{index}]"))? });
    }
    Ok(output)
}

fn parse_entry(value: &JsonValue, context: &str) -> Result<TreasureEntry> {
    let object = value.as_object().with_context(|| format!("{context} must be an object"))?;
    if let Some(pool) = object.get("pool") {
        return pool.as_str().map(|value| TreasureEntry::Pool(Arc::from(value)))
            .with_context(|| format!("{context}.pool must be a string"));
    }
    if let Some(item) = object.get("item") {
        return ItemDescriptor::parse(item).map(TreasureEntry::Item)
            .with_context(|| format!("parse {context}.item"));
    }
    bail!("TreasurePool entry '{value}' did not specify a valid 'item' or 'pool'")
}

fn parse_pool_rounds(value: Option<&JsonValue>, context: &str) -> Result<Vec<WeightedEntry<i32>>> {
    let default_value = JsonValue::Number(1.into());
    let value = value.unwrap_or(&default_value);
    if let Some(number) = value.as_f64() {
        if !number.is_finite() || number < i32::MIN as f64 || number > i32::MAX as f64 {
            bail!("{context} must fit i32");
        }
        return Ok(vec![WeightedEntry { weight: 1.0, value: number as i32 }]);
    }
    let array = value.as_array().with_context(|| format!("{context} must be numeric or an array"))?;
    let mut output = Vec::new();
    for (index, pair) in array.iter().enumerate() {
        let pair = pair.as_array().with_context(|| format!("{context}[{index}] must be an array"))?;
        if pair.len() != 2 { bail!("{context}[{index}] must have weight and rounds"); }
        let weight = pair[0].as_f64().with_context(|| format!("{context}[{index}][0] must be numeric"))?;
        let rounds = pair[1].as_i64().or_else(|| pair[1].as_f64().map(|value| value as i64))
            .with_context(|| format!("{context}[{index}][1] must be numeric"))?;
        if weight > 0.0 { output.push(WeightedEntry { weight, value: i32::try_from(rounds).context("pool rounds do not fit i32")? }); }
    }
    Ok(output)
}

fn parse_vec2(value: Option<&JsonValue>, default: [f32; 2], context: &str) -> Result<[f32; 2]> {
    let Some(value) = value else { return Ok(default); };
    let values = value.as_array().with_context(|| format!("{context} must be an array"))?;
    if values.len() != 2 { bail!("{context} must contain exactly two numbers"); }
    Ok([parse_f32(&values[0], context)?, parse_f32(&values[1], context)?])
}

fn parse_f32(value: &JsonValue, context: &str) -> Result<f32> {
    let value = value.as_f64().with_context(|| format!("{context} must be numeric"))?;
    if !value.is_finite() || value < f32::MIN as f64 || value > f32::MAX as f64 { bail!("{context} must fit finite f32"); }
    Ok(value as f32)
}
