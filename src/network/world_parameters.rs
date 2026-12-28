use crate::world::w2::{RustWorldClientSnapshot, WorldTopology};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value as JsonValue};

/// Client-facing WorldParameters variants understood by stock Starbound 1.4.4.
///
/// Flux may use a completely different internal storage/generator model, but
/// every `WorldStart` must describe itself through one of the client's exact
/// semantic contracts. This type prevents accidental partial/invalid JSON.
#[derive(Debug, Clone)]
pub enum ClientWorldParameters {
    Generated(JsonValue),
    Terrestrial(TerrestrialParameters),
    /// A protocol-neutral template is retained for fixture/recovery testing.
    /// It emits JSON null and therefore offers no beam-up/environment policy.
    ProtocolNeutral,
}

#[derive(Debug, Clone)]
pub struct TerrestrialParameters {
    pub type_name: String,
    pub primary_biome: String,
    pub width: u32,
    pub height: u32,
    pub gravity: f32,
    pub surface_height: i32,
    pub underground_height: i32,
    pub topology: WorldTopology,
}

impl ClientWorldParameters {
    pub fn for_snapshot(snapshot: &RustWorldClientSnapshot) -> Self {
        if let Some(generation) = &snapshot.generation {
            // WorldTemplate(Vec2U) (ship Worlds): no WorldParameters.
            if generation.client_world_parameters.is_null() { return Self::ProtocolNeutral; }
            return Self::Generated(generation.client_world_parameters.clone());
        }
        let info = &snapshot.info;
        Self::Terrestrial(TerrestrialParameters {
            type_name: "unboundRustTerrestrial".to_owned(),
            primary_biome: snapshot.primary_biome.clone(),
            width: info.width,
            height: info.height,
            gravity: 80.0,
            surface_height: info.spawn[1].floor() as i32 - 5,
            underground_height: (info.spawn[1].floor() as i32 - 48).max(0),
            topology: info.topology,
        })
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Generated(value) => validate_generated_parameters(value),
            Self::ProtocolNeutral => Ok(()),
            Self::Terrestrial(value) => value.validate(),
        }
    }

    pub fn to_json(&self) -> Result<JsonValue> {
        self.validate()?;
        match self {
            Self::Generated(value) => Ok(value.clone()),
            Self::ProtocolNeutral => Ok(JsonValue::Null),
            Self::Terrestrial(value) => Ok(value.to_json()),
        }
    }
}


fn validate_generated_parameters(value: &JsonValue) -> Result<()> {
    let object = value
        .as_object()
        .context("FLUX-WORLDSTART-0020: generated WorldParameters must be an object")?;
    match object.get("type").and_then(JsonValue::as_str) {
        Some("TerrestrialWorldParameters") => {}
        // AsteroidsWorldParameters::store (asteroid fields).
        Some("AsteroidsWorldParameters") => {
            let size = object.get("worldSize").and_then(JsonValue::as_array)
                .context("FLUX-WORLDSTART-0023: generated WorldParameters.worldSize must be an array")?;
            if size.len() != 2 || size.iter().any(|value| value.as_u64().unwrap_or(0) == 0) {
                bail!("FLUX-WORLDSTART-0024: generated WorldParameters.worldSize is invalid");
            }
            return Ok(());
        }
        // FloatingDungeonWorldParameters::store (instance worlds).
        Some("FloatingDungeonWorldParameters") => {
            if object.get("primaryDungeon").and_then(JsonValue::as_str).unwrap_or("").trim().is_empty() {
                bail!("FLUX-WORLDSTART-0029: FloatingDungeonWorldParameters require primaryDungeon");
            }
            let size = object.get("worldSize").and_then(JsonValue::as_array)
                .context("FLUX-WORLDSTART-0023: generated WorldParameters.worldSize must be an array")?;
            if size.len() != 2 || size.iter().any(|value| value.as_u64().unwrap_or(0) == 0) {
                bail!("FLUX-WORLDSTART-0024: generated WorldParameters.worldSize is invalid");
            }
            return Ok(());
        }
        _ => bail!("FLUX-WORLDSTART-0021: generation manifest must contain Terrestrial or FloatingDungeon WorldParameters"),
    }
    for field in ["typeName", "primaryBiome", "sizeName"] {
        if object
            .get(field)
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .is_empty()
        {
            bail!("FLUX-WORLDSTART-0022: generated WorldParameters.{field} cannot be empty");
        }
    }
    let size = object
        .get("worldSize")
        .and_then(JsonValue::as_array)
        .context("FLUX-WORLDSTART-0023: generated WorldParameters.worldSize must be an array")?;
    if size.len() != 2 || size.iter().any(|value| value.as_u64().unwrap_or(0) == 0) {
        bail!("FLUX-WORLDSTART-0024: generated WorldParameters.worldSize is invalid");
    }
    let gravity = object
        .get("gravity")
        .and_then(JsonValue::as_f64)
        .context("FLUX-WORLDSTART-0025: generated WorldParameters.gravity must be numeric")?;
    let day_length = object
        .get("dayLength")
        .and_then(JsonValue::as_f64)
        .context("FLUX-WORLDSTART-0026: generated WorldParameters.dayLength must be numeric")?;
    if !gravity.is_finite() || gravity < 0.0 || !day_length.is_finite() || day_length <= 0.0 {
        bail!("FLUX-WORLDSTART-0027: generated physical parameters are invalid");
    }
    for layer in [
        "spaceLayer",
        "atmosphereLayer",
        "surfaceLayer",
        "subsurfaceLayer",
        "coreLayer",
    ] {
        if !object.get(layer).is_some_and(JsonValue::is_object) {
            bail!("FLUX-WORLDSTART-0028: generated WorldParameters.{layer} must be an object");
        }
    }
    Ok(())
}

impl TerrestrialParameters {
    pub fn validate(&self) -> Result<()> {
        if self.type_name.trim().is_empty() {
            bail!("FLUX-WORLDSTART-0001: terrestrial typeName cannot be empty");
        }
        if self.primary_biome.trim().is_empty() {
            bail!("FLUX-WORLDSTART-0002: terrestrial primaryBiome cannot be empty");
        }
        if self.width == 0 || self.height == 0 {
            bail!("FLUX-WORLDSTART-0003: terrestrial dimensions must be non-zero");
        }
        if self.width > i32::MAX as u32 || self.height > i32::MAX as u32 {
            bail!("FLUX-WORLDSTART-0004: Vanilla32 World dimensions exceed signed 32-bit client coordinates");
        }
        if !self.gravity.is_finite() || self.gravity < 0.0 {
            bail!("FLUX-WORLDSTART-0005: terrestrial gravity must be finite and non-negative");
        }
        if self.surface_height < 0 || self.surface_height >= self.height as i32 {
            bail!("FLUX-WORLDSTART-0006: surface height is outside World geometry");
        }
        if self.underground_height < 0 || self.underground_height > self.surface_height {
            bail!("FLUX-WORLDSTART-0007: underground height is invalid");
        }
        Ok(())
    }

    fn to_json(&self) -> JsonValue {
        let region = |biome: &str| json!({
            "biome": biome,
            "blockSelector": "",
            "fgCaveSelector": "",
            "bgCaveSelector": "",
            "fgOreSelector": "",
            "bgOreSelector": "",
            "subBlockSelector": "",
            "caveLiquid": 0,
            "caveLiquidSeedDensity": 0.0,
            "oceanLiquid": 0,
            "oceanLiquidLevel": 0,
            "encloseLiquids": false,
            "fillMicrodungeons": false
        });
        let layer = |minimum: i32, base: i32| json!({
            "layerMinHeight": minimum,
            "layerBaseHeight": base,
            "dungeons": [],
            "dungeonXVariance": 0,
            "primaryRegion": region(&self.primary_biome),
            "primarySubRegion": region(&self.primary_biome),
            "secondaryRegions": [],
            "secondarySubRegions": [],
            "secondaryRegionSizeRange": [0.0, 0.0],
            "subRegionSizeRange": [0.0, 0.0]
        });
        let clear = [0, 0, 0, 0];
        let ambient = [190, 205, 235, 255];
        let force_regions = match self.topology {
            WorldTopology::Cyclic => "None",
            // Stock clients always wrap horizontally. Barriered Worlds use
            // physical horizontal boundaries; top/bottom force regions stop
            // vertical escape while Rust position authority is developed.
            WorldTopology::Barriered => "TopAndBottom",
        };

        json!({
            "type": "TerrestrialWorldParameters",
            "typeName": self.type_name,
            "threatLevel": 1.0,
            "worldSize": [self.width, self.height],
            "gravity": self.gravity,
            "airless": false,
            "weatherPool": [],
            "environmentStatusEffects": [],
            "overrideTech": null,
            "globalDirectives": null,
            // Rust ship Worlds are not admitted in W3R.0. Advertising a beam
            // target before it exists would leave the client in an invalid
            // warp transition, so pure-Rust bootstrap Worlds explicitly use
            // the stock client's Nowhere rule for this milestone.
            "beamUpRule": "Nowhere",
            "disableDeathDrops": false,
            "terraformed": false,
            "worldEdgeForceRegions": force_regions,
            "primaryBiome": self.primary_biome,
            "surfaceLiquid": 0,
            "sizeName": "unbound",
            "hueShift": 0.0,
            "skyColoring": {
                "mainColor": ambient,
                "morningColors": [ambient, ambient],
                "dayColors": [ambient, ambient],
                "eveningColors": [ambient, ambient],
                "nightColors": [clear, clear],
                "morningLightColor": ambient,
                "dayLightColor": ambient,
                "eveningLightColor": ambient,
                "nightLightColor": [35, 45, 80, 255]
            },
            "dayLength": 1000.0,
            // The client-side WorldTemplate has no regionData in this phase,
            // so these optional layout generators must be JSON null. An empty
            // object is truthy in Vanilla and would make it attempt to build an
            // invalid BlockNoise/Perlin configuration.
            "blockNoise": null,
            "blendNoise": null,
            "blendSize": 0.0,
            "spaceLayer": layer(self.height as i32 - 1, self.height as i32 - 1),
            "atmosphereLayer": layer(self.surface_height + 1, self.surface_height + 1),
            "surfaceLayer": layer(self.underground_height, self.surface_height),
            "subsurfaceLayer": layer(1, self.underground_height),
            "undergroundLayers": [],
            "coreLayer": layer(0, 0)
        })
    }
}

pub fn preflight_template(snapshot: &RustWorldClientSnapshot, template: &JsonValue) -> Result<()> {
    let info = &snapshot.info;
    let object = template.as_object().context("FLUX-WORLDSTART-0010: WorldTemplate must be an object")?;
    let size = object.get("size").and_then(JsonValue::as_array)
        .context("FLUX-WORLDSTART-0011: WorldTemplate.size must be an array")?;
    if size.len() != 2
        || size[0].as_u64() != Some(u64::from(info.width))
        || size[1].as_u64() != Some(u64::from(info.height))
    {
        bail!("FLUX-WORLDSTART-0012: template geometry differs from authoritative Rust World geometry");
    }
    // Vanilla keeps a dungeon's player start unwrapped
    // (WorldServer::setPlayerStart) and WorldGeometry always wraps x, so
    // only a finite x and an in-range y are required.
    if !info.spawn[0].is_finite()
        || !(0.0..info.height as f32).contains(&info.spawn[1])
    {
        bail!("FLUX-WORLDSTART-0013: spawn {:?} is outside authoritative Rust World geometry {}x{}", info.spawn, info.width, info.height);
    }
    let parameters = object.get("worldParameters").context("FLUX-WORLDSTART-0014: missing worldParameters")?;
    if let Some(parameters) = parameters.as_object() {
        match parameters.get("type").and_then(JsonValue::as_str) {
            Some("FloatingDungeonWorldParameters") => {
                let dungeon = parameters.get("primaryDungeon").and_then(JsonValue::as_str).unwrap_or("");
                if dungeon.trim().is_empty() {
                    bail!("FLUX-WORLDSTART-0015: FloatingDungeonWorldParameters require a registered non-empty primaryDungeon");
                }
            }
            Some("AsteroidsWorldParameters") => {}
            Some("TerrestrialWorldParameters") => {
                if parameters.get("primaryBiome").and_then(JsonValue::as_str).unwrap_or("").trim().is_empty() {
                    bail!("FLUX-WORLDSTART-0016: TerrestrialWorldParameters require primaryBiome");
                }
            }
            Some(other) => bail!("FLUX-WORLDSTART-0017: unsupported WorldParameters type '{other}'"),
            None => bail!("FLUX-WORLDSTART-0018: WorldParameters object has no type"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::w2::{WorldBackend, WorldInfo};

    fn snapshot() -> RustWorldClientSnapshot {
        RustWorldClientSnapshot {
            info: WorldInfo {
                world: "InstanceWorld:test:-:-".into(), backend: WorldBackend::Rust,
                actor_loaded: true, generation: 1, width: 512, height: 256,
                topology: WorldTopology::Cyclic, protected_dungeon_ids: vec![65_534],
                spawn: [256.5, 107.0],
                respawn_in_world: true, clock_scale: 1.0, epoch_time: 0.0,
                loaded_sectors: Vec::new(), persisted_sectors: 0,
            },
            primary_biome: "garden".into(),
            generation: None,
            weather_net_state: Vec::new(),
            sky_net_state: None,
            world_properties: Default::default(),
            dungeon_gravity: std::collections::BTreeMap::new(),
            dungeon_breathable: std::collections::BTreeMap::new(),
            sectors: Vec::new(),
            player_start: None,
        }
    }

    #[test]
    fn generated_template_is_terrestrial_and_has_no_empty_dungeon() {
        let snapshot = snapshot();
        let parameters = ClientWorldParameters::for_snapshot(&snapshot).to_json().unwrap();
        assert_eq!(parameters["type"], "TerrestrialWorldParameters");
        assert!(parameters.get("primaryDungeon").is_none());
        assert!(parameters["blockNoise"].is_null());
        assert!(parameters["blendNoise"].is_null());
    }
}
