use crate::assets::{star_json::StarJsonExt, AssetDatabase};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value as JsonValue;
use std::{collections::BTreeSet, sync::Arc};

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CelestialDatabaseSummary {
    pub planet_orbital_levels: i32,
    pub satellite_orbital_levels: i32,
    pub chunk_size: i32,
    pub system_types: usize,
    pub planetary_types: usize,
    pub satellite_types: usize,
}

#[derive(Clone)]
pub struct CelestialDatabase {
    config: Arc<JsonValue>,
    names_config: Arc<JsonValue>,
    planet_orbital_levels: i32,
    satellite_orbital_levels: i32,
    chunk_size: i32,
    xy_coord_range: [i32; 2],
    z_coord_range: [i32; 2],
    system_types: BTreeSet<String>,
    planetary_types: BTreeSet<String>,
    satellite_types: BTreeSet<String>,
}

impl CelestialDatabase {
    pub fn compile(assets: &AssetDatabase) -> Result<Self> {
        let config = assets.read_json("/celestial.config")?;
        let names_config = assets.read_json("/celestial/names.config")?;
        let planet_orbital_levels = required_i32(&config, "planetOrbitalLevels", "/celestial.config")?;
        let satellite_orbital_levels = required_i32(&config, "satelliteOrbitalLevels", "/celestial.config")?;
        let chunk_size = required_i32(&config, "chunkSize", "/celestial.config")?;
        if planet_orbital_levels <= 0 || satellite_orbital_levels <= 0 || chunk_size <= 0 {
            bail!("celestial orbital levels and chunkSize must be positive");
        }
        let xy_coord_range = required_i32_pair(&config, "xyCoordRange", "/celestial.config")?;
        let z_coord_range = required_i32_pair(&config, "zCoordRange", "/celestial.config")?;
        if xy_coord_range[0] > xy_coord_range[1] || z_coord_range[0] > z_coord_range[1] {
            bail!("celestial coordinate ranges must be ordered min..max");
        }

        let system_types = object_keys(&config, "systemTypes", "/celestial.config")?;
        let planetary_types = object_keys(&config, "planetaryTypes", "/celestial.config")?;
        let satellite_types = object_keys(&config, "satelliteTypes", "/celestial.config")?;
        if system_types.is_empty() || planetary_types.is_empty() || satellite_types.is_empty() {
            bail!("celestial systemTypes, planetaryTypes and satelliteTypes must not be empty");
        }

        validate_system_references(&config, &system_types, &planetary_types, &satellite_types)?;
        validate_name_config(&names_config)?;

        Ok(Self {
            config,
            names_config,
            planet_orbital_levels,
            satellite_orbital_levels,
            chunk_size,
            xy_coord_range,
            z_coord_range,
            system_types,
            planetary_types,
            satellite_types,
        })
    }

    pub fn config(&self) -> &Arc<JsonValue> { &self.config }
    pub fn names_config(&self) -> &Arc<JsonValue> { &self.names_config }
    pub fn planet_orbital_levels(&self) -> i32 { self.planet_orbital_levels }
    pub fn satellite_orbital_levels(&self) -> i32 { self.satellite_orbital_levels }
    pub fn chunk_size(&self) -> i32 { self.chunk_size }
    pub fn xy_coord_range(&self) -> [i32; 2] { self.xy_coord_range }
    pub fn z_coord_range(&self) -> [i32; 2] { self.z_coord_range }
    pub fn system_type_count(&self) -> usize { self.system_types.len() }
    pub fn planetary_type_count(&self) -> usize { self.planetary_types.len() }
    pub fn satellite_type_count(&self) -> usize { self.satellite_types.len() }
    pub fn has_system_type(&self, name: &str) -> bool { self.system_types.contains(name) }
    pub fn has_planetary_type(&self, name: &str) -> bool { self.planetary_types.contains(name) }
    pub fn has_satellite_type(&self, name: &str) -> bool { self.satellite_types.contains(name) }
    pub fn system_type(&self, name: &str) -> Option<&JsonValue> {
        self.config.get("systemTypes")?.get(name)
    }
    pub fn planetary_type(&self, name: &str) -> Option<&JsonValue> {
        self.config.get("planetaryTypes")?.get(name)
    }
    pub fn satellite_type(&self, name: &str) -> Option<&JsonValue> {
        self.config.get("satelliteTypes")?.get(name)
    }
    pub fn summary(&self) -> CelestialDatabaseSummary {
        CelestialDatabaseSummary {
            planet_orbital_levels: self.planet_orbital_levels,
            satellite_orbital_levels: self.satellite_orbital_levels,
            chunk_size: self.chunk_size,
            system_types: self.system_type_count(),
            planetary_types: self.planetary_type_count(),
            satellite_types: self.satellite_type_count(),
        }
    }
}

fn validate_system_references(
    config: &JsonValue,
    system_types: &BTreeSet<String>,
    planetary_types: &BTreeSet<String>,
    satellite_types: &BTreeSet<String>,
) -> Result<()> {
    let systems = config.get("systemTypes").and_then(JsonValue::as_object).context("/celestial.config.systemTypes must be an object")?;
    for name in system_types {
        let system = systems.get(name).and_then(JsonValue::as_object)
            .with_context(|| format!("/celestial.config.systemTypes.{name} must be an object"))?;
        let empty_regions = Vec::new();
        let regions = system.get("orbitRegions").and_then(JsonValue::as_array).unwrap_or(&empty_regions);
        for (region_index, region) in regions.iter().enumerate() {
            let region = region.as_object().with_context(|| format!("systemTypes.{name}.orbitRegions[{region_index}] must be an object"))?;
            let region_path = format!("systemTypes.{name}.orbitRegions[{region_index}]");
            required_nonempty_string_object(region, "regionName", &region_path)?;
            required_i32_pair_object(region, "orbitRange", &region_path)?;
            region.get("bodyProbability").and_then(JsonValue::as_f64)
                .with_context(|| format!("{region_path}.bodyProbability must be numeric"))?;
            let planet_pool = weighted_names(
                region.get("planetaryTypes"),
                &format!("{region_path}.planetaryTypes"),
            )?;
            for selected in planet_pool {
                if !planetary_types.contains(&selected) {
                    // produceSystem leaves such an orbit empty.
                    tracing::warn!("{region_path} references unknown planetary type '{selected}'");
                }
            }
            // Empty satellite pools are valid for regions whose planetary types
            // never create satellites. Validate every declared item without
            // forcing a mod to invent a dummy satellite type.
            for selected in weighted_names(
                region.get("satelliteTypes"),
                &format!("{region_path}.satelliteTypes"),
            )? {
                if !satellite_types.contains(&selected) {
                    tracing::warn!("{region_path} references unknown satellite type '{selected}'");
                }
            }
        }
    }
    Ok(())
}

fn validate_name_config(value: &JsonValue) -> Result<()> {
    let path = "/celestial/names.config";
    for key in ["planetarySuffixes", "satelliteSuffixes"] {
        let values = value
            .get(key)
            .and_then(JsonValue::as_array)
            .with_context(|| format!("{path}.{key} must be an array"))?;
        for (index, entry) in values.iter().enumerate() {
            entry
                .as_str()
                .with_context(|| format!("{path}.{key}[{index}] must be a string"))?;
        }
    }
    for key in ["systemPrefixNames", "systemNames", "systemSuffixNames"] {
        weighted_names(value.get(key), &format!("{path}.{key}"))?;
    }
    Ok(())
}

/// Parse a Starbound weighted string pool for validation/reference checks.
///
/// Vanilla's `WeightedPool::add()` silently ignores every entry whose weight
/// is zero or negative.  An entirely empty effective pool is valid: selecting
/// from it returns the default `String()` rather than making asset loading
/// fail.  Preserve that behaviour here and return only entries Vanilla would
/// actually retain in the pool.
fn weighted_names(value: Option<&JsonValue>, path: &str) -> Result<Vec<String>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let values = value
        .as_array()
        .with_context(|| format!("{path} must be an array"))?;
    let mut names = Vec::with_capacity(values.len());
    for (index, entry) in values.iter().enumerate() {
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

        // Star::WeightedPool::add: `if (weight <= 0.0) return;`
        if weight > 0.0 {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

fn object_keys(value: &JsonValue, key: &str, path: &str) -> Result<BTreeSet<String>> {
    value.get(key).and_then(JsonValue::as_object)
        .with_context(|| format!("{path}.{key} must be an object"))?
        .keys()
        .map(|key| {
            if key.trim().is_empty() { bail!("{path}.{key} contains an empty key"); }
            Ok(key.clone())
        })
        .collect()
}

fn required_i32(value: &JsonValue, key: &str, path: &str) -> Result<i32> {
    value
        .get(key)
        .with_context(|| format!("{path}.{key} is missing"))?
        .star_i32()
        .with_context(|| format!("{path}.{key} must be readable with Vanilla Json::getInt semantics"))
}

fn required_i32_pair(value: &JsonValue, key: &str, path: &str) -> Result<[i32; 2]> {
    let object = value.as_object().with_context(|| format!("{path} must be an object"))?;
    required_i32_pair_object(object, key, path)
}

fn required_i32_pair_object(value: &serde_json::Map<String, JsonValue>, key: &str, path: &str) -> Result<[i32; 2]> {
    let pair = value.get(key).and_then(JsonValue::as_array)
        .with_context(|| format!("{path}.{key} must be a two-element array"))?;
    if pair.len() != 2 { bail!("{path}.{key} must contain exactly two integers"); }
    Ok([
        pair[0]
            .star_i32()
            .with_context(|| format!("{path}.{key}[0] must be readable as a Vanilla integer"))?,
        pair[1]
            .star_i32()
            .with_context(|| format!("{path}.{key}[1] must be readable as a Vanilla integer"))?,
    ])
}

fn required_nonempty_string_object(value: &serde_json::Map<String, JsonValue>, key: &str, path: &str) -> Result<String> {
    let text = value.get(key).and_then(JsonValue::as_str)
        .with_context(|| format!("{path}.{key} must be a string"))?.trim();
    if text.is_empty() { bail!("{path}.{key} cannot be empty"); }
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn weighted_pool_accepts_vanilla_object_entries() {
        let pool = json!([
            {"weight": 2.0, "item": "temperate"},
            [1.0, "cold"]
        ]);
        assert_eq!(
            weighted_names(Some(&pool), "test").unwrap(),
            vec!["temperate".to_owned(), "cold".to_owned()]
        );
    }

    #[test]
    fn optional_empty_satellite_pool_is_valid() {
        assert!(weighted_names(Some(&json!([])), "test").unwrap().is_empty());
    }

    #[test]
    fn zero_and_negative_weights_are_ignored_like_vanilla() {
        let pool = json!([
            [0.0, "disabled"],
            [-1.0, "alsoDisabled"],
            [2.0, "enabled"]
        ]);
        assert_eq!(
            weighted_names(Some(&pool), "test").unwrap(),
            vec!["enabled".to_owned()]
        );
    }

    #[test]
    fn zero_only_name_pool_is_valid() {
        let names = json!({
            "planetarySuffixes": [],
            "satelliteSuffixes": [],
            "systemPrefixNames": [[0.0, ""]],
            "systemNames": [],
            "systemSuffixNames": []
        });
        validate_name_config(&names).unwrap();
        assert!(weighted_names(names.get("systemPrefixNames"), "test").unwrap().is_empty());
    }
}
