//! Direct semantic port of Vanilla `BiomePlacement`.
//!
//! All natural world population families share this one distribution engine.
//! The terrestrial generator decides *where* a distribution is valid via the
//! `WorldTemplate::potentialBiomeItemsAt` / `validBiomeItems` rules; this module
//! only performs the asset-driven distribution and item selection.

use super::{
    perlin::{Perlin, PerlinType},
    random::{self, RandomSource, StaticPart},
};
use crate::{
    assets::{star_json::StarJsonExt, AssetDatabase},
    entity::{BiomePlacementMode, BiomePlantItem, PlantDatabase},
    game::TilePos,
};
use anyhow::{bail, Context, Result};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub(crate) struct ObjectPoolEntry {
    pub(crate) weight: f64,
    pub(crate) object_name: Arc<str>,
    pub(crate) parameters: JsonValue,
}

#[derive(Debug, Clone)]
pub(crate) struct ObjectPool {
    entries: Arc<[ObjectPoolEntry]>,
    total_weight: f64,
}

impl ObjectPool {
    fn new(entries: Vec<ObjectPoolEntry>) -> Self {
        let total_weight = entries.iter().map(|entry| entry.weight).sum();
        Self { entries: entries.into(), total_weight }
    }

    /// Direct `WeightedPool::select(seed)` semantics.
    pub(crate) fn select(&self, seed: u64) -> Option<&ObjectPoolEntry> {
        if self.entries.is_empty() || self.total_weight <= 0.0 {
            return None;
        }
        let target = random::static_f64(&[StaticPart::U64(seed)]);
        let mut accumulated = 0.0f64;
        for entry in self.entries.iter() {
            accumulated += entry.weight / self.total_weight;
            if target <= accumulated {
                return Some(entry);
            }
        }
        self.entries.last()
    }
}

#[derive(Debug, Clone)]
pub(crate) enum BiomeItem {
    Plant(BiomePlantItem),
    ObjectPool(ObjectPool),
    TreasureBoxSet(Arc<str>),
    MicroDungeonNames(Arc<[String]>),
}

#[derive(Debug, Clone)]
pub(crate) struct BiomeItemPlacement {
    pub(crate) item: BiomeItem,
    pub(crate) position: TilePos,
    pub(crate) priority: f32,
    /// Stable manifest/distribution identity. Vanilla stores distributions on
    /// each Biome; Flux keeps the index so generated Plant descriptors can
    /// reproduce their exact variant after restart.
    pub(crate) distribution_index: usize,
}

#[derive(Clone)]
enum DistributionKind {
    Random {
        block_probability: f32,
        block_seed: u64,
        items: Arc<[BiomeItem]>,
    },
    Periodic {
        density: Perlin,
        modulus_distortion: Perlin,
        modulus: i32,
        modulus_offset: i32,
        items: Arc<[(BiomeItem, Perlin)]>,
    },
}

#[derive(Clone)]
pub(crate) struct BiomeItemDistribution {
    pub(crate) mode: BiomePlacementMode,
    pub(crate) priority: f32,
    pub(crate) distribution_index: usize,
    kind: DistributionKind,
}

impl BiomeItemDistribution {
    pub(crate) fn compile(
        assets: &AssetDatabase,
        plants: &PlantDatabase,
        config: &JsonValue,
        seed: u64,
        biome_hue_shift: f32,
        distribution_index: usize,
    ) -> Result<Self> {
        let config = config
            .as_object()
            .context("biome item distribution must be an object")?;
        let mode = parse_mode(
            config
                .get("mode")
                .and_then(JsonValue::as_str)
                .unwrap_or("floor"),
        )?;
        let priority = config
            .get("priority")
            .map(JsonValue::star_f32)
            .transpose()?
            .unwrap_or(0.0);
        // Vanilla accepts negative variants and simply executes the loop zero
        // times. Keep that observable behavior.
        let variants = config
            .get("variants")
            .map(JsonValue::star_i32)
            .transpose()?
            .unwrap_or(1)
            .max(0) as usize;

        let mut rand = RandomSource::new(seed);
        let mut distribution_settings = config
            .get("distribution")
            .cloned()
            .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
        if let Some(path) = distribution_settings.as_str() {
            distribution_settings = assets
                .read_json(path)
                .with_context(|| format!("read biome distribution asset '{path}'"))?
                .as_ref()
                .clone();
        }
        let settings = distribution_settings
            .as_object()
            .context("biome distribution settings must be an object or asset path")?;
        let distribution_type = settings
            .get("type")
            .and_then(JsonValue::as_str)
            .context("biome distribution.type is required")?;

        let kind = if distribution_type.eq_ignore_ascii_case("random") {
            let block_probability = settings
                .get("blockProbability")
                .map(JsonValue::star_f32)
                .transpose()?
                .context("random biome distribution.blockProbability is required")?;
            // Vanilla consumes blockSeed before creating variants.
            let block_seed = rand.u64();
            let mut items = Vec::new();
            for _ in 0..variants {
                if let Some(item) = create_item(assets, plants, config, &mut rand, biome_hue_shift)? {
                    items.push(item);
                }
            }
            DistributionKind::Random {
                block_probability,
                block_seed,
                items: items.into(),
            }
        } else if distribution_type.eq_ignore_ascii_case("periodic") {
            let octaves = json_usize(settings.get("octaves"), 1, "distribution.octaves")?;
            let alpha = json_f32(settings.get("alpha"), 2.0, "distribution.alpha")?;
            let beta = json_f32(settings.get("beta"), 2.0, "distribution.beta")?;
            let modulus_variance = json_f32(
                settings.get("modulusVariance"),
                0.0,
                "distribution.modulusVariance",
            )?;
            let density_period = json_f32(
                settings.get("densityPeriod"),
                10.0,
                "distribution.densityPeriod",
            )?;
            let density_offset = json_f32(
                settings.get("densityOffset"),
                2.0,
                "distribution.densityOffset",
            )?;
            let type_period = json_f32(
                settings.get("typePeriod"),
                10.0,
                "distribution.typePeriod",
            )?;
            let modulus = settings
                .get("modulus")
                .map(JsonValue::star_i32)
                .transpose()?
                .unwrap_or(1);
            if modulus <= 0 || density_period <= 0.0 || type_period <= 0.0 {
                bail!("periodic biome distribution periods and modulus must be positive");
            }
            let modulus_offset = rand.i64_range(-i64::from(modulus), i64::from(modulus)) as i32;
            let density = Perlin::new(
                PerlinType::Perlin,
                octaves,
                1.0 / density_period,
                1.0,
                density_offset,
                alpha,
                beta,
                rand.u64(),
            );
            let modulus_distortion = Perlin::new(
                PerlinType::Perlin,
                octaves,
                1.0 / modulus as f32,
                modulus_variance,
                modulus_variance * 2.0,
                alpha,
                beta,
                rand.u64(),
            );
            let mut items = Vec::new();
            for _ in 0..variants {
                if let Some(item) = create_item(assets, plants, config, &mut rand, biome_hue_shift)? {
                    // Vanilla only consumes the weight seed when createItem
                    // returned a value.
                    let weight = Perlin::new(
                        PerlinType::Perlin,
                        octaves,
                        1.0 / type_period,
                        1.0,
                        0.0,
                        alpha,
                        beta,
                        rand.u64(),
                    );
                    items.push((item, weight));
                }
            }
            DistributionKind::Periodic {
                density,
                modulus_distortion,
                modulus,
                modulus_offset,
                items: items.into(),
            }
        } else {
            bail!("unknown biome distribution type '{distribution_type}'");
        };

        Ok(Self { mode, priority, distribution_index, kind })
    }

    /// The first tree among the items (`BiomePlaceables::firstTreeType`).
    pub(crate) fn first_tree(&self) -> Option<&crate::entity::plant::TreeVariant> {
        let tree = |item: &'_ BiomeItem| matches!(item, BiomeItem::Plant(BiomePlantItem::TreePair { .. }));
        let item = match &self.kind {
            DistributionKind::Random { items, .. } => items.iter().find(|item| tree(item)),
            DistributionKind::Periodic { items, .. } => items.iter().map(|(item, _)| item).find(|item| tree(item)),
        };
        match item { Some(BiomeItem::Plant(BiomePlantItem::TreePair { primary, .. })) => Some(primary), _ => None }
    }

    /// Inspector projection of the already-compiled ObjectPool variants.
    /// This does not perform any new random choices; it exposes only the pools
    /// that Vanilla's distribution constructor selected for this world seed.
    pub(crate) fn object_pool_entries(&self) -> Vec<&ObjectPoolEntry> {
        let items: Box<dyn Iterator<Item = &BiomeItem> + '_> = match &self.kind {
            DistributionKind::Random { items, .. } => Box::new(items.iter()),
            DistributionKind::Periodic { items, .. } => Box::new(items.iter().map(|(item, _)| item)),
        };
        let mut output = Vec::new();
        for item in items {
            if let BiomeItem::ObjectPool(pool) = item {
                output.extend(pool.entries.iter());
            }
        }
        output
    }

    /// Direct `BiomeItemDistribution::allItems` semantic projection used by
    /// `BiomePlaceables::firstTreeType` for dungeon `biometree` brushes.
    pub(crate) fn first_tree_primary(&self) -> Option<BiomePlantItem> {
        let items: Box<dyn Iterator<Item = &BiomeItem> + '_> = match &self.kind {
            DistributionKind::Random { items, .. } => Box::new(items.iter()),
            DistributionKind::Periodic { items, .. } => Box::new(items.iter().map(|(item, _)| item)),
        };
        for item in items {
            if let BiomeItem::Plant(BiomePlantItem::TreePair { primary, .. }) = item {
                // `placeBiomeTree` uses the first member of the first TreePair,
                // not the normal block-seed alternate-tree choice. Duplicating
                // primary in both slots lets the common Plant wire builder keep
                // that exact behavior without a second tree serializer.
                return Some(BiomePlantItem::TreePair {
                    primary: primary.clone(),
                    alternate: primary.clone(),
                });
            }
        }
        None
    }

    /// Direct `BiomeItemDistribution::itemToPlace` semantics.
    pub(crate) fn item_to_place(&self, x: i32, y: i32) -> Option<BiomeItemPlacement> {
        let item = match &self.kind {
            DistributionKind::Random { block_probability, block_seed, items } => {
                if items.is_empty() {
                    return None;
                }
                let parts = [StaticPart::I32(x), StaticPart::I32(y), StaticPart::U64(*block_seed)];
                if random::static_f32(&parts) > *block_probability {
                    return None;
                }
                let index = random::static_i32_range(0, items.len().saturating_sub(1) as i32, &parts) as usize;
                items.get(index)?.clone()
            }
            DistributionKind::Periodic { density, modulus_distortion, modulus, modulus_offset, items } => {
                if items.is_empty() || density.get2(x as f32, y as f32) <= 0.0 {
                    return None;
                }
                let distorted = (x as f32 + *modulus_offset as f32 + modulus_distortion.get2(x as f32, y as f32)) as i32;
                if distorted % *modulus != 0 {
                    return None;
                }
                let mut selected = None;
                let mut maximum_weight = f32::NEG_INFINITY;
                for (candidate, weight) in items.iter() {
                    let weight = weight.get2(x as f32, y as f32);
                    // Vanilla uses `>` and therefore keeps the first item on ties.
                    if weight > maximum_weight {
                        maximum_weight = weight;
                        selected = Some(candidate.clone());
                    }
                }
                selected?
            }
        };
        Some(BiomeItemPlacement {
            item,
            position: TilePos::new(x, y),
            priority: self.priority,
            distribution_index: self.distribution_index,
        })
    }
}

fn create_item(
    assets: &AssetDatabase,
    plants: &PlantDatabase,
    config: &JsonMap<String, JsonValue>,
    rand: &mut RandomSource,
    biome_hue_shift: f32,
) -> Result<Option<BiomeItem>> {
    let item_type = config
        .get("type")
        .and_then(JsonValue::as_str)
        .context("biome item distribution.type is required")?;

    if matches_ignore_ascii_case(item_type, &["grass", "bush", "tree"]) {
        return plants
            .create_biome_item(assets, config, rand, biome_hue_shift)
            .map(|item| item.map(BiomeItem::Plant));
    }

    if item_type.eq_ignore_ascii_case("object") {
        let sets = config
            .get("objectSets")
            .and_then(JsonValue::as_array)
            .context("object biome distribution.objectSets must be an array")?;
        let Some(selected) = choose_value(sets, rand) else {
            // Json::randValueFrom on an empty array yields a null Json; the
            // subsequent get() fails in Vanilla. Treat the malformed asset as
            // a generation error rather than inventing an empty pool.
            bail!("object biome distribution.objectSets cannot be empty");
        };
        let selected = selected
            .as_object()
            .context("object biome distribution objectSets entry must be an object")?;
        let parameters = selected
            .get("parameters")
            .cloned()
            .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
        if !parameters.is_object() {
            bail!("object biome distribution parameters must be an object");
        }
        let pool = selected
            .get("pool")
            .and_then(JsonValue::as_array)
            .context("object biome distribution objectSets.pool must be an array")?;
        let mut entries = Vec::new();
        for (index, pair) in pool.iter().enumerate() {
            let pair = pair
                .as_array()
                .with_context(|| format!("object pool entry {index} must be [weight, objectName]"))?;
            if pair.len() != 2 {
                bail!("Wrong size for objects weight / list pair in biome items");
            }
            let weight = pair[0]
                .star_f64()
                .with_context(|| format!("object pool entry {index} weight must be numeric"))?;
            // WeightedPool::add silently ignores non-positive entries.
            if weight <= 0.0 {
                continue;
            }
            let object_name = pair[1]
                .as_str()
                .with_context(|| format!("object pool entry {index} object name must be a string"))?;
            entries.push(ObjectPoolEntry {
                weight,
                object_name: Arc::from(object_name),
                parameters: parameters.clone(),
            });
        }
        return Ok(Some(BiomeItem::ObjectPool(ObjectPool::new(entries))));
    }

    if item_type.eq_ignore_ascii_case("treasureBox") {
        let sets = config
            .get("treasureBoxSets")
            .and_then(JsonValue::as_array)
            .context("treasureBox distribution.treasureBoxSets must be an array")?;
        let Some(selected) = choose_value(sets, rand) else {
            bail!("treasureBox distribution.treasureBoxSets cannot be empty");
        };
        // Vanilla calls Json::toString here.
        let selected = selected
            .as_str()
            .context("treasureBox set must be a string")?;
        return Ok(Some(BiomeItem::TreasureBoxSet(Arc::from(selected))));
    }

    if item_type.eq_ignore_ascii_case("microdungeon") {
        let values = config
            .get("microdungeons")
            .and_then(JsonValue::as_array)
            .cloned()
            .unwrap_or_default();
        // Vanilla MicroDungeonNames is a StringSet (FlatHashSet): its
        // iteration order is what staticRandomFrom indexes into.
        let mut names = crate::core::star_hash::StarStringMap::new();
        for (index, value) in values.iter().enumerate() {
            let name = value
                .as_str()
                .with_context(|| format!("microdungeons[{index}] must be a string"))?;
            names.insert(name, name.to_owned());
        }
        return Ok(Some(BiomeItem::MicroDungeonNames(names.values().cloned().collect::<Vec<_>>().into())));
    }

    bail!("No such item type '{item_type}' in item distribution")
}

fn choose_value<'a, T>(values: &'a [T], rand: &mut RandomSource) -> Option<&'a T> {
    if values.is_empty() {
        return None;
    }
    let index = rand.i64_range(0, values.len().saturating_sub(1) as i64) as usize;
    values.get(index)
}

fn matches_ignore_ascii_case(value: &str, candidates: &[&str]) -> bool {
    candidates.iter().any(|candidate| value.eq_ignore_ascii_case(candidate))
}

fn parse_mode(value: &str) -> Result<BiomePlacementMode> {
    match value.trim().to_ascii_lowercase().as_str() {
        "floor" => Ok(BiomePlacementMode::Floor),
        "ceiling" => Ok(BiomePlacementMode::Ceiling),
        "background" => Ok(BiomePlacementMode::Background),
        "ocean" => Ok(BiomePlacementMode::Ocean),
        other => bail!("unknown biome placement mode '{other}'"),
    }
}

fn json_f32(value: Option<&JsonValue>, default: f32, path: &str) -> Result<f32> {
    value
        .map(JsonValue::star_f32)
        .transpose()
        .with_context(|| format!("{path} must use Vanilla float conversion"))
        .map(|value| value.unwrap_or(default))
}

fn json_usize(value: Option<&JsonValue>, default: usize, path: &str) -> Result<usize> {
    let value = value
        .map(JsonValue::star_i32)
        .transpose()
        .with_context(|| format!("{path} must use Vanilla integer conversion"))?
        .unwrap_or(default as i32);
    if value < 0 {
        bail!("{path} cannot be negative");
    }
    Ok(value as usize)
}
