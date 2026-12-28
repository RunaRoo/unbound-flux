use super::coordinates::WorldCoordinateModel;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::{Path, PathBuf}};

pub const WORLD_PROFILE_FORMAT: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorldProfileDocument {
    pub world_id: String,
    pub metadata: WorldProfileMetadata,
    pub coordinate_model: WorldCoordinateModel,
    pub dimensions: WorldDimensions,
    pub seed: SeedPolicy,
    pub terrain: TerrainParameters,
    pub caves: CaveParameters,
    pub liquids: LiquidParameters,
    pub universe: UniversePlacementParameters,
    #[serde(default)]
    pub custom: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorldProfileMetadata {
    pub format_version: u32,
    pub display_name: String,
    pub source_asset: String,
    pub description: String,
    #[serde(default)]
    pub mod_origin: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorldDimensions {
    pub width: String,
    pub height: String,
    pub region_size: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SeedPolicy {
    pub mode: SeedMode,
    pub value: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SeedMode {
    VanillaDerived,
    Fixed,
    CoordinateDerived,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TerrainParameters {
    pub generator: String,
    pub generator_version: u32,
    pub surface_height: f64,
    pub surface_amplitude: f64,
    pub horizontal_scale: f64,
    pub vertical_scale: f64,
    pub octaves: u8,
    pub persistence: f64,
    pub lacunarity: f64,
    pub domain_warp: f64,
    pub erosion: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CaveParameters {
    pub enabled: bool,
    pub frequency: f64,
    pub threshold: f64,
    pub octaves: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LiquidParameters {
    pub initial_generation: bool,
    pub simulation: LiquidSimulationMode,
    pub maximum_active_cells_per_tick: u32,
    pub pressure_iterations: u8,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LiquidSimulationMode {
    Disabled,
    VanillaCompat,
    ActiveFrontier,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UniversePlacementParameters {
    pub layout: String,
    pub density: f64,
    pub galaxy_arm_count: u8,
    pub galaxy_core_density: f64,
    pub galaxy_arm_density: f64,
    pub galaxy_radius: String,
}

#[derive(Debug, Clone)]
pub struct LoadedWorldProfile {
    pub path: PathBuf,
    pub document: WorldProfileDocument,
    pub digest_hex: String,
}

impl WorldProfileDocument {
    pub fn validate(&self) -> Result<()> {
        if self.metadata.format_version != WORLD_PROFILE_FORMAT {
            bail!("World profile '{}' uses unsupported format {}", self.world_id, self.metadata.format_version);
        }
        if self.world_id.trim().is_empty() {
            bail!("World profile id cannot be empty");
        }
        let width = parse_positive_i128(&self.dimensions.width, "width")?;
        let height = parse_positive_i128(&self.dimensions.height, "height")?;
        if self.dimensions.region_size == 0 || !self.dimensions.region_size.is_power_of_two() {
            bail!("World profile '{}' regionSize must be a positive power of two", self.world_id);
        }
        if self.coordinate_model.is_vanilla_compatible() {
            i32::try_from(width).context("Vanilla32 World width exceeds i32")?;
            i32::try_from(height).context("Vanilla32 World height exceeds i32")?;
        } else if !cfg!(feature = "128bit") {
            bail!(
                "World profile '{}' selects Extended128 but this binary was not built with --features 128bit",
                self.world_id
            );
        }
        validate_finite_positive(self.terrain.horizontal_scale, "terrain.horizontalScale")?;
        validate_finite_positive(self.terrain.vertical_scale, "terrain.verticalScale")?;
        validate_finite(self.terrain.surface_height, "terrain.surfaceHeight")?;
        validate_finite(self.terrain.surface_amplitude, "terrain.surfaceAmplitude")?;
        validate_range(self.terrain.persistence, 0.0, 1.0, "terrain.persistence")?;
        validate_finite_positive(self.terrain.lacunarity, "terrain.lacunarity")?;
        validate_finite(self.terrain.domain_warp, "terrain.domainWarp")?;
        validate_range(self.terrain.erosion, 0.0, 1.0, "terrain.erosion")?;
        if !(1..=16).contains(&self.terrain.octaves) {
            bail!("terrain.octaves must be between 1 and 16");
        }
        if self.caves.enabled {
            validate_finite_positive(self.caves.frequency, "caves.frequency")?;
            validate_range(self.caves.threshold, -1.0, 1.0, "caves.threshold")?;
            if !(1..=16).contains(&self.caves.octaves) {
                bail!("caves.octaves must be between 1 and 16");
            }
        }
        if self.liquids.maximum_active_cells_per_tick == 0 {
            bail!("liquids.maximumActiveCellsPerTick must be positive");
        }
        if self.liquids.pressure_iterations == 0 || self.liquids.pressure_iterations > 64 {
            bail!("liquids.pressureIterations must be between 1 and 64");
        }
        validate_range(self.universe.density, 0.0, 1.0, "universe.density")?;
        validate_range(self.universe.galaxy_core_density, 0.0, 1.0, "universe.galaxyCoreDensity")?;
        validate_range(self.universe.galaxy_arm_density, 0.0, 1.0, "universe.galaxyArmDensity")?;
        parse_positive_i128(&self.universe.galaxy_radius, "universe.galaxyRadius")?;
        Ok(())
    }
}

pub fn load_profiles(directory: &Path) -> Result<Vec<LoadedWorldProfile>> {
    let mut paths = Vec::new();
    collect_profile_paths(directory, &mut paths)?;
    paths.sort();

    let mut profiles = Vec::with_capacity(paths.len());
    let mut ids = std::collections::BTreeSet::new();
    for path in paths {
        let bytes = fs::read(&path).with_context(|| format!("read WorldGen profile {}", path.display()))?;
        let document: WorldProfileDocument = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse WorldGen profile {}", path.display()))?;
        document.validate().with_context(|| format!("validate WorldGen profile {}", path.display()))?;
        if !ids.insert(document.world_id.clone()) {
            bail!("duplicate WorldGen worldId '{}'", document.world_id);
        }
        let digest_hex = hex_digest(&bytes);
        profiles.push(LoadedWorldProfile { path, document, digest_hex });
    }
    if profiles.is_empty() {
        bail!("WorldGen profile directory {} contains no JSON profiles", directory.display());
    }
    Ok(profiles)
}

fn collect_profile_paths(directory: &Path, output: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(directory)
        .with_context(|| format!("read WorldGen profile directory {}", directory.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            collect_profile_paths(&path, output)?;
        } else if path.extension().and_then(|value| value.to_str()) == Some("json") {
            output.push(path);
        }
    }
    Ok(())
}

pub fn canonical_profiles_digest(profiles: &[LoadedWorldProfile]) -> String {
    let mut hasher = Sha256::new();
    for profile in profiles {
        hasher.update(profile.document.world_id.as_bytes());
        hasher.update([0]);
        hasher.update(profile.digest_hex.as_bytes());
        hasher.update([0xff]);
    }
    format!("{:x}", hasher.finalize())
}

fn parse_positive_i128(value: &str, name: &str) -> Result<i128> {
    let value = value.parse::<i128>().with_context(|| format!("parse {name}"))?;
    if value <= 0 {
        bail!("{name} must be positive");
    }
    Ok(value)
}

fn validate_finite(value: f64, name: &str) -> Result<()> {
    if value.is_finite() { Ok(()) } else { bail!("{name} must be finite") }
}

fn validate_finite_positive(value: f64, name: &str) -> Result<()> {
    validate_finite(value, name)?;
    if value <= 0.0 { bail!("{name} must be positive") }
    Ok(())
}

fn validate_range(value: f64, minimum: f64, maximum: f64, name: &str) -> Result<()> {
    validate_finite(value, name)?;
    if !(minimum..=maximum).contains(&value) {
        bail!("{name} must be between {minimum} and {maximum}");
    }
    Ok(())
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}
