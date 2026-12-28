use super::{DungeonDatabase, TerrainDatabase};
use crate::assets::{star_json::StarJsonExt, AssetDatabase};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::{collections::{BTreeMap, BTreeSet, HashMap}, sync::{Arc, RwLock}};

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerrestrialDatabaseSummary {
    pub planet_sizes: usize,
    pub planet_types: usize,
    pub region_types: usize,
}

/// Fully merged `/terrestrial_worlds.config` definition for one asset-defined
/// planet type and size. This is the immutable input to the future tile-stage
/// generator; it is already useful for client WorldParameters, validation,
/// diagnostics and generation manifests without inventing a closed planet enum.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTerrestrialDefinition {
    pub type_name: String,
    pub size_name: String,
    pub world_size: [u32; 2],
    pub layer_names: Vec<String>,
    pub config: Arc<JsonValue>,
    /// Every enabled layer of `config` merged over its `layerDefaults`.
    #[serde(skip)]
    pub layers: Arc<BTreeMap<String, JsonMap<String, JsonValue>>>,
}

/// (planet type, planet size) to its merged definition.
type DefinitionCache = HashMap<(String, String), ResolvedTerrestrialDefinition>;

#[derive(Clone)]
pub struct TerrestrialDatabase {
    config: Arc<JsonValue>,
    planet_sizes: BTreeSet<String>,
    planet_types: BTreeSet<String>,
    region_types: BTreeSet<String>,
    /// Every `regionTypes` entry merged over `regionDefaults`.
    regions: Arc<BTreeMap<String, JsonMap<String, JsonValue>>>,
    /// Merged once per type and size: a starter World search asks for
    /// thousands of planets of a few dozen kinds.
    definitions: Arc<RwLock<DefinitionCache>>,
}

impl TerrestrialDatabase {
    pub fn compile(
        assets: &AssetDatabase,
        terrain: &TerrainDatabase,
        dungeons: &DungeonDatabase,
    ) -> Result<Self> {
        let config = assets.read_json("/terrestrial_worlds.config")?;
        let planet_sizes = object_keys(&config, "planetSizes")?;
        let planet_types = object_keys(&config, "planetTypes")?;
        let region_types = object_keys(&config, "regionTypes")?;
        if planet_sizes.is_empty() || planet_types.is_empty() || region_types.is_empty() {
            bail!("/terrestrial_worlds.config planetSizes, planetTypes and regionTypes must not be empty");
        }

        warn_broken_references(&config, terrain, dungeons);

        let regions = Arc::new(merged_regions(&config)?);
        Ok(Self { config, planet_sizes, planet_types, region_types, regions, definitions: Arc::default() })
    }

    pub fn config(&self) -> &Arc<JsonValue> { &self.config }
    pub fn planet_size_count(&self) -> usize { self.planet_sizes.len() }
    pub fn planet_type_count(&self) -> usize { self.planet_types.len() }
    pub fn region_type_count(&self) -> usize { self.region_types.len() }
    pub fn has_planet_size(&self, name: &str) -> bool { self.planet_sizes.contains(name) }
    pub fn has_planet_type(&self, name: &str) -> bool { self.planet_types.contains(name) }
    pub fn has_region_type(&self, name: &str) -> bool { self.region_types.contains(name) }
    pub fn planet_size(&self, name: &str) -> Option<&JsonValue> { self.config.get("planetSizes")?.get(name) }
    pub fn planet_type(&self, name: &str) -> Option<&JsonValue> { self.config.get("planetTypes")?.get(name) }
    pub fn region_type(&self, name: &str) -> Option<&JsonValue> { self.config.get("regionTypes")?.get(name) }

    /// One named region merged over the global region defaults. Both are read
    /// directly from `/terrestrial_worlds.config` and are not part of a
    /// resolved planet type/size overlay.
    pub fn region(&self, name: &str) -> Result<&JsonMap<String, JsonValue>> {
        self.regions.get(name).with_context(|| format!("unknown or non-object terrestrial region '{name}'"))
    }

    pub fn summary(&self) -> TerrestrialDatabaseSummary {
        TerrestrialDatabaseSummary {
            planet_sizes: self.planet_size_count(),
            planet_types: self.planet_type_count(),
            region_types: self.region_type_count(),
        }
    }

    /// Merge `planetDefaults`, one named `planetSizes` entry and one named
    /// `planetTypes` entry with Vanilla `jsonMerge` semantics. JSON null in an
    /// overlay preserves the previous value; objects merge recursively; every
    /// other value replaces the previous value.
    pub fn resolve(&self, type_name: &str, size_name: &str) -> Result<ResolvedTerrestrialDefinition> {
        let key = (type_name.to_owned(), size_name.to_owned());
        if let Some(definition) = self.definitions.read().expect("terrestrial definitions poisoned").get(&key) {
            return Ok(definition.clone());
        }
        let definition = self.merge_definition(type_name, size_name)?;
        self.definitions.write().expect("terrestrial definitions poisoned").insert(key, definition.clone());
        Ok(definition)
    }

    fn merge_definition(&self, type_name: &str, size_name: &str) -> Result<ResolvedTerrestrialDefinition> {
        let planet_defaults = self.config.get("planetDefaults").and_then(JsonValue::as_object)
            .context("/terrestrial_worlds.config.planetDefaults must be an object")?;
        let size_config = self.planet_size(size_name).and_then(JsonValue::as_object)
            .with_context(|| format!("unknown or non-object terrestrial planet size '{size_name}'"))?;
        let type_config = self.planet_type(type_name).and_then(JsonValue::as_object)
            .with_context(|| format!("unknown or non-object terrestrial planet type '{type_name}'"))?;

        let merged = merge_three(planet_defaults, size_config, type_config);
        let world_size = required_u32_pair_map(&merged, "size", "resolved terrestrial definition")?;
        if world_size[0] == 0 || world_size[1] == 0 {
            bail!("resolved terrestrial definition size must be non-zero");
        }
        for key in ["gravityRange", "dayLengthRange", "threatRange"] {
            validate_numeric_pair(merged.get(key), &format!("resolved terrestrial definition.{key}"))?;
        }

        let layer_defaults = merged.get("layerDefaults").and_then(JsonValue::as_object)
            .context("resolved terrestrial layerDefaults must be an object")?;
        let layers = merged.get("layers").and_then(JsonValue::as_object)
            .context("resolved terrestrial layers must be an object")?;
        let mut layer_names = Vec::new();
        let mut merged_layers = BTreeMap::new();
        for (layer_name, layer_value) in layers {
            let layer = layer_value.as_object()
                .with_context(|| format!("resolved terrestrial layers.{layer_name} must be an object"))?;
            let layer = merge_objects(layer_defaults, layer);
            if layer.get("enabled").and_then(JsonValue::as_bool) == Some(false) {
                continue;
            }
            validate_layer(layer_name, &layer, &self.region_types)?;
            layer_names.push(layer_name.clone());
            merged_layers.insert(layer_name.clone(), layer);
        }
        if !layer_names.iter().any(|name| name == "surface") {
            bail!("resolved terrestrial definition has no enabled surface layer");
        }
        layer_names.sort_by(layer_order);

        Ok(ResolvedTerrestrialDefinition {
            type_name: type_name.to_owned(),
            size_name: size_name.to_owned(),
            world_size,
            layer_names,
            config: Arc::new(JsonValue::Object(merged)),
            layers: Arc::new(merged_layers),
        })
    }


}

fn merged_regions(config: &JsonValue) -> Result<BTreeMap<String, JsonMap<String, JsonValue>>> {
    let defaults = config.get("regionDefaults").and_then(JsonValue::as_object)
        .context("/terrestrial_worlds.config.regionDefaults must be an object")?;
    let types = config.get("regionTypes").and_then(JsonValue::as_object)
        .context("/terrestrial_worlds.config.regionTypes must be an object")?;
    Ok(types.iter().filter_map(|(name, region)| Some((name.clone(), merge_objects(defaults, region.as_object()?)))).collect())
}

/// Broken references in `/terrestrial_worlds.config`. Vanilla looks a terrain
/// selector or dungeon up when a planet uses it, so a region of a missing mod
/// must not stop the server: these are only reported.
fn warn_broken_references(config: &JsonValue, terrain: &TerrainDatabase, dungeons: &DungeonDatabase) {
    let defaults = config.get("regionDefaults").and_then(JsonValue::as_object);
    let regions = config.get("regionTypes").and_then(JsonValue::as_object);
    if let (Some(defaults), Some(regions)) = (defaults, regions) {
        for (name, region) in regions {
            let Some(region) = region.as_object() else {
                tracing::warn!("regionTypes.{name} is not an object");
                continue;
            };
            let merged = merge_objects(defaults, region);
            for field in [
                "blockSelector",
                "fgCaveSelector",
                "bgCaveSelector",
                "fgOreSelector",
                "bgOreSelector",
                "subBlockSelector",
            ] {
                let values = merged.get(field).and_then(JsonValue::as_array).map(Vec::as_slice).unwrap_or_default();
                if values.is_empty() { tracing::warn!("regionTypes.{name}.{field} names no terrain selector"); }
                for value in values {
                    if !value.as_str().is_some_and(|selector| terrain.contains(selector)) {
                        tracing::warn!("regionTypes.{name}.{field} references unknown terrain selector {value}");
                    }
                }
            }
        }
    }
    warn_unknown_dungeons(config, "/terrestrial_worlds.config", dungeons);
}

fn warn_unknown_dungeons(value: &JsonValue, path: &str, dungeons: &DungeonDatabase) {
    match value {
        JsonValue::Object(object) => for (key, child) in object {
            let child_path = format!("{path}.{key}");
            if key != "dungeons" {
                warn_unknown_dungeons(child, &child_path, dungeons);
                continue;
            }
            match weighted_names(child, &child_path) {
                Ok(names) => for dungeon in names.iter().filter(|name| !dungeons.contains(name)) {
                    tracing::warn!("{child_path} references unknown dungeon '{dungeon}'");
                },
                Err(error) => tracing::warn!("{error:#}"),
            }
        },
        JsonValue::Array(values) => for (index, child) in values.iter().enumerate() {
            warn_unknown_dungeons(child, &format!("{path}[{index}]"), dungeons);
        },
        _ => {}
    }
}

fn validate_layer(
    layer_name: &str,
    layer: &JsonMap<String, JsonValue>,
    region_types: &BTreeSet<String>,
) -> Result<()> {
    for key in ["layerLevel", "baseHeight"] {
        let value = layer.get(key).and_then(JsonValue::as_f64)
            .with_context(|| format!("resolved layer '{layer_name}'.{key} must be numeric"))?;
        if !value.is_finite() {
            bail!("resolved layer '{layer_name}'.{key} must be finite");
        }
    }

    let primary_regions = layer.get("primaryRegion").and_then(JsonValue::as_array)
        .with_context(|| format!("resolved layer '{layer_name}'.primaryRegion must be an array"))?;
    if primary_regions.is_empty() {
        bail!("resolved layer '{layer_name}'.primaryRegion cannot be empty");
    }
    for (index, region) in primary_regions.iter().enumerate() {
        let region = region.as_str()
            .with_context(|| format!("resolved layer '{layer_name}'.primaryRegion[{index}] must be a string"))?;
        if !region_types.contains(region) {
            bail!("resolved layer '{layer_name}' references unknown primary region '{region}'");
        }
    }

    if let Some(secondary_regions) = layer.get("secondaryRegions") {
        for region in string_array(secondary_regions, &format!("resolved layer '{layer_name}'.secondaryRegions"))? {
            if !region_types.contains(&region) {
                bail!("resolved layer '{layer_name}' references unknown secondary region '{region}'");
            }
        }
    }

    validate_u32_pair(layer.get("secondaryRegionCount"), &format!("resolved layer '{layer_name}'.secondaryRegionCount"))?;
    validate_numeric_pair(layer.get("secondaryRegionSize"), &format!("resolved layer '{layer_name}'.secondaryRegionSize"))?;
    validate_numeric_pair(layer.get("subRegionSize"), &format!("resolved layer '{layer_name}'.subRegionSize"))?;
    if let Some(range) = layer.get("dungeonCountRange") {
        validate_u32_pair(Some(range), &format!("resolved layer '{layer_name}'.dungeonCountRange"))?;
    }
    Ok(())
}

fn merge_three(
    a: &JsonMap<String, JsonValue>,
    b: &JsonMap<String, JsonValue>,
    c: &JsonMap<String, JsonValue>,
) -> JsonMap<String, JsonValue> {
    let first = merge_objects(a, b);
    merge_objects(&first, c)
}

fn merge_objects(
    base: &JsonMap<String, JsonValue>,
    overlay: &JsonMap<String, JsonValue>,
) -> JsonMap<String, JsonValue> {
    let mut output = base.clone();
    for (key, value) in overlay {
        match (output.get(key), value) {
            (Some(JsonValue::Object(existing)), JsonValue::Object(additional)) => {
                output.insert(key.clone(), JsonValue::Object(merge_objects(existing, additional)));
            }
            (_, JsonValue::Null) => {}
            _ => {
                output.insert(key.clone(), value.clone());
            }
        }
    }
    output
}

fn object_keys(value: &JsonValue, key: &str) -> Result<BTreeSet<String>> {
    value.get(key).and_then(JsonValue::as_object)
        .with_context(|| format!("/terrestrial_worlds.config.{key} must be an object"))?
        .keys()
        .map(|name| {
            if name.trim().is_empty() {
                bail!("/terrestrial_worlds.config.{key} contains an empty key");
            }
            Ok(name.clone())
        })
        .collect()
}

fn required_u32_pair_map(value: &JsonMap<String, JsonValue>, key: &str, path: &str) -> Result<[u32; 2]> {
    let pair = value.get(key).and_then(JsonValue::as_array)
        .with_context(|| format!("{path}.{key} must be a two-element array"))?;
    if pair.len() != 2 {
        bail!("{path}.{key} must contain exactly two integers");
    }
    Ok([
        pair[0]
            .star_u32()
            .with_context(|| format!("{path}.{key}[0] must be readable as a Vanilla unsigned integer"))?,
        pair[1]
            .star_u32()
            .with_context(|| format!("{path}.{key}[1] must be readable as a Vanilla unsigned integer"))?,
    ])
}

fn validate_numeric_pair(value: Option<&JsonValue>, path: &str) -> Result<()> {
    let pair = value.and_then(JsonValue::as_array)
        .with_context(|| format!("{path} must be a two-element numeric array"))?;
    if pair.len() != 2 {
        bail!("{path} must contain exactly two numbers");
    }
    let min = pair[0].star_f64().with_context(|| format!("{path}[0] must be numeric"))?;
    let max = pair[1].star_f64().with_context(|| format!("{path}[1] must be numeric"))?;
    if !min.is_finite() || !max.is_finite() || min > max {
        bail!("{path} must be a finite ordered min/max pair");
    }
    Ok(())
}

fn validate_u32_pair(value: Option<&JsonValue>, path: &str) -> Result<()> {
    let pair = value.and_then(JsonValue::as_array)
        .with_context(|| format!("{path} must be a two-element unsigned integer array"))?;
    if pair.len() != 2 {
        bail!("{path} must contain exactly two integers");
    }
    let min = pair[0].star_u64().with_context(|| format!("{path}[0] must be an unsigned integer"))?;
    let max = pair[1].star_u64().with_context(|| format!("{path}[1] must be an unsigned integer"))?;
    if min > max {
        bail!("{path} must be ordered min..max");
    }
    Ok(())
}

fn string_array(value: &JsonValue, path: &str) -> Result<Vec<String>> {
    value.as_array().with_context(|| format!("{path} must be an array"))?
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let text = entry.as_str()
                .with_context(|| format!("{path}[{index}] must be a string"))?
                .trim();
            if text.is_empty() {
                bail!("{path}[{index}] cannot be empty");
            }
            Ok(text.to_owned())
        })
        .collect()
}

fn weighted_names(value: &JsonValue, path: &str) -> Result<Vec<String>> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let entries = value
        .as_array()
        .with_context(|| format!("{path} must be an array or null"))?;
    let mut names = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let (weight, name) = match entry {
            JsonValue::Array(pair) if pair.len() == 2 => {
                let weight = pair[0]
                    .star_f64()
                    .with_context(|| format!("{path}[{index}][0] must be numeric"))?;
                let name = pair[1]
                    .as_str()
                    .with_context(|| format!("{path}[{index}][1] must be a string"))?;
                (weight, name)
            }
            JsonValue::Object(object) => {
                let weight = object
                    .get("weight")
                    .with_context(|| format!("{path}[{index}].weight is missing"))?
                    .star_f64()
                    .with_context(|| format!("{path}[{index}].weight must be numeric"))?;
                let name = object
                    .get("item")
                    .and_then(JsonValue::as_str)
                    .with_context(|| format!("{path}[{index}].item must be a string"))?;
                (weight, name)
            }
            _ => bail!(
                "{path}[{index}] must be [weight, string] or {{weight, item}}"
            ),
        };

        // Match Star::WeightedPool::add(): disabled (zero/negative) entries
        // never become selectable and therefore must not participate in
        // reference validation either.
        if weight > 0.0 {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

fn layer_order(left: &String, right: &String) -> std::cmp::Ordering {
    fn rank(name: &str) -> (u8, u32, &str) {
        match name {
            "space" => (0, 0, name),
            "atmosphere" => (1, 0, name),
            "surface" => (2, 0, name),
            "subsurface" => (3, 0, name),
            "core" => (5, 0, name),
            _ if name.starts_with("underground") => {
                let index = name.trim_start_matches("underground").parse().unwrap_or(u32::MAX);
                (4, index, name)
            }
            _ => (6, 0, name),
        }
    }
    rank(left).cmp(&rank(right))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn global_region_tables_are_read_from_terrestrial_config() {
        let config = json!({
            "regionDefaults": {"blockSelector": ["solid"]},
            "regionTypes": {"garden": {"biome": [[1.0, ["garden"]]]}},
            "planetDefaults": {},
            "planetSizes": {},
            "planetTypes": {}
        });
        let database = TerrestrialDatabase {
            regions: Arc::new(merged_regions(&config).unwrap()),
            definitions: Arc::default(),
            config: Arc::new(config),
            planet_sizes: BTreeSet::new(),
            planet_types: BTreeSet::new(),
            region_types: BTreeSet::from(["garden".to_owned()]),
        };

        let garden = database.region("garden").unwrap();
        assert_eq!(garden["blockSelector"], json!(["solid"]));
        assert_eq!(garden["biome"], json!([[1.0, ["garden"]]]));
        assert!(database.region("missing").is_err());
    }

    #[test]
    fn vanilla_merge_keeps_base_for_null_overlay() {
        let base = json!({
            "scalar": 7,
            "nested": {"left": 1, "right": 2},
            "array": [1, 2]
        });
        let overlay = json!({
            "scalar": null,
            "nested": {"right": 9},
            "array": [3]
        });
        let merged = merge_objects(base.as_object().unwrap(), overlay.as_object().unwrap());
        assert_eq!(merged["scalar"], 7);
        assert_eq!(merged["nested"]["left"], 1);
        assert_eq!(merged["nested"]["right"], 9);
        assert_eq!(merged["array"], json!([3]));
    }

    #[test]
    fn dungeon_pool_accepts_vanilla_object_entries() {
        let pool = json!([
            {"weight": 2.0, "item": "microdungeon"},
            [1.0, "village"]
        ]);
        assert_eq!(
            weighted_names(&pool, "test").unwrap(),
            vec!["microdungeon".to_owned(), "village".to_owned()]
        );
    }

    #[test]
    fn weighted_pool_ignores_nonpositive_entries_like_vanilla() {
        let pool = json!([
            [0.0, "disabled"],
            [-3.0, "alsoDisabled"],
            [1.0, "enabled"]
        ]);
        assert_eq!(
            weighted_names(&pool, "test").unwrap(),
            vec!["enabled".to_owned()]
        );
    }
}
