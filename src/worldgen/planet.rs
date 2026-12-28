use super::{
    biome::{validate_parallax_store, BiomeSky},
    biome_placement::{BiomeItem, BiomeItemDistribution, BiomeItemPlacement},
    dungeon_stamp::{
        DungeonBaseTile, DungeonDeferredEntity, DungeonPlacementRejection, DungeonStampAttempt,
        DungeonStampStats, DungeonTileStamp,
    },
    microdungeon::MicroDungeonFactory,
    perlin::Perlin,
    random::{self, StaticPart},
    BiomeDefinition, CompiledTerrainSelector, ResolvedTerrestrialDefinition, TerrestrialDatabase,
    TerrainSelectorFactory, TerrainSelectorParameters, WorldgenDatabases,
};
use crate::{
    assets::star_json::StarJsonExt,
    config::EngineConfig,
    entity::{build_plant_authority, build_plant_wire_entity, BiomePlacementMode, ObjectAnchor},
    game::{DungeonId, EntityId, SectorPos, TilePos, Vec2, WorldGeometry, WORLD_SECTOR_SIZE},
    item::{compile_object_placement_orientations, ObjectPlacementOrientation},
    root::{
        gameplay::{
            BIOME1_MATERIAL_ID, BIOME5_MATERIAL_ID, BIOME_MATERIAL_ID, BIOME_MOD_ID,
            UNDERGROUND_BIOME_MOD_ID,
        },
        CollisionKind, GameplayDatabases, RustRoot, BOUNDARY_MATERIAL_ID, EMPTY_MATERIAL_ID,
        FIRST_META_MATERIAL_ID, NO_MOD_ID, NULL_MATERIAL_ID,
    },
    world::{
        tile_protocol::TileLayer,
        w2::{
        repository::RustWorldMetadata,
        sector::{CompactSector, DenseTile, LiquidState, TILES_PER_SECTOR},
        types::WorldTopology,
        },
    },
};
use smallvec::{smallvec, SmallVec};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map as JsonMap, Value as JsonValue};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::Path,
    sync::Arc,
};

#[path = "floating_world.rs"]
pub mod floating;

#[path = "terraform.rs"]
pub mod terraform;

#[path = "ship_world.rs"]
pub mod ship;

pub const GENERATOR_CONTRACT: &str = "lunatic-terrestrial-vanilla-worldgen-v8-object-database-0353";
const GENERATED_SECTOR_LEVEL: u8 = 5;
const LOADED_SECTOR_LEVEL: u8 = 1;
pub const MAX_GENERATED_CREATURES: usize = 256;
pub const MAX_DUNGEON_DEFERRED_ENTITIES: usize = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PlantPlacementRejection {
    PositionOutOfBounds,
    RootOutOfBounds,
    DungeonRegion,
    PrimarySpaceSolid,
    PrimaryRootNotConnectable,
    ExistingPlant,
    ObjectSpace,
    NonAdjustmentSpaceSolid,
    RootNotConnectable,
}

impl PlantPlacementRejection {
    const fn name(self) -> &'static str {
        match self {
            Self::PositionOutOfBounds => "position-out-of-bounds",
            Self::RootOutOfBounds => "primary-root-out-of-bounds",
            Self::DungeonRegion => "dungeon-region",
            Self::PrimarySpaceSolid => "primary-space-solid",
            Self::PrimaryRootNotConnectable => "primary-root-not-connectable",
            Self::ExistingPlant => "existing-plant",
            Self::ObjectSpace => "object-space",
            Self::NonAdjustmentSpaceSolid => "non-adjustment-space-solid",
            Self::RootNotConnectable => "root-not-connectable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlantPlacementOutcome {
    Placed,
    Rejected(PlantPlacementRejection),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct PlanetBootstrapProfile {
    pub format_version: u32,
    pub display_name: String,
    pub world_id: String,
    pub coordinate: [i32; 4],
    pub system_name: String,
    pub terrestrial_type: String,
    pub planet_size: String,
    pub seed: u64,
    pub export_manifest: String,
}

impl PlanetBootstrapProfile {
    /// Test fixture only. Vanilla has no startup/development World
    /// (UniverseServer creates every World on demand), so production code never
    /// reads, writes or generates a development profile.
    #[cfg(test)]
    pub fn development_default() -> Self {
        Self {
            format_version: 1,
            display_name: "Ani".to_owned(),
            world_id: "CelestialWorld:17:29:-11:3".to_owned(),
            coordinate: [17, 29, -11, 3],
            system_name: "Ani System".to_owned(),
            terrestrial_type: "garden".to_owned(),
            planet_size: "small".to_owned(),
            seed: 4_704_108_147_901_732_113,
            export_manifest: "reports/Ani-v23.worldgen.json".to_owned(),
        }
    }


    pub fn validate(&self) -> Result<()> {
        if self.format_version != 1 {
            bail!("unsupported development World profile format {}", self.format_version);
        }
        for (field, value) in [
            ("display-name", self.display_name.as_str()),
            ("world-id", self.world_id.as_str()),
            ("system-name", self.system_name.as_str()),
            ("terrestrial-type", self.terrestrial_type.as_str()),
            ("planet-size", self.planet_size.as_str()),
        ] {
            if value.trim().is_empty() {
                bail!("development World profile {field} cannot be empty");
            }
        }
        let expected = format!(
            "CelestialWorld:{}:{}:{}:{}",
            self.coordinate[0], self.coordinate[1], self.coordinate[2], self.coordinate[3]
        );
        // Satellites keep their parent planet orbit in `coordinate`.
        let satellite = self.world_id.strip_prefix(expected.as_str())
            .and_then(|rest| rest.strip_prefix(':')).is_some_and(|orbit| orbit.parse::<i32>().is_ok_and(|o| o > 0));
        if self.world_id != expected && !satellite {
            bail!(
                "development World profile world-id '{}' does not match coordinate '{}'; expected '{}'",
                self.world_id,
                self.coordinate.iter().map(i32::to_string).collect::<Vec<_>>().join(":"),
                expected
            );
        }
        if self.coordinate[3] <= 0 {
            bail!("development planet orbit must be positive");
        }
        Ok(())
    }
}


#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedManifest {
    pub root: u64,
    pub threat: u64,
    pub gravity: u64,
    pub day_length: u64,
    pub surface_biome: u64,
    pub sky: u64,
    pub layout: u64,
    pub layers: BTreeMap<String, u64>,
}

impl SeedManifest {
    fn from_root(root: u64, layer_names: &[String]) -> Self {
        let layers = layer_names
            .iter()
            .map(|name| (name.clone(), root))
            .collect();
        Self {
            root,
            threat: random::static_u64(&[random::StaticPart::U64(root), random::StaticPart::Str("ThreatLevel")]),
            gravity: random::static_u64(&[random::StaticPart::U64(root), random::StaticPart::Str("WorldGravity")]),
            day_length: random::static_u64(&[random::StaticPart::U64(root), random::StaticPart::Str("DayLength")]),
            surface_biome: random::static_u64(&[random::StaticPart::U64(root), random::StaticPart::Str("SurfaceBiomeSeed")]),
            sky: random::static_u64(&[random::StaticPart::U64(root), random::StaticPart::Str("SkySeed")]),
            layout: root,
            layers,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayerManifest {
    pub name: String,
    pub minimum_height: i32,
    pub base_height: i32,
    pub offset: i32,
    pub boundaries: Vec<i32>,
    pub region_names: Vec<String>,
    pub biomes: Vec<String>,
    pub dungeons: Vec<String>,
}


const fn default_dungeon_id() -> u16 { DungeonId::NONE.0 }

const fn dungeon_reservation_state_consistent(placed: bool, dungeon_id: u16) -> bool {
    placed == (dungeon_id != DungeonId::NONE.0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DungeonReservationManifest {
    pub name: String,
    pub layer: String,
    pub base_height: i32,
    pub anchor_x: i32,
    pub x_variance: i32,
    pub seed: u64,
    #[serde(default = "default_dungeon_id")]
    pub dungeon_id: u16,
    #[serde(default)]
    pub actual_anchor: [i32; 2],
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub placed_parts: usize,
    #[serde(default)]
    pub stamped_tiles: usize,
    #[serde(default)]
    pub deferred_entities: usize,
    #[serde(default)]
    pub bounding_boxes: Vec<[i32; 4]>,
    #[serde(default)]
    pub modified_tiles: usize,
    #[serde(default)]
    pub horizontal_span: u32,
    #[serde(default)]
    pub vertical_span: u32,
    #[serde(default)]
    pub placement_attempts: u32,
    #[serde(default)]
    pub placed: bool,
    #[serde(default)]
    pub failure_code: Option<String>,
    #[serde(default)]
    pub failure_part: Option<String>,
    #[serde(default)]
    pub failure_local_position: Option<[i32; 2]>,
    #[serde(default)]
    pub failure_position: Option<[i32; 2]>,
    #[serde(default)]
    pub failure_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlantDistributionManifest {
    pub biome_index: u8,
    pub biome_name: String,
    pub underground: bool,
    pub config: JsonValue,
    pub seed: u64,
    pub hue_shift: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedPlantDescriptor {
    pub distribution_index: u32,
    pub position: [i32; 2],
    #[serde(default)]
    pub selection_position: Option<[i32; 2]>,
    /// Dungeon `biometree` is Vanilla's `surfacePlaceables.firstTreeType()`
    /// rather than `itemToPlace(position)`. Persist that distinction so the
    /// runtime reconstructs the same primary TreeVariant.
    #[serde(default)]
    pub force_first_tree: bool,
    pub seed: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedObjectDescriptor {
    pub object_name: String,
    #[serde(default = "default_json_object")]
    pub parameters: JsonValue,
    pub position: [i32; 2],
    /// Starbound Direction: Left = 0, Right = 1.
    pub direction: u8,
    pub orientation_index: u32,
    pub seed: u64,
    #[serde(default)]
    pub source: String,
}

fn default_json_object() -> JsonValue { JsonValue::Object(JsonMap::new()) }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedCreatureDescriptor {
    pub spawn_type: String,
    pub monster_type: String,
    pub position: [f32; 2],
    pub seed: u64,
    pub parameters: JsonValue,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldGenerationManifest {
    pub format_version: u32,
    pub generator_contract: String,
    pub world_id: String,
    pub display_name: String,
    pub system_name: String,
    pub coordinate: [i32; 4],
    pub asset_digest: String,
    pub terrestrial_type: String,
    pub planet_size: String,
    pub world_size: [u32; 2],
    pub primary_biome: String,
    pub threat_level: f32,
    pub gravity: f32,
    pub day_length: f32,
    pub hue_shift: f32,
    pub surface_liquid: u8,
    pub spawn: [f32; 2],
    pub seeds: SeedManifest,
    pub layers: Vec<LayerManifest>,
    pub selected_dungeons: Vec<String>,
    #[serde(default)]
    pub dungeon_reservations: Vec<DungeonReservationManifest>,
    #[serde(default)]
    pub dungeon_stamp_stats: Vec<DungeonStampStats>,
    #[serde(default)]
    pub dungeon_deferred_entities: Vec<DungeonDeferredEntity>,
    #[serde(default)]
    pub plant_distributions: Vec<PlantDistributionManifest>,
    #[serde(default)]
    pub generated_plants: Vec<GeneratedPlantDescriptor>,
    #[serde(default)]
    pub generated_objects: Vec<GeneratedObjectDescriptor>,
    #[serde(default)]
    pub generated_creatures: Vec<GeneratedCreatureDescriptor>,
    #[serde(default)]
    pub farmable_crop_inspection: Option<crate::diagnostics::inspectors::farmable_crop_placing::FarmableCropPlacingInspection>,
    #[serde(default)]
    pub stage_hashes: BTreeMap<String, String>,
    pub terrain_hash: String,
    pub client_world_parameters: JsonValue,
    pub celestial_parameters: JsonValue,
    pub sky_parameters: JsonValue,
    #[serde(default)]
    pub region_data: JsonValue,
    /// WorldServer `m_centralStructure` (`WorldStructure::store`), anchored
    /// in the World; null when the World has none (only ship Worlds do).
    #[serde(default)]
    pub central_structure: JsonValue,
    /// Terraformer / microformer layout changes, in order (replayed on the
    /// generated layout by `TerraformLayout::rebuild`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terraform_edits: Vec<terraform::TerraformEdit>,
}

impl WorldGenerationManifest {
    pub fn validate(&self) -> Result<()> {
        if self.format_version != 1 {
            bail!("unsupported World generation manifest format {}", self.format_version);
        }
        if self.generator_contract.trim().is_empty() {
            bail!("World generation manifest generatorContract cannot be empty");
        }
        if self.world_size[0] == 0 || self.world_size[1] == 0 {
            bail!("World generation manifest size must be non-zero");
        }
        if self.display_name.trim().is_empty() || self.primary_biome.trim().is_empty() {
            bail!("World generation manifest displayName and primaryBiome cannot be empty");
        }
        if let Some(finalize_hash) = self.stage_hashes.get("Finalize") {
            if finalize_hash != &self.terrain_hash {
                bail!(
                    "World generation manifest Finalize hash '{}' does not match terrainHash '{}'",
                    finalize_hash,
                    self.terrain_hash
                );
            }
        }
        if !self.threat_level.is_finite()
            || !self.gravity.is_finite()
            || !self.day_length.is_finite()
            || self.day_length <= 0.0
        {
            bail!("World generation manifest physical parameters must be finite");
        }
        validate_client_region_data(&self.region_data)?;
        if self.generated_creatures.len() > MAX_GENERATED_CREATURES {
            bail!(
                "World generation manifest contains {} creatures, exceeding safety limit {}",
                self.generated_creatures.len(),
                MAX_GENERATED_CREATURES
            );
        }
        if self.dungeon_deferred_entities.len() > MAX_DUNGEON_DEFERRED_ENTITIES {
            bail!(
                "World generation manifest contains {} deferred dungeon entities, exceeding safety limit {}",
                self.dungeon_deferred_entities.len(),
                MAX_DUNGEON_DEFERRED_ENTITIES
            );
        }
        for (index, plant) in self.generated_plants.iter().enumerate() {
            if plant.distribution_index as usize >= self.plant_distributions.len() {
                bail!(
                    "generated Plant {index} references distribution {} but only {} exist",
                    plant.distribution_index,
                    self.plant_distributions.len()
                );
            }
            if plant.position[0] < 0
                || plant.position[0] >= self.world_size[0] as i32
                || plant.position[1] < 0
                || plant.position[1] >= self.world_size[1] as i32
            {
                bail!("generated Plant {index} is outside World bounds");
            }
        }
        for (index, object) in self.generated_objects.iter().enumerate() {
            if object.object_name.trim().is_empty() {
                bail!("generated Object {index} has an empty objectName");
            }
            if !object.parameters.is_object() {
                bail!("generated Object {index} parameters must be an object");
            }
            if object.direction > 1 {
                bail!("generated Object {index} has invalid Direction {}", object.direction);
            }
            if object.position[0] < 0
                || object.position[0] >= self.world_size[0] as i32
                || object.position[1] < 0
                || object.position[1] >= self.world_size[1] as i32
            {
                bail!("generated Object {index} is outside World bounds");
            }
        }
        for (index, creature) in self.generated_creatures.iter().enumerate() {
            if creature.spawn_type.trim().is_empty() || creature.monster_type.trim().is_empty() {
                bail!("generated creature {index} has an empty spawn or Monster type");
            }
            if !creature.position[0].is_finite() || !creature.position[1].is_finite() {
                bail!("generated creature {index} has a non-finite position");
            }
        }
        for reservation in &self.dungeon_reservations {
            if reservation.name.trim().is_empty() || reservation.layer.trim().is_empty() {
                bail!("World generation manifest contains an unnamed dungeon reservation");
            }
            if reservation.anchor_x < 0 || reservation.anchor_x >= self.world_size[0] as i32 {
                bail!(
                    "World generation manifest dungeon '{}' anchor {} is outside World width {}",
                    reservation.name,
                    reservation.anchor_x,
                    self.world_size[0]
                );
            }
            if !dungeon_reservation_state_consistent(reservation.placed, reservation.dungeon_id) {
                bail!(
                    "World generation manifest dungeon '{}' has inconsistent placed={} and dungeonId={}",
                    reservation.name,
                    reservation.placed,
                    reservation.dungeon_id
                );
            }
            if reservation.placed && reservation.placement_attempts == 0 {
                bail!(
                    "World generation manifest dungeon '{}' was placed without a recorded attempt",
                    reservation.name
                );
            }
            if !reservation.placed && reservation.failure_reason.is_none() {
                bail!(
                    "World generation manifest skipped dungeon '{}' has no failure reason",
                    reservation.name
                );
            }
            if reservation.placed
                && (reservation.failure_code.is_some()
                    || reservation.failure_part.is_some()
                    || reservation.failure_local_position.is_some()
                    || reservation.failure_position.is_some()
                    || reservation.failure_reason.is_some())
            {
                bail!(
                    "World generation manifest placed dungeon '{}' retains rejection metadata",
                    reservation.name
                );
            }
            if reservation.dungeon_id != DungeonId::NONE.0 {
                if reservation.actual_anchor[0] < 0
                    || reservation.actual_anchor[0] >= self.world_size[0] as i32
                    || reservation.actual_anchor[1] < 0
                    || reservation.actual_anchor[1] >= self.world_size[1] as i32
                {
                    bail!(
                        "World generation manifest dungeon '{}' actual anchor {:?} is outside World {:?}",
                        reservation.name,
                        reservation.actual_anchor,
                        self.world_size
                    );
                }
            }
        }
        Ok(())
    }

    /// Normalize pre-v0.23.1 client-facing stores without touching terrain,
    /// seeds, sector bytes, or authoritative gameplay state. The v0.23.0
    /// generator accidentally serialized ParallaxLayer::repeat as JSON bools;
    /// Vanilla stores Vec2B as integer bytes through jsonFromVec2B().
    pub fn normalize_client_stores(&mut self) -> Result<bool> {
        let changed = normalize_client_region_data(&mut self.region_data)?;
        validate_client_region_data(&self.region_data)?;
        Ok(changed)
    }

    pub fn validate_profile(&self, profile: &PlanetBootstrapProfile) -> Result<()> {
        let expected = [
            ("world id", self.world_id.as_str(), profile.world_id.as_str()),
            ("display name", self.display_name.as_str(), profile.display_name.as_str()),
            ("system name", self.system_name.as_str(), profile.system_name.as_str()),
            ("terrestrial type", self.terrestrial_type.as_str(), profile.terrestrial_type.as_str()),
            ("planet size", self.planet_size.as_str(), profile.planet_size.as_str()),
        ];
        for (field, stored, configured) in expected {
            if stored != configured {
                bail!(
                    "existing World generation manifest {field} '{}' does not match development profile '{}'",
                    stored,
                    configured
                );
            }
        }
        if self.coordinate != profile.coordinate {
            bail!(
                "existing World generation coordinate {:?} does not match development profile {:?}",
                self.coordinate,
                profile.coordinate
            );
        }
        if self.seeds.root != profile.seed {
            bail!(
                "existing World generation root seed {} does not match development profile {}",
                self.seeds.root,
                profile.seed
            );
        }
        Ok(())
    }
}

fn normalize_client_region_data(region_data: &mut JsonValue) -> Result<bool> {
    if region_data.is_null() {
        return Ok(false);
    }
    let object = region_data
        .as_object_mut()
        .context("WorldLayout regionData must be an object or null")?;
    let biomes = object
        .get_mut("biomes")
        .and_then(JsonValue::as_array_mut)
        .context("WorldLayout regionData.biomes must be an array")?;
    let mut changed = false;
    for (biome_index, biome) in biomes.iter_mut().enumerate() {
        let biome = biome
            .as_object_mut()
            .with_context(|| format!("WorldLayout regionData.biomes[{biome_index}] must be an object"))?;
        let Some(parallax) = biome.get_mut("parallax") else {
            continue;
        };
        if parallax.is_null() {
            continue;
        }
        {
            let layers = parallax
                .get_mut("layers")
                .and_then(JsonValue::as_array_mut)
                .with_context(|| format!("WorldLayout regionData.biomes[{biome_index}].parallax.layers must be an array"))?;
            for (layer_index, layer) in layers.iter_mut().enumerate() {
                let layer = layer.as_object_mut().with_context(|| {
                    format!("WorldLayout regionData.biomes[{biome_index}].parallax.layers[{layer_index}] must be an object")
                })?;
                let repeat = layer
                    .get_mut("repeat")
                    .and_then(JsonValue::as_array_mut)
                    .with_context(|| {
                        format!("WorldLayout regionData.biomes[{biome_index}].parallax.layers[{layer_index}].repeat must be an array")
                    })?;
                if repeat.len() != 2 {
                    bail!(
                        "WorldLayout regionData.biomes[{biome_index}].parallax.layers[{layer_index}].repeat must contain exactly two values"
                    );
                }
                for value in repeat {
                    let replacement = match value {
                        JsonValue::Bool(component) => Some(u8::from(*component)),
                        _ => None,
                    };
                    if let Some(component) = replacement {
                        *value = json!(component);
                        changed = true;
                    }
                }
            }
        }
        validate_parallax_store(
            parallax,
            &format!("WorldLayout regionData.biomes[{biome_index}].parallax"),
        )?;
    }
    Ok(changed)
}

fn validate_client_region_data(region_data: &JsonValue) -> Result<()> {
    if region_data.is_null() {
        return Ok(());
    }
    let object = region_data
        .as_object()
        .context("WorldLayout regionData must be an object or null")?;
    let biomes = object
        .get("biomes")
        .and_then(JsonValue::as_array)
        .context("WorldLayout regionData.biomes must be an array")?;
    for (biome_index, biome) in biomes.iter().enumerate() {
        let biome = biome
            .as_object()
            .with_context(|| format!("WorldLayout regionData.biomes[{biome_index}] must be an object"))?;
        if let Some(parallax) = biome.get("parallax").filter(|value| !value.is_null()) {
            validate_parallax_store(
                parallax,
                &format!("WorldLayout regionData.biomes[{biome_index}].parallax"),
            )?;
        }
    }
    Ok(())
}

pub struct GeneratedPlanet {
    pub metadata: RustWorldMetadata,
    pub sector_count: usize,
    pub manifest: WorldGenerationManifest,
}

struct TerrestrialWorldPlan {
    profile: PlanetBootstrapProfile,
    definition: ResolvedTerrestrialDefinition,
    threat_level: f32,
    gravity: f32,
    day_length: f32,
    primary_biome: Arc<BiomeDefinition>,
    surface_hue_shift: f32,
    surface_liquid: u8,
    layers: Vec<LayerPlan>,
    seeds: SeedManifest,
    client_world_parameters: JsonValue,
    celestial_parameters: JsonValue,
    sky_parameters: JsonValue,
    player_start_search_regions: Vec<[i32; 4]>,
    player_start_search_tries: i32,
    player_start_free_blocks_radius: i32,
    player_start_free_blocks_height: i32,
    region_data: JsonValue,
    /// WorldLayout m_biomes / m_terrainSelectors: kept so terraforming can
    /// register new ones in the same order Vanilla does.
    layout_registry: LayoutRegistry,
    region_blending: f32,
    block_noise: Option<BlockNoise>,
    blend_noise: Option<Perlin>,
    biome_transition_threshold: f32,
    surface_cave_attenuation_dist: f32,
    surface_cave_attenuation_factor: f32,
    custom_terrain_blend_size: f32,
    custom_terrain_blend_weight: f32,
}

#[derive(Default)]
struct LayoutRegistry {
    biomes: Vec<Arc<BiomeDefinition>>,
    terrain_selectors: Vec<JsonValue>,
}

impl LayoutRegistry {
    fn register_biome(&mut self, biome: Arc<BiomeDefinition>) -> Result<u8> {
        let index = u8::try_from(self.biomes.len().saturating_add(1))
            .context("generated planet exceeds Vanilla u8 biome index capacity")?;
        self.biomes.push(biome);
        Ok(index)
    }

    fn register_selector(&mut self, selector: &CompiledTerrainSelector) -> Result<u32> {
        let index = u32::try_from(self.terrain_selectors.len().saturating_add(1))
            .context("WorldLayout terrain selector index exceeds u32")?;
        self.terrain_selectors.push(selector.store().clone());
        Ok(index)
    }
}

struct LayerPlan {
    name: String,
    minimum_height: i32,
    base_height: i32,
    offset: i32,
    boundaries: Vec<i32>,
    cells: Vec<Arc<RegionPlan>>,
    primary_region: Arc<RegionPlan>,
    primary_sub_region: Arc<RegionPlan>,
    secondary_regions: Vec<Arc<RegionPlan>>,
    secondary_sub_regions: Vec<Arc<RegionPlan>>,
    secondary_region_size_range: [f32; 2],
    sub_region_size_range: [f32; 2],
    dungeons: Vec<String>,
    dungeon_x_variance: i32,
}

#[derive(Clone)]
struct RegionPlan {
    name: String,
    terrain_name: String,
    foreground_cave_name: String,
    background_cave_name: String,
    sub_block_name: String,
    foreground_ore_name: String,
    background_ore_name: String,
    biome: Arc<BiomeDefinition>,
    terrain: CompiledTerrainSelector,
    foreground_cave: CompiledTerrainSelector,
    background_cave: CompiledTerrainSelector,
    sub_blocks: Vec<CompiledTerrainSelector>,
    foreground_ores: Vec<CompiledTerrainSelector>,
    background_ores: Vec<CompiledTerrainSelector>,
    terrain_selector_index: u32,
    foreground_cave_selector_index: u32,
    background_cave_selector_index: u32,
    sub_block_selector_indexes: Vec<u32>,
    foreground_ore_selector_indexes: Vec<u32>,
    background_ore_selector_indexes: Vec<u32>,
    cave_liquid: u8,
    cave_liquid_seed_density: f32,
    ocean_liquid: u8,
    ocean_liquid_level: i32,
    enclose_liquids: bool,
    fill_microdungeons: bool,
    biome_index: u8,
    environment_biome_index: u8,
}

/// Vanilla `TerrestrialWorldParameters::TerrestrialRegion`: what was chosen.
#[derive(Clone, Debug)]
struct RegionChoice {
    name: String,
    biome_name: String,
    terrain_name: String,
    foreground_cave_name: String,
    background_cave_name: String,
    sub_block_name: String,
    foreground_ore_name: String,
    background_ore_name: String,
    cave_liquid: u8,
    cave_liquid_seed_density: f32,
    ocean_liquid: u8,
    ocean_liquid_level: i32,
    enclose_liquids: bool,
    fill_microdungeons: bool,
}

/// Vanilla `TerrestrialWorldParameters::TerrestrialLayer`.
#[derive(Clone, Debug)]
struct LayerChoice {
    name: String,
    minimum_height: i32,
    base_height: i32,
    primary_region: RegionChoice,
    primary_sub_region: RegionChoice,
    secondary_regions: Vec<RegionChoice>,
    secondary_sub_regions: Vec<RegionChoice>,
    secondary_region_size_range: [f32; 2],
    sub_region_size_range: [f32; 2],
    dungeons: Vec<String>,
    dungeon_x_variance: i32,
}

#[derive(Clone, Copy)]
struct GeneratedBlock {
    foreground: u16,
    background: u16,
    foreground_mod: u16,
    background_mod: u16,
    foreground_hue: u8,
    background_hue: u8,
    foreground_mod_hue: u8,
    background_mod_hue: u8,
    collision: u8,
    biome_index: u8,
    environment_biome_index: u8,
    biome_transition: bool,
    terrain: bool,
    foreground_cave: bool,
    background_cave: bool,
    liquid: Option<LiquidState>,
}

impl GeneratedBlock {
    fn empty() -> Self { Self { foreground: EMPTY_MATERIAL_ID, background: EMPTY_MATERIAL_ID,
        foreground_mod: NO_MOD_ID, background_mod: NO_MOD_ID, foreground_hue: 0, background_hue: 0,
        foreground_mod_hue: 0, background_mod_hue: 0, collision: 1, biome_index: 0,
        environment_biome_index: 0, biome_transition: false, terrain: false,
        foreground_cave: false, background_cave: false, liquid: None } }
}

#[derive(Clone, Copy)]
struct PopulationSurface {
    y: i32,
    biome_index: u8,
}

/// Generation-time tile array used to preserve Vanilla's four sector stages:
/// BaseTiles, MicroDungeons, CaveLiquid, and Finalize.  The previous Rust path
/// saved each sector immediately, which made the CaveLiquid flood fill and the
/// neighbour-sensitive Finalize pass impossible to translate faithfully.
struct GenerationTileArray {
    width: i32,
    height: i32,
    sectors_x: i32,
    sectors_y: i32,
    sectors: Vec<CompactSector>,
    block_flags: Vec<u8>,
}

impl GenerationTileArray {
    fn new(width: i32, height: i32) -> Self {
        let sectors_x = (width + WORLD_SECTOR_SIZE - 1) / WORLD_SECTOR_SIZE;
        let sectors_y = (height + WORLD_SECTOR_SIZE - 1) / WORLD_SECTOR_SIZE;
        let mut sectors = Vec::with_capacity((sectors_x * sectors_y) as usize);
        for sector_y in 0..sectors_y {
            for sector_x in 0..sectors_x {
                let mut sector = CompactSector::new(SectorPos::new(sector_x, sector_y));
                sector.generation_level = GENERATED_SECTOR_LEVEL;
                sector.load_level = LOADED_SECTOR_LEVEL;
                sectors.push(sector);
            }
        }
        Self {
            width,
            height,
            sectors_x,
            sectors_y,
            sectors,
            block_flags: vec![0; (width as usize * height as usize * 3).div_ceil(8)],
        }
    }

    fn wrap_x(&self, x: i32) -> i32 {
        x.rem_euclid(self.width)
    }

    fn slot(&self, x: i32, y: i32) -> Option<(usize, u16)> {
        if !(0..self.height).contains(&y) {
            return None;
        }
        let x = self.wrap_x(x);
        let sector_x = x / WORLD_SECTOR_SIZE;
        let sector_y = y / WORLD_SECTOR_SIZE;
        let sector_index = (sector_y * self.sectors_x + sector_x) as usize;
        let local_x = x % WORLD_SECTOR_SIZE;
        let local_y = y % WORLD_SECTOR_SIZE;
        let tile_index = (local_y * WORLD_SECTOR_SIZE + local_x) as u16;
        Some((sector_index, tile_index))
    }

    fn tile(&self, x: i32, y: i32) -> Option<DenseTile> {
        let (sector, tile) = self.slot(x, y)?;
        self.sectors.get(sector)?.tiles.get(tile as usize).copied()
    }

    fn tile_mut(&mut self, x: i32, y: i32) -> Option<&mut DenseTile> {
        let (sector, tile) = self.slot(x, y)?;
        self.sectors.get_mut(sector)?.tiles.get_mut(tile as usize)
    }

    fn liquid(&self, x: i32, y: i32) -> Option<LiquidState> {
        let (sector, tile) = self.slot(x, y)?;
        self.sectors.get(sector)?.liquid(tile)
    }

    fn set_liquid(&mut self, x: i32, y: i32, liquid: Option<LiquidState>) -> Result<()> {
        let (sector, tile) = self
            .slot(x, y)
            .with_context(|| format!("tile ({x}, {y}) is outside the generation array"))?;
        self.sectors[sector].set_liquid(tile, liquid)
    }

    fn block_flag_index(&self, x: i32, y: i32) -> Option<usize> {
        if !(0..self.height).contains(&y) {
            return None;
        }
        Some((y * self.width + self.wrap_x(x)) as usize)
    }

    fn block_flags(&self, x: i32, y: i32) -> Option<(bool, bool, bool)> {
        let bit = self.block_flag_index(x, y)? * 3;
        let byte = bit / 8; let shift = bit % 8;
        let pair = u16::from(*self.block_flags.get(byte)?)
            | (u16::from(self.block_flags.get(byte + 1).copied().unwrap_or(0)) << 8);
        let value = (pair >> shift) & 7;
        Some((value & 1 != 0, value & 2 != 0, value & 4 != 0))
    }

    fn set_block_flags(&mut self, index: usize, value: u8) {
        let bit = index * 3; let byte = bit / 8; let shift = bit % 8;
        let pair = u16::from(self.block_flags[byte])
            | (u16::from(self.block_flags.get(byte + 1).copied().unwrap_or(0)) << 8);
        let pair = (pair & !(7 << shift)) | (u16::from(value & 7) << shift);
        self.block_flags[byte] = pair as u8;
        if shift > 5 { self.block_flags[byte + 1] = (pair >> 8) as u8; }
    }

    fn sector_bounds(&self, sector_x: i32, sector_y: i32) -> (i32, i32, i32, i32) {
        let x_min = sector_x * WORLD_SECTOR_SIZE;
        let y_min = sector_y * WORLD_SECTOR_SIZE;
        (
            x_min,
            (x_min + WORLD_SECTOR_SIZE).min(self.width),
            y_min,
            (y_min + WORLD_SECTOR_SIZE).min(self.height),
        )
    }
}

#[derive(Debug, Clone)]
struct CustomTerrainRegion {
    vertices: Vec<[i32; 2]>,
    bounds: [i32; 4],
    solid: bool,
}

#[derive(Default)]
struct DungeonGenerationPlan {
    tiles: BTreeMap<TilePos, DungeonTileStamp>,
    reservations: Vec<DungeonReservationManifest>,
    stats: Vec<DungeonStampStats>,
    deferred_entities: Vec<DungeonDeferredEntity>,
    protected_ids: BTreeSet<u16>,
    custom_terrain_regions: Vec<CustomTerrainRegion>,
}

/// Vanilla `generateTerrestrialWorldParameters(typeName, sizeName, seed)`:
/// the TerrestrialWorldParameters diskStore (with `"type"`) of the World
/// Flux would generate for this body. `orbit` is the planet orbit (> 0).
pub fn terrestrial_world_parameters(root: &Arc<RustRoot>, type_name: &str, size_name: &str, seed: u64, location: [i32; 3], orbit: i32) -> Result<JsonValue> {
    let world_id = format!("CelestialWorld:{}:{}:{}:{}", location[0], location[1], location[2], orbit.max(1));
    let profile = PlanetBootstrapProfile {
        format_version: 1,
        display_name: world_id.clone(),
        world_id,
        coordinate: [location[0], location[1], location[2], orbit.max(1)],
        system_name: "celestial".to_owned(),
        terrestrial_type: type_name.to_owned(),
        planet_size: size_name.to_owned(),
        seed,
        export_manifest: String::new(),
    };
    Ok(choose_terrestrial_parameters(&profile, root)?.client_world_parameters)
}

/// Vanilla `WorldTemplate` + `WorldLayout::buildAsteroidsLayout` for an
/// asteroid field: an empty layer at 0, the asteroid region from
/// `asteroidBottomLevel` and an empty layer again from `asteroidTopLevel`,
/// all regions built with the world seed (the terrain from a RandomSource
/// pick of `/asteroids_worlds.config:terrains`), blockNoise from the config,
/// player starts searched inside the belt. `visitable` is the body's
/// AsteroidsWorldParameters.
pub fn generate_asteroids_world<F>(
    root: &Arc<RustRoot>,
    world_key: &str,
    coordinate: [i32; 4],
    display_name: &str,
    seed: u64,
    visitable: &JsonValue,
    engine: &EngineConfig,
    save_sector: F,
) -> Result<GeneratedPlanet>
where
    F: Fn(&CompactSector) -> Result<()> + Sync,
{
    let plan = TerrestrialWorldPlan::asteroids(root, world_key, coordinate, display_name, seed, visitable)?;
    plan.generate(root, engine, save_sector)
}

impl TerrestrialWorldPlan {
    fn asteroids(root: &Arc<RustRoot>, world_key: &str, coordinate: [i32; 4], display_name: &str, seed: u64, visitable: &JsonValue) -> Result<Self> {
        let config = root.assets().read_json("/asteroids_worlds.config")?;
        let size = visitable.get("worldSize").and_then(JsonValue::as_array).context("asteroids worldSize")?;
        let world_size = [size[0].as_u64().unwrap_or(0) as u32, size.get(1).and_then(JsonValue::as_u64).unwrap_or(0) as u32];
        if world_size[0] == 0 || world_size[1] == 0 { bail!("asteroid field has an empty worldSize"); }
        let threat_level = visitable.get("threatLevel").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
        let gravity = visitable.get("gravity").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
        let biome_name = visitable.get("asteroidBiome").and_then(JsonValue::as_str).context("asteroidBiome")?.to_owned();
        let top = visitable.get("asteroidTopLevel").and_then(JsonValue::as_i64).context("asteroidTopLevel")? as i32;
        let bottom = visitable.get("asteroidBottomLevel").and_then(JsonValue::as_i64).context("asteroidBottomLevel")? as i32;
        let blend = visitable.get("blendSize").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;

        // RandomSource randSource(seed); randFrom(terrains).
        let terrains = config.get("terrains").and_then(JsonValue::as_array).context("asteroids terrains")?;
        let mut rand = random::RandomSource::new(seed);
        let terrain = terrains.get(rand.u64_range(0, terrains.len().saturating_sub(1) as u64) as usize).context("asteroids terrains empty")?.clone();
        let empty = config.get("emptyTerrain").cloned().context("asteroids emptyTerrain")?;
        let region_config = |t: &JsonValue| -> JsonMap<String, JsonValue> {
            let s = |k: &str| t.get(k).cloned().unwrap_or(JsonValue::Null);
            let mut map = JsonMap::new();
            map.insert("biome".into(), json!([[f32::MIN, [biome_name.clone()]]]));
            map.insert("blockSelector".into(), json!([s("terrainSelector")]));
            map.insert("fgCaveSelector".into(), json!([s("caveSelector")]));
            map.insert("bgCaveSelector".into(), json!([s("bgCaveSelector")]));
            map.insert("subBlockSelector".into(), json!([s("subBlockSelector")]));
            map.insert("fgOreSelector".into(), json!([s("oreSelector")]));
            map.insert("bgOreSelector".into(), json!([s("oreSelector")]));
            map
        };
        let databases = root.worldgen();
        let gameplay = root.gameplay();
        let base_height = world_size[1] as i32 / 2;
        let mut registry = LayoutRegistry::default();
        let mut layers = Vec::new();
        for (name, y, terrain_config) in [("asteroidsbelow", 0, &empty), ("asteroids", bottom, &terrain), ("asteroidsabove", top, &empty)] {
            let region = Arc::new(build_region(name, &region_config(terrain_config), name, base_height, seed, world_size[0], threat_level,
                root, &mut registry)?);
            layers.push(LayerPlan {
                name: name.to_owned(),
                minimum_height: y,
                base_height,
                offset: 0,
                boundaries: Vec::new(),
                cells: vec![region.clone()],
                primary_region: region.clone(),
                primary_sub_region: region,
                secondary_regions: Vec::new(),
                secondary_sub_regions: Vec::new(),
                secondary_region_size_range: [0.0, 0.0],
                sub_region_size_range: [0.0, 0.0],
                dungeons: Vec::new(),
                dungeon_x_variance: 0,
            });
        }
        let primary_biome = layers[1].primary_region.biome.clone();
        let block_noise = config.get("blockNoise").filter(|v| !v.is_null()).map(|v| BlockNoise::build(v, seed)).transpose()?;
        let player_start_search_regions = vec![[0, bottom, world_size[0] as i32, top]];
        let world_template = root.assets().read_json("/world_template.config").context("read /world_template.config")?;
        let template_f32 = |k: &str, default: f32| world_template.get(k).and_then(JsonValue::as_f64).map_or(default, |v| v as f32);
        let region_data = build_region_data(world_size, &layers, &registry, blend, block_noise.as_ref(), None, &player_start_search_regions)?;
        let profile = PlanetBootstrapProfile {
            format_version: 1,
            display_name: display_name.to_owned(),
            world_id: world_key.to_owned(),
            coordinate,
            system_name: display_name.to_owned(),
            terrestrial_type: "asteroids".to_owned(),
            planet_size: String::new(),
            seed,
            export_manifest: String::new(),
        };
        let layer_names: Vec<String> = layers.iter().map(|l| l.name.clone()).collect();
        let seeds = SeedManifest::from_root(seed, &layer_names);
        Ok(Self {
            profile,
            definition: ResolvedTerrestrialDefinition {
                type_name: "asteroids".to_owned(), size_name: String::new(), world_size, layer_names,
                config: Arc::new(config.as_ref().clone()),
                layers: Arc::default(),
            },
            threat_level,
            gravity,
            // Sky::dayLength() default for parameters without one.
            day_length: 1000.0,
            primary_biome,
            surface_hue_shift: 0.0,
            surface_liquid: 0,
            layers,
            seeds,
            client_world_parameters: visitable.clone(),
            celestial_parameters: JsonValue::Null,
            sky_parameters: JsonValue::Null,
            player_start_search_regions,
            player_start_search_tries: databases.player_start_search_tries(),
            player_start_free_blocks_radius: databases.player_start_free_blocks_radius(),
            player_start_free_blocks_height: databases.player_start_free_blocks_height(),
            region_data,
            layout_registry: registry,
            region_blending: blend,
            block_noise,
            blend_noise: None,
            biome_transition_threshold: template_f32("biomeTransitionThreshold", 0.0),
            surface_cave_attenuation_dist: template_f32("surfaceCaveAttenuationDist", 0.0),
            surface_cave_attenuation_factor: template_f32("surfaceCaveAttenuationFactor", 1.0),
            custom_terrain_blend_size: template_f32("customTerrainBlendSize", 0.0),
            custom_terrain_blend_weight: template_f32("customTerrainBlendWeight", 0.0),
        })
    }
}

pub fn generate_bootstrap_planet<F>(
    profile: PlanetBootstrapProfile,
    root: &Arc<RustRoot>,
    engine: &EngineConfig,
    save_sector: F,
) -> Result<GeneratedPlanet>
where
    F: Fn(&CompactSector) -> Result<()> + Sync,
{
    let plan = TerrestrialWorldPlan::build(profile, root)?;
    plan.generate(root, engine, save_sector)
}

/// The planet of stored TerrestrialWorldParameters (a WorldTemplate read from
/// a World file), whatever the installed assets would choose for it today.
pub fn generate_stored_planet<F>(
    profile: PlanetBootstrapProfile,
    world_parameters: &JsonValue,
    root: &Arc<RustRoot>,
    engine: &EngineConfig,
    save_sector: F,
) -> Result<GeneratedPlanet>
where
    F: Fn(&CompactSector) -> Result<()> + Sync,
{
    TerrestrialWorldPlan::build_stored(profile, world_parameters, root)?.generate(root, engine, save_sector)
}

impl TerrestrialWorldPlan {
    fn build(profile: PlanetBootstrapProfile, root: &Arc<RustRoot>) -> Result<Self> {
        let choice = choose_terrestrial_parameters(&profile, root)?;
        Self::build_layout(profile, choice, root)
    }

    fn build_stored(profile: PlanetBootstrapProfile, world_parameters: &JsonValue, root: &Arc<RustRoot>) -> Result<Self> {
        let choice = stored_terrestrial_parameters(&profile, world_parameters, root).context("stored TerrestrialWorldParameters")?;
        Self::build_layout(profile, choice, root)
    }

    /// `WorldLayout::buildTerrestrialLayout`.
    fn build_layout(profile: PlanetBootstrapProfile, choice: TerrestrialParameterChoice, root: &Arc<RustRoot>) -> Result<Self> {
        let TerrestrialParameterChoice {
            definition, seeds, threat_level, gravity, day_length, layers: layer_choices,
            parameter_biome, surface_hue_shift, surface_liquid, client_world_parameters, ..
        } = choice;
        let config = definition
            .config
            .as_object()
            .context("resolved terrestrial definition must be an object")?;
        let databases = root.worldgen();
        let gameplay = root.gameplay();
        let use_secondary_environment_biome_index = databases
            .terrestrial()
            .config()
            .get("useSecondaryEnvironmentBiomeIndex")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        // WorldLayout registers Biome and TerrainSelector shared pointers by
        // identity and therefore preserves creation order rather than
        // deduplicating equal stores. Keep the same registry semantics here.
        let mut layout_registry = LayoutRegistry::default();
        let mut layers = Vec::new();
        for layer_choice in &layer_choices {
            layers.push(build_layer(
                layer_choice,
                profile.seed,
                definition.world_size[0],
                threat_level,
                root,
                &mut layout_registry,
                use_secondary_environment_biome_index,
            )?);
        }
        layers.sort_by_key(|layer| layer.minimum_height);
        let surface = layers
            .iter()
            .find(|layer| layer.name == "surface")
            .context("resolved terrestrial planet has no surface layer")?;
        let surface_region = &surface.primary_region;
        let primary_biome = surface_region.biome.clone();
        let player_start_search_regions = build_player_start_search_regions(
            surface,
            primary_biome.name.as_ref(),
            definition.world_size,
            databases.player_start_search_y_range(),
        );
        if player_start_search_regions.is_empty() {
            bail!("surface layout contains no player-start region for primary biome '{}'", primary_biome.name);
        }
        let region_blending = config
            .get("blendSize")
            .map(|value| value.star_f32())
            .transpose()?
            .unwrap_or(0.0);
        let block_noise = config
            .get("blockNoise")
            .filter(|value| !value.is_null())
            .map(|value| BlockNoise::build(value, profile.seed))
            .transpose()?;
        let blend_noise = config
            .get("blendNoise")
            .filter(|value| !value.is_null())
            .map(|value| {
                Perlin::from_json(
                    value,
                    random::static_u64(&[
                        random::StaticPart::U64(profile.seed),
                        random::StaticPart::Str("BlendNoise"),
                    ]),
                    "resolved.blendNoise",
                )
            })
            .transpose()?;
        // Vanilla WorldTemplate reads cave attenuation and transition policy
        // from /world_template.config, not from the terrestrial overlay.
        let world_template = root
            .assets()
            .read_json("/world_template.config")
            .context("read /world_template.config for terrain generation")?;
        let world_template = world_template
            .as_object()
            .context("/world_template.config must be an object")?;
        let biome_transition_threshold = world_template
            .get("biomeTransitionThreshold")
            .map(|value| value.star_f32())
            .transpose()?
            .unwrap_or(0.0);
        let surface_cave_attenuation_dist = world_template
            .get("surfaceCaveAttenuationDist")
            .map(|value| value.star_f32())
            .transpose()?
            .unwrap_or(0.0);
        let surface_cave_attenuation_factor = world_template
            .get("surfaceCaveAttenuationFactor")
            .map(|value| value.star_f32())
            .transpose()?
            .unwrap_or(1.0);
        let custom_terrain_blend_size = world_template
            .get("customTerrainBlendSize")
            .map(|value| value.star_f32())
            .transpose()?
            .unwrap_or(0.0);
        let custom_terrain_blend_weight = world_template
            .get("customTerrainBlendWeight")
            .map(|value| value.star_f32())
            .transpose()?
            .unwrap_or(0.0);
        let region_data = build_region_data(
            definition.world_size,
            &layers,
            &layout_registry,
            region_blending,
            block_noise.as_ref(),
            blend_noise.as_ref(),
            &player_start_search_regions,
        )?;

        let celestial_parameters = build_celestial_parameters(&profile, &client_world_parameters);
        let sky_parameters = build_sky_parameters(
            seeds.sky,
            day_length,
            &parameter_biome,
            &layers,
        )?;

        Ok(Self {
            profile,
            definition,
            threat_level,
            gravity,
            day_length,
            primary_biome,
            surface_hue_shift,
            surface_liquid,
            layers,
            seeds,
            client_world_parameters,
            celestial_parameters,
            sky_parameters,
            player_start_search_regions,
            player_start_search_tries: databases.player_start_search_tries(),
            player_start_free_blocks_radius: databases.player_start_free_blocks_radius(),
            player_start_free_blocks_height: databases.player_start_free_blocks_height(),
            region_data,
            layout_registry,
            region_blending,
            block_noise,
            blend_noise,
            biome_transition_threshold,
            surface_cave_attenuation_dist,
            surface_cave_attenuation_factor,
            custom_terrain_blend_size,
            custom_terrain_blend_weight,
        })
    }

    fn generate<F>(
        self,
        root: &Arc<RustRoot>,
        engine: &EngineConfig,
        save_sector: F,
    ) -> Result<GeneratedPlanet>
    where
        F: Fn(&CompactSector) -> Result<()> + Sync,
    {
        let width = self.definition.world_size[0];
        let height = self.definition.world_size[1];
        let geometry = WorldGeometry::new(width, height);
        let mut metadata = RustWorldMetadata::new(&self.profile.world_id, geometry)?;
        metadata.topology = WorldTopology::Cyclic;
        metadata.respawn_in_world = true;
        tracing::info!(world = %self.profile.world_id, live_heap_mb = crate::diagnostics::heap::live_megabytes(), "World generation stage DungeonPlan started");
        let mut dungeon_generation = self.build_dungeon_generation_plan(
            root,
            geometry,
            engine.dungeon_placement_retries,
        )?;
        metadata
            .protected_dungeon_ids
            .extend(dungeon_generation.protected_ids.iter().copied());

        let sectors_x = width.div_ceil(WORLD_SECTOR_SIZE as u32);
        let sectors_y = height.div_ceil(WORLD_SECTOR_SIZE as u32);
        let biome_map = self.biomes_by_index();
        let plant_distributions = self.plant_distribution_manifests(&biome_map);
        // One direct BiomePlacement port owns every biome item family.
        // This is deliberately compiled once: Plant/Object/Treasure/MicroDungeon
        // variants must consume the same RandomSource sequence Vanilla does.
        let compiled_biome_distributions = plant_distributions
            .iter()
            .enumerate()
            .map(|(index, definition)| {
                BiomeItemDistribution::compile(
                    root.assets(),
                    root.entities().plants(),
                    &definition.config,
                    definition.seed,
                    definition.hue_shift,
                    index,
                )
            })
            .collect::<Result<Vec<_>>>()?;

        tracing::info!(
            world = %self.profile.world_id,
            sectors = sectors_x * sectors_y,
            live_heap_mb = crate::diagnostics::heap::live_megabytes(),
            "World generation stage BaseTiles started"
        );
        let mut tiles = GenerationTileArray::new(width as i32, height as i32);
        self.generate_base_tiles(&mut tiles, root.gameplay(), &dungeon_generation.custom_terrain_regions)?;

        let mut stage_hashes = BTreeMap::new();
        stage_hashes.insert(
            "BaseTiles".to_owned(),
            format!("{:016x}", hash_generation_tiles(&tiles)),
        );

        tracing::info!(world = %self.profile.world_id, live_heap_mb = crate::diagnostics::heap::live_megabytes(), "World generation stage MicroDungeons started");
        // Vanilla finishes every BaseTiles sector before the MicroDungeons
        // stage is admitted. Keep dungeon stamps out of the BaseTiles loop so
        // stage output and placement ordering can be compared independently.
        for (position, stamp) in &dungeon_generation.tiles {
            if !(0..height as i32).contains(&position.y) {
                continue;
            }
            let x = position.x.rem_euclid(width as i32);
            let mut tile = tiles
                .tile(x, position.y)
                .with_context(|| format!("dungeon tile ({x}, {}) is outside the generation array", position.y))?;
            let mut liquid = tiles.liquid(x, position.y);
            let layer = self.layer_at(position.y);
            let region = layer.region_at(x, width as i32);
            apply_dungeon_stamp(
                &mut tile,
                &mut liquid,
                stamp,
                root.gameplay(),
                region,
            )?;
            *tiles
                .tile_mut(x, position.y)
                .with_context(|| format!("dungeon tile ({x}, {}) became unavailable", position.y))? = tile;
            tiles.set_liquid(x, position.y, liquid)?;
        }
        self.generate_biome_microdungeons(
            root,
            geometry,
            &mut tiles,
            &plant_distributions,
            &compiled_biome_distributions,
            &biome_map,
            &mut dungeon_generation,
        )?;
        stage_hashes.insert(
            "MicroDungeons".to_owned(),
            format!("{:016x}", hash_generation_tiles(&tiles)),
        );
        tracing::info!(world = %self.profile.world_id, live_heap_mb = crate::diagnostics::heap::live_megabytes(), "World generation stage MicroDungeons completed through the deterministic dungeon stamp plan");
        tracing::info!(world = %self.profile.world_id, live_heap_mb = crate::diagnostics::heap::live_megabytes(), "World generation stage CaveLiquid started");
        self.generate_cave_liquids(&mut tiles, root.gameplay(), &biome_map)?;
        stage_hashes.insert(
            "CaveLiquid".to_owned(),
            format!("{:016x}", hash_generation_tiles(&tiles)),
        );
        tracing::info!(world = %self.profile.world_id, live_heap_mb = crate::diagnostics::heap::live_megabytes(), "World generation stage Finalize started");
        self.finalize_tiles(&mut tiles, root.gameplay(), &biome_map)?;
        let finalized_hash = hash_generation_tiles(&tiles);
        stage_hashes.insert("Finalize".to_owned(), format!("{finalized_hash:016x}"));
        let spawn = self.find_finalized_spawn(&tiles)?;
        metadata.spawn = Vec2::new(spawn[0], spawn[1]);

        let surface_columns = self.surface_columns(&tiles);
        let (
            mut generated_plants,
            mut generated_objects,
            occupied_plant_spaces,
            occupied_object_spaces,
        ) = self.generate_dungeon_population(
            root,
            &mut tiles,
            &compiled_biome_distributions,
            &plant_distributions,
            &mut dungeon_generation,
        )?;
        let (natural_plants, natural_objects, farmable_crop_inspection) = self.generate_vanilla_biome_population(
            root,
            &mut tiles,
            &compiled_biome_distributions,
            &plant_distributions,
            &dungeon_generation.protected_ids,
            occupied_plant_spaces,
            occupied_object_spaces,
        )?;
        generated_plants.extend(natural_plants);
        generated_objects.extend(natural_objects);
        stage_hashes.insert(
            "Population".to_owned(),
            format!("{:016x}", hash_generation_tiles(&tiles)),
        );

        let sector_count = tiles.sectors.len();
        super::parallel::try_for_each(tiles.sectors.iter_mut().collect(), |sector| {
            sector.clear_dirty();
            save_sector(sector)
        })?;


        let mut generated_creatures = self.build_initial_creature_population(
            root,
            &biome_map,
            &surface_columns,
        )?;
        if generated_creatures.len() > MAX_GENERATED_CREATURES {
            let original = generated_creatures.len();
            generated_creatures.sort_by_key(|creature| creature.seed);
            generated_creatures.truncate(MAX_GENERATED_CREATURES);
            generated_creatures.sort_by(|left, right| {
                left.position[0]
                    .total_cmp(&right.position[0])
                    .then_with(|| left.position[1].total_cmp(&right.position[1]))
            });
            tracing::warn!(
                world = %self.profile.world_id,
                original,
                retained = generated_creatures.len(),
                "generated creature manifest capped until live spawn-cell activation is implemented"
            );
        }

        let layer_manifests = self
            .layers
            .iter()
            .map(LayerPlan::manifest)
            .collect::<Vec<_>>();
        let selected_dungeons = self
            .layers
            .iter()
            .flat_map(|layer| layer.dungeons.iter().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let manifest = WorldGenerationManifest {
            format_version: 1,
            generator_contract: GENERATOR_CONTRACT.to_owned(),
            world_id: self.profile.world_id.clone(),
            display_name: self.profile.display_name.clone(),
            system_name: self.profile.system_name.clone(),
            coordinate: self.profile.coordinate,
            asset_digest: root.asset_digest_hex(),
            terrestrial_type: self.profile.terrestrial_type.clone(),
            planet_size: self.profile.planet_size.clone(),
            world_size: self.definition.world_size,
            primary_biome: self.primary_biome.name.to_string(),
            threat_level: self.threat_level,
            gravity: self.gravity,
            day_length: self.day_length,
            hue_shift: self.surface_hue_shift,
            surface_liquid: self.surface_liquid,
            spawn,
            seeds: self.seeds,
            layers: layer_manifests,
            selected_dungeons,
            dungeon_reservations: dungeon_generation.reservations,
            dungeon_stamp_stats: dungeon_generation.stats,
            dungeon_deferred_entities: dungeon_generation.deferred_entities,
            plant_distributions,
            generated_plants,
            generated_objects,
            generated_creatures,
            farmable_crop_inspection: Some(farmable_crop_inspection),
            stage_hashes,
            terrain_hash: format!("{finalized_hash:016x}"),
            client_world_parameters: self.client_world_parameters,
            celestial_parameters: self.celestial_parameters,
            sky_parameters: self.sky_parameters,
            region_data: self.region_data,
            central_structure: JsonValue::Null,
            terraform_edits: Vec::new(),
        };
        manifest.validate()?;
        Ok(GeneratedPlanet {
            metadata,
            sector_count,
            manifest,
        })
    }

    /// BaseTiles: every tile is a pure function of its position, so the
    /// sectors are generated side by side.
    fn generate_base_tiles(
        &self,
        tiles: &mut GenerationTileArray,
        gameplay: &GameplayDatabases,
        custom_terrain_regions: &[CustomTerrainRegion],
    ) -> Result<()> {
        // Cave selectors cache 64x64 areas per thread, so a thread takes a
        // block of neighbouring sectors at a time.
        const BLOCK: i32 = 4;
        type SectorWork<'a> = (&'a mut CompactSector, &'a mut [u8; TILES_PER_SECTOR]);
        let (width, height) = (tiles.width, tiles.height);
        let (sectors_x, blocks_x) = (tiles.sectors_x, (tiles.sectors_x + BLOCK - 1) / BLOCK);
        let mut flags = vec![[0u8; TILES_PER_SECTOR]; tiles.sectors.len()];
        let mut blocks: Vec<Vec<SectorWork<'_>>> = Vec::new();
        blocks.resize_with((blocks_x * ((tiles.sectors_y + BLOCK - 1) / BLOCK)) as usize, Vec::new);
        for (index, work) in tiles.sectors.iter_mut().zip(&mut flags).enumerate() {
            let (sector_x, sector_y) = (index as i32 % sectors_x, index as i32 / sectors_x);
            blocks[(sector_y / BLOCK * blocks_x + sector_x / BLOCK) as usize].push(work);
        }
        super::parallel::try_for_each(blocks, |block| {
            for (sector, flags) in block {
                let position = sector.position;
                for index in 0..TILES_PER_SECTOR {
                    let raw_x = position.x * WORLD_SECTOR_SIZE + index as i32 % WORLD_SECTOR_SIZE;
                    let y = position.y * WORLD_SECTOR_SIZE + index as i32 / WORLD_SECTOR_SIZE;
                    let mut tile = DenseTile::default();
                    let mut liquid = None;
                    if y >= 0 && y < height {
                        let block = self.block_at(raw_x.rem_euclid(width), y, gameplay, custom_terrain_regions);
                        flags[index] = u8::from(block.terrain)
                            | (u8::from(block.foreground_cave) << 1)
                            | (u8::from(block.background_cave) << 2);
                        liquid = block.liquid;
                        tile.foreground_material = block.foreground;
                        tile.background_material = block.background;
                        tile.foreground_mod = block.foreground_mod;
                        tile.background_mod = block.background_mod;
                        tile.foreground_hue = block.foreground_hue;
                        tile.background_hue = block.background_hue;
                        tile.foreground_mod_hue = block.foreground_mod_hue;
                        tile.background_mod_hue = block.background_mod_hue;
                        tile.collision = block.collision;
                        tile.block_biome = block.biome_index;
                        tile.environment_biome = block.environment_biome_index;
                        tile.set_biome_transition(block.biome_transition);
                    }
                    sector.set_liquid(index as u16, liquid)?;
                    sector.tiles[index] = tile;
                }
            }
            Ok(())
        })?;
        for (sector_index, flags) in flags.iter().enumerate() {
            let position = tiles.sectors[sector_index].position;
            for (index, value) in flags.iter().enumerate() {
                let raw_x = position.x * WORLD_SECTOR_SIZE + index as i32 % WORLD_SECTOR_SIZE;
                let y = position.y * WORLD_SECTOR_SIZE + index as i32 / WORLD_SECTOR_SIZE;
                if (0..height).contains(&y) {
                    tiles.set_block_flags((y * width + raw_x.rem_euclid(width)) as usize, *value);
                }
            }
        }
        Ok(())
    }

    fn biomes_by_index(&self) -> BTreeMap<u8, Arc<BiomeDefinition>> {
        let mut output = BTreeMap::new();
        for layer in &self.layers {
            for region in &layer.cells {
                output.entry(region.biome_index).or_insert_with(|| region.biome.clone());
            }
        }
        output
    }

    fn plant_distribution_manifests(
        &self,
        biomes: &BTreeMap<u8, Arc<BiomeDefinition>>,
    ) -> Vec<PlantDistributionManifest> {
        biomes.iter().flat_map(|(index, biome)| biome_distribution_manifests(*index, biome)).collect()
    }

    fn build_initial_creature_population(
        &self,
        root: &RustRoot,
        biomes: &BTreeMap<u8, Arc<BiomeDefinition>>,
        surface_columns: &[Option<PopulationSurface>],
    ) -> Result<Vec<GeneratedCreatureDescriptor>> {
        let cell_size = root
            .assets()
            .read_json("/spawning.config:spawnCellSize")
            .context("read /spawning.config:spawnCellSize")?
            .star_i32()?
            .max(1);
        let mut output = Vec::new();
        let cell_count = (self.definition.world_size[0] as i32 + cell_size - 1) / cell_size;
        for cell in 0..cell_count {
            let start = cell * cell_size;
            let end = ((cell + 1) * cell_size).min(self.definition.world_size[0] as i32);
            let mut selected_surface = None;
            for x in start..end {
                if let Some(surface) = surface_columns.get(x as usize).and_then(|value| *value) {
                    let score = random::static_u64(&[
                        StaticPart::U64(self.profile.seed),
                        StaticPart::I32(cell),
                        StaticPart::I32(x),
                        StaticPart::Str("PopulationColumn"),
                    ]);
                    if selected_surface.map_or(true, |(_, _, best)| score > best) {
                        selected_surface = Some((x, surface, score));
                    }
                }
            }
            let Some((surface_x, surface, _)) = selected_surface else { continue; };
            let Some(biome) = biomes.get(&surface.biome_index) else { continue; };
            let profile = biome
                .spawn_profile
                .as_object()
                .context("resolved biome spawnProfile must be an object")?;
            let spawn_types = profile
                .get("spawnTypes")
                .and_then(JsonValue::as_array)
                .map(|values| values.as_slice())
                .unwrap_or(&[]);
            let profile_parameters = profile
                .get("monsterParameters")
                .cloned()
                .unwrap_or_else(|| json!({}));
            for spawn_name in spawn_types.iter().filter_map(JsonValue::as_str) {
                let Some(spawn_type) = root.entities().spawn_types().get(spawn_name) else {
                    tracing::debug!(biome = %biome.name, spawn_type = spawn_name, "biome spawn type skipped because its asset definition is unavailable");
                    continue;
                };
                if !spawn_type.supports_surface() {
                    continue;
                }
                let chance_seed = random::static_u64(&[
                    StaticPart::U64(self.profile.seed),
                    StaticPart::I32(cell),
                    StaticPart::Str(spawn_name),
                    StaticPart::Str("SpawnChance"),
                ]);
                if random::static_f32(&[StaticPart::U64(chance_seed)]) >= spawn_type.spawn_chance {
                    continue;
                }
                let group_size = spawn_type.deterministic_group_size(chance_seed).max(1);
                for member in 0..group_size {
                    let member_seed = random::static_u64(&[
                        StaticPart::U64(spawn_type.seed_mix),
                        StaticPart::U64(self.profile.seed),
                        StaticPart::I32(cell),
                        StaticPart::I32(member),
                    ]);
                    let Some(monster_type) = spawn_type.select_monster(member_seed) else { continue; };
                    if root.entities().monster(monster_type).is_none() {
                        tracing::debug!(spawn_type = spawn_name, monster = monster_type, "spawn entry skipped because the Monster archetype is unavailable");
                        continue;
                    }
                    let x_offset = member - (group_size - 1) / 2;
                    let x = (surface_x + x_offset).rem_euclid(self.definition.world_size[0] as i32);
                    let Some(member_surface) = surface_columns.get(x as usize).and_then(|value| *value) else { continue; };
                    let parameters = merge_json_objects(
                        spawn_type.monster_parameters.as_ref(),
                        &profile_parameters,
                    );
                    output.push(GeneratedCreatureDescriptor {
                        spawn_type: spawn_name.to_owned(),
                        monster_type: monster_type.to_owned(),
                        position: [x as f32 + 0.5, member_surface.y as f32 + 0.1],
                        seed: member_seed,
                        parameters,
                    });
                }
            }
        }
        Ok(output)
    }

    fn build_dungeon_generation_plan(
        &self,
        root: &Arc<RustRoot>,
        geometry: WorldGeometry,
        dungeon_placement_retries: u32,
    ) -> Result<DungeonGenerationPlan> {
        let mut output = DungeonGenerationPlan::default();
        let reservations = build_dungeon_reservations(
            &self.layers,
            &self.seeds,
            self.definition.world_size[0],
        )?;
        let selected_count = reservations.len();
        // StarWorldServer owns one RandomSource(worldSeed) for all dungeon
        // placement retries. Consuming this stream in reservation order is
        // observable: deriving a fresh seed per dungeon/attempt changes every
        // later anchor and can make otherwise-valid major settlements vanish.
        let mut placement_random = random::RandomSource::new(self.seeds.root);
        // StarWorldServer starts generated real dungeon ids at 0. DungeonId 0
        // is ordinary/real; only the high 6552x range is reserved for meta ids.
        let mut next_dungeon_id = 0u16;
        let mut placed_count = 0usize;
        let mut rejected_count = 0usize;

        for mut reservation in reservations {
            let summary = root
                .worldgen()
                .dungeons()
                .get(&reservation.name, root.assets())?
                .with_context(|| format!("unknown selected dungeon '{}'", reservation.name))?
                .clone();
            if reservation.x_variance < 0 {
                bail!(
                    "selected dungeon '{}' layer '{}' has negative dungeonXVariance {}",
                    reservation.name,
                    reservation.layer,
                    reservation.x_variance
                );
            }
            let variance = reservation.x_variance;
            let mut placed = None;
            let mut last_failure: Option<DungeonPlacementRejection> = None;

            for attempt in 0..dungeon_placement_retries {
                // RandomSource::randInt is inclusive in Vanilla and consumes
                // the shared RNG even for randInt(0, 0), so do not special-case
                // zero variance or the stream for later dungeons will diverge.
                let offset = placement_random.i64_range(0, i64::from(variance)) as i32;
                let anchor = TilePos::new(
                    geometry.xwrap_i32(reservation.anchor_x.saturating_add(offset)),
                    reservation.base_height,
                );
                reservation.placement_attempts = attempt.saturating_add(1);
                reservation.actual_anchor = [anchor.x, anchor.y];

                if anchor.y < 0 || anchor.y >= geometry.height() as i32 {
                    last_failure = Some(DungeonPlacementRejection {
                        code: "OutOfBounds".to_owned(),
                        reason: format!(
                            "anchor height {} is outside World height {}",
                            anchor.y,
                            geometry.height()
                        ),
                        part: None,
                        local_position: None,
                        world_position: Some([anchor.x, anchor.y]),
                        retryable: true,
                    });
                    continue;
                }

                // WorldTemplate::dungeons: terrestrial layers place with
                // blendWithTerrain (markSurfaceAndTerrain), force false.
                let maybe_plan = root.worldgen().dungeons().build_blended_stamp_plan(
                    &reservation.name,
                    root.assets(),
                    root.gameplay(),
                    geometry,
                    anchor,
                    reservation.seed,
                    self.threat_level,
                    next_dungeon_id,
                    |position| {
                        let block = self.block_at(
                            position.x,
                            position.y,
                            root.gameplay(),
                            &output.custom_terrain_regions,
                        );
                        let mut base = DungeonBaseTile {
                            foreground_solid: matches!(block.collision, 0 | 3 | 4 | 5),
                            background_solid: block.background != EMPTY_MATERIAL_ID,
                            liquid: block.liquid.is_some(),
                            dungeon_id: DungeonId::NONE.0,
                        };
                        if let Some(stamp) = output.tiles.get(&position) {
                            if let Some(material) = stamp.foreground_material {
                                base.foreground_solid = material != EMPTY_MATERIAL_ID;
                            }
                            if let Some(material) = stamp.background_material {
                                base.background_solid = material != EMPTY_MATERIAL_ID;
                            }
                            if stamp.clear_liquid {
                                base.liquid = false;
                            }
                            if stamp.liquid.is_some() {
                                base.liquid = true;
                            }
                            if let Some(dungeon_id) = stamp.dungeon_id {
                                base.dungeon_id = dungeon_id;
                            }
                        }
                        Ok(base)
                    },
                )?;

                match maybe_plan {
                    DungeonStampAttempt::Placed(plan) => {
                        placed = Some((next_dungeon_id, plan));
                        break;
                    }
                    DungeonStampAttempt::Rejected(rejection) => {
                        let retryable = rejection.retryable;
                        last_failure = Some(rejection);
                        if !retryable {
                            break;
                        }
                    }
                }
            }

            if let Some((dungeon_id, plan)) = placed {
                let stats = plan.stats;
                let deferred_entities = plan.deferred_entities;
                let bounding_boxes = plan.bounding_boxes;
                let modified_tiles = plan.modified_tiles.len();
                let (horizontal_span, vertical_span) = dungeon_spans(geometry, &bounding_boxes);
                let (terrain_region, space_region) = dungeon_custom_terrain_regions(
                    &bounding_boxes,
                    reservation.actual_anchor[1],
                    summary.extend_surface_free_space,
                );
                if let Some(region) = terrain_region { output.custom_terrain_regions.push(region); }
                if let Some(region) = space_region { output.custom_terrain_regions.push(region); }
                let tiles = plan.tiles;
                for (position, stamp) in tiles {
                    merge_dungeon_stamp(output.tiles.entry(position).or_default(), stamp);
                }
                reservation.dungeon_id = dungeon_id;
                reservation.placed = true;
                reservation.failure_code = None;
                reservation.failure_part = None;
                reservation.failure_local_position = None;
                reservation.failure_position = None;
                reservation.failure_reason = None;
                reservation.protected = summary.protected;
                reservation.placed_parts = stats.placed_parts;
                reservation.stamped_tiles = stats.stamped_tiles;
                reservation.deferred_entities = deferred_entities.len();
                reservation.bounding_boxes = bounding_boxes;
                reservation.modified_tiles = modified_tiles;
                reservation.horizontal_span = horizontal_span;
                reservation.vertical_span = vertical_span;
                if summary.protected {
                    output.protected_ids.insert(dungeon_id);
                }
                output.stats.push(stats);
                output.deferred_entities.extend(deferred_entities);
                placed_count = placed_count.saturating_add(1);
                tracing::info!(
                    dungeon = %reservation.name,
                    layer = %reservation.layer,
                    dungeon_id,
                    anchor_x = reservation.actual_anchor[0],
                    anchor_y = reservation.actual_anchor[1],
                    attempts = reservation.placement_attempts,
                    placed_parts = reservation.placed_parts,
                    stamped_tiles = reservation.stamped_tiles,
                    deferred_entities = reservation.deferred_entities,
                    "Vanilla-style major dungeon placement succeeded"
                );
                next_dungeon_id = next_dungeon_id
                    .checked_add(1)
                    .context("planet contains too many successfully placed dungeons")?;
            } else {
                let rejection = last_failure.unwrap_or_else(|| {
                    if dungeon_placement_retries == 0 {
                        DungeonPlacementRejection {
                            code: "PlacementDisabled".to_owned(),
                            reason: "placement disabled by engine.dungeon_placement_retries=0".to_owned(),
                            part: None,
                            local_position: None,
                            world_position: None,
                            retryable: false,
                        }
                    } else {
                        DungeonPlacementRejection {
                            code: "NoValidAnchor".to_owned(),
                            reason: "no placement attempt produced a valid anchor".to_owned(),
                            part: None,
                            local_position: None,
                            world_position: None,
                            retryable: false,
                        }
                    }
                });
                reservation.failure_code = Some(rejection.code.clone());
                reservation.failure_part = rejection.part.clone();
                reservation.failure_local_position = rejection.local_position;
                reservation.failure_position = rejection.world_position;
                reservation.failure_reason = Some(rejection.reason.clone());
                rejected_count = rejected_count.saturating_add(1);
                tracing::warn!(
                    dungeon = %reservation.name,
                    layer = %reservation.layer,
                    attempts = reservation.placement_attempts,
                    base_x = reservation.anchor_x,
                    base_height = reservation.base_height,
                    x_variance = reservation.x_variance,
                    reason_code = %rejection.code,
                    reason = %rejection.reason,
                    part = rejection.part.as_deref().unwrap_or(""),
                    local_position = ?rejection.local_position,
                    world_position = ?rejection.world_position,
                    fatal = false,
                    "Vanilla-style selected major dungeon could not be placed"
                );
            }
            output.reservations.push(reservation);
        }
        tracing::info!(
            selected = selected_count,
            placed = placed_count,
            rejected = rejected_count,
            stamped_tiles = output.tiles.len(),
            deferred_entities = output.deferred_entities.len(),
            "Major dungeon generation plan completed"
        );
        Ok(output)
    }

    /// `WorldServer::findPlayerStart` over the finished planet: from a
    /// sensible start, walk down until the spawn rectangle hits something,
    /// then up until it is free (giving up in liquid or a dungeon). After
    /// `playerStartRegionMaximumTries` it keeps the last position; it never
    /// fails.
    fn find_finalized_spawn(&self, tiles: &GenerationTileArray) -> Result<[f32; 2]> {
        // worldserver.config playerStartRegionSize / MaximumVerticalSearch / MaximumTries.
        const RECT_SIZE: [f32; 2] = [1.2, 4.5];
        const VERTICAL_SEARCH: usize = 50;
        const TRIES: usize = 20;
        let height = tiles.height;
        // Vanilla draws these from the global, unseeded Random: the start
        // differs each time a world is created.
        let mut random = random::RandomSource::new(random::process_u64());
        let surface_level = self.layers.iter().find(|l| l.name == "atmosphere").map_or(height / 2, |l| l.minimum_height);
        let solid = |x: i32, y: i32| y < 0 || y >= height
            || tiles.tile(x, y).is_some_and(|t| t.foreground_material != EMPTY_MATERIAL_ID);
        let collides = |pos: [f32; 2]| {
            let (x0, y0) = ((pos[0] - RECT_SIZE[0] / 2.0).floor() as i32, pos[1].floor() as i32);
            let (x1, y1) = ((pos[0] + RECT_SIZE[0] / 2.0).ceil() as i32, (pos[1] + RECT_SIZE[1]).ceil() as i32);
            (x0..x1).any(|x| (y0..y1).any(|y| solid(x, y)))
        };
        let fallback = [0.0, surface_level as f32];
        let mut pos = self.sensible_player_start(tiles, &mut random).unwrap_or(fallback);
        for _ in 0..TRIES {
            let mut found_ground = false;
            for _ in 0..VERTICAL_SEARCH {
                if collides(pos) { found_ground = true; break; }
                pos[1] -= 1.0;
            }
            if found_ground {
                for _ in 0..VERTICAL_SEARCH {
                    let (x, y) = (pos[0].floor() as i32, pos[1].floor() as i32);
                    if tiles.liquid(x, y).is_some_and(|l| l.liquid_id != 0) { break; }
                    let dungeon = tiles.tile(x, y).map_or(DungeonId::NONE.0, |t| t.dungeon_id);
                    let allowed = [DungeonId::NONE.0, DungeonId::SPAWN.0, DungeonId::CONSTRUCTION.0, DungeonId::DESTROYED_BLOCK.0];
                    if !allowed.contains(&dungeon) { break; }
                    if !collides(pos) && pos[1] + RECT_SIZE[1] < height as f32 { return Ok(pos); }
                    pos[1] += 1.0;
                }
            }
            pos = self.sensible_player_start(tiles, &mut random).unwrap_or(fallback);
        }
        Ok(pos)
    }

    /// `WorldTemplate::findSensiblePlayerStart`: a random column of a
    /// primary-biome search region whose top terrain block has
    /// `playerStartFreeBlocks` of open space above it.
    fn sensible_player_start(&self, tiles: &GenerationTileArray, random: &mut random::RandomSource) -> Option<[f32; 2]> {
        if self.player_start_search_regions.is_empty() { return None; }
        let radius = self.player_start_free_blocks_radius;
        let clearance = self.player_start_free_blocks_height;
        let terrain = |x: i32, y: i32| tiles.tile(x, y).is_some_and(|t| t.foreground_material != EMPTY_MATERIAL_ID);
        for _ in 0..self.player_start_search_tries.max(0) {
            let regions = &self.player_start_search_regions;
            let region = regions[random.i64_range(0, regions.len() as i64 - 1) as usize];
            let x = random.i64_range(i64::from(region[0]), i64::from(region[2])) as i32;
            for y in (region[1]..region[3]).rev() {
                if terrain(x, y) && !terrain(x, y + 1) {
                    let outside = ((x - radius)..=(x + radius))
                        .all(|cx| ((y + 1)..=(y + clearance)).all(|cy| !terrain(cx, cy)));
                    if outside { return Some([x as f32, (y + 1) as f32]); }
                }
            }
        }
        None
    }

    fn layer_at(&self, y: i32) -> &LayerPlan {
        let mut selected = &self.layers[0];
        for layer in &self.layers {
            if layer.minimum_height <= y {
                selected = layer;
            } else {
                break;
            }
        }
        selected
    }

    fn weightings(&self, x: i32, y: i32) -> RegionWeightings<'_> {
        if self.layers.is_empty() {
            return RegionWeightings::new();
        }

        // Literal port of WorldLayout::getWeighting's lower_bound selection.
        let mut layer_index = self
            .layers
            .partition_point(|layer| layer.minimum_height < y);
        if layer_index == self.layers.len()
            || self.layers[layer_index].minimum_height != y
        {
            if layer_index == 0 {
                return RegionWeightings::new();
            }
            layer_index -= 1;
        }

        let width = self.definition.world_size[0] as i32;
        let current = &self.layers[layer_index];
        let blend = self.region_blending;
        if blend <= 0.0 {
            return smallvec![current.primary_weighting(x, width)];
        }

        let mut result = RegionWeightings::new();
        if ((y - current.minimum_height) as f32) < blend / 2.0 {
            if layer_index == 0 {
                current.append_horizontal_weightings(x, width, blend, 1.0, &mut result);
            } else {
                let y_weight = 0.5 + (y - current.minimum_height) as f32 / blend;
                current.append_horizontal_weightings(x, width, blend, y_weight, &mut result);
                self.layers[layer_index - 1].append_horizontal_weightings(
                    x,
                    width,
                    blend,
                    1.0 - y_weight,
                    &mut result,
                );
            }
        } else if let Some(next) = self.layers.get(layer_index + 1) {
            if y as f32 <= next.minimum_height as f32 - blend / 2.0 {
                current.append_horizontal_weightings(x, width, blend, 1.0, &mut result);
            } else {
                let y_weight = 0.5 - (next.minimum_height - y) as f32 / blend;
                current.append_horizontal_weightings(
                    x,
                    width,
                    blend,
                    1.0 - y_weight,
                    &mut result,
                );
                next.append_horizontal_weightings(x, width, blend, y_weight, &mut result);
            }
        } else {
            current.append_horizontal_weightings(x, width, blend, 1.0, &mut result);
        }

        result.sort_by(|a, b| b.weight.total_cmp(&a.weight));
        result
    }

    /// Direct port of WorldTemplate::customTerrainWeighting for the
    /// solid/space hulls published by major DungeonGeneratorWriter::flush.
    fn custom_terrain_weighting(
        &self,
        x: i32,
        y: i32,
        regions: &[CustomTerrainRegion],
    ) -> (f32, f32) {
        let blend_size = self.custom_terrain_blend_size;
        if regions.is_empty() || !blend_size.is_finite() || blend_size <= 0.0 {
            return (0.0, 0.0);
        }
        let mut minimum_distance = f32::INFINITY;
        let mut final_solid_weight = 0.0f32;
        let mut total_weight = 0.0f32;
        let width = self.definition.world_size[0] as i32;
        for region in regions {
            let padded = blend_size.ceil() as i32;
            // Regions use the writer's unwrapped coordinates. Check the three
            // cyclic images nearest a canonical x, matching WorldGeometry's
            // wrap-aware polyDistance.
            for x_image in [x.saturating_sub(width), x, x.saturating_add(width)] {
                if x_image < region.bounds[0].saturating_sub(padded)
                    || x_image > region.bounds[2].saturating_add(padded)
                    || y < region.bounds[1].saturating_sub(padded)
                    || y > region.bounds[3].saturating_add(padded)
                {
                    continue;
                }
                let distance = polygon_distance(&region.vertices, [x_image as f32, y as f32]);
                if distance >= blend_size { continue; }
                let mut weight = 1.0 - distance / blend_size;
                total_weight += weight;
                if !region.solid { weight *= -1.0; }
                final_solid_weight += weight;
                minimum_distance = minimum_distance.min(distance);
                break;
            }
        }
        if minimum_distance > blend_size || total_weight <= 0.0 {
            return (0.0, 0.0);
        }
        final_solid_weight /= total_weight;
        (
            final_solid_weight * self.custom_terrain_blend_weight,
            1.0 - minimum_distance / blend_size,
        )
    }

    fn block_at(
        &self,
        x: i32,
        y: i32,
        gameplay: &GameplayDatabases,
        custom_terrain_regions: &[CustomTerrainRegion],
    ) -> GeneratedBlock {
        // WorldTemplate first computes flat layout weighting. Terrain and cave
        // selectors always use this unperturbed weighting.
        let flat_weighting = self.weightings(x, y);
        let blend_noise_offset = self
            .blend_noise
            .as_ref()
            .map(|noise| noise.get2(x as f32, y as f32) as i32)
            .unwrap_or(0);

        // Only biome/material boundary selection receives BlockNoise.
        let block_pos = self
            .block_noise
            .as_ref()
            .map(|noise| noise.apply([x, y], self.definition.world_size))
            .unwrap_or([x, y]);
        let (block_weighting, transition_weighting) = if self.block_noise.is_some() {
            (
                self.weightings(block_pos[0] + blend_noise_offset, block_pos[1]),
                self.weightings(block_pos[0], block_pos[1]),
            )
        } else {
            (flat_weighting.clone(), flat_weighting.clone())
        };

        let (Some(primary_flat), Some(primary_block)) = (flat_weighting.first(), block_weighting.first()) else { return GeneratedBlock::empty(); };
        let liquid_region = primary_flat.region;
        let region = primary_block.region;
        let biome_transition = transition_weighting
            .first()
            .map(|weighting| weighting.weight < self.biome_transition_threshold)
            .unwrap_or(false);

        let mut terrain_value = flat_weighting
            .iter()
            .map(|weighting| {
                weighting.region.terrain.sample(weighting.x_value, y) * weighting.weight
            })
            .sum::<f32>();
        let (custom_solid_weight, custom_weight) = self.custom_terrain_weighting(
            x,
            y,
            custom_terrain_regions,
        );
        terrain_value = quintic2(custom_weight, terrain_value, custom_solid_weight);
        let mut terrain = terrain_value > 0.0;
        let mut foreground_cave_value = 0.0;
        let mut background_cave_value = 0.0;
        if terrain {
            foreground_cave_value = flat_weighting
                .iter()
                .map(|weighting| {
                    weighting
                        .region
                        .foreground_cave
                        .sample(weighting.x_value, y)
                        * weighting.weight
                })
                .sum();
            background_cave_value = flat_weighting
                .iter()
                .map(|weighting| {
                    weighting
                        .region
                        .background_cave
                        .sample(weighting.x_value, y)
                        * weighting.weight
                })
                .sum();
            if terrain_value < self.surface_cave_attenuation_dist {
                let attenuation = (self.surface_cave_attenuation_dist - terrain_value)
                    * self.surface_cave_attenuation_factor;
                foreground_cave_value -= attenuation;
                background_cave_value -= attenuation;
            }
        }

        let mut foreground_cave = foreground_cave_value > 0.0;
        let background_cave = background_cave_value > 0.0;
        if !terrain
            && liquid_region.enclose_liquids
            && y < liquid_region.ocean_liquid_level
        {
            terrain = true;
            foreground_cave = true;
        }

        let mut foreground = EMPTY_MATERIAL_ID;
        let mut background = EMPTY_MATERIAL_ID;
        if terrain {
            if !foreground_cave {
                foreground = region.biome.main_block;
                background = foreground;
            } else if !background_cave {
                background = region.biome.main_block;
            }
        }

        if terrain {
            for (index, selector) in region.sub_blocks.iter().enumerate() {
                if !(selector.sample(
                    primary_block.x_value - blend_noise_offset,
                    block_pos[1],
                ) > 0.0)
                {
                    continue;
                }
                if let Some(material) = region.biome.sub_blocks.get(index).copied() {
                    if !foreground_cave {
                        foreground = material;
                        background = material;
                    } else if !background_cave {
                        background = material;
                    }
                }
                break;
            }
        }

        let mut foreground_mod = NO_MOD_ID;
        let mut background_mod = NO_MOD_ID;
        if terrain && !foreground_cave {
            for (index, selector) in region.foreground_ores.iter().enumerate() {
                if selector.sample(x, y) > 0.0 {
                    if let Some(ore) = region.biome.ores.get(index) {
                        if material_supports_mod(gameplay, foreground, ore.mod_id) {
                            foreground_mod = ore.mod_id;
                        }
                    }
                    break;
                }
            }
        }
        if terrain && !background_cave {
            for (index, selector) in region.background_ores.iter().enumerate() {
                if selector.sample(x, y) > 0.0 {
                    if let Some(ore) = region.biome.ores.get(index) {
                        if material_supports_mod(gameplay, background, ore.mod_id) {
                            background_mod = ore.mod_id;
                        }
                    }
                    break;
                }
            }
        }

        // Vanilla places biome grass during the Finalize sector stage after
        // dungeons and cave liquids have been applied.  Keeping it out of
        // block_at is required because grass tests the actual neighbouring
        // tiles and dungeon ownership, not only selector output.

        let liquid = if foreground == EMPTY_MATERIAL_ID
            && liquid_region.ocean_liquid != 0
            && y < liquid_region.ocean_liquid_level
        {
            let pressure = (liquid_region.ocean_liquid_level - y) as f32;
            if background == EMPTY_MATERIAL_ID {
                Some(LiquidState {
                    liquid_id: liquid_region.ocean_liquid,
                    source: true,
                    level: 1.0,
                    pressure,
                })
            } else if liquid_region.enclose_liquids {
                Some(LiquidState {
                    liquid_id: liquid_region.ocean_liquid,
                    source: false,
                    level: 1.0,
                    pressure,
                })
            } else {
                None
            }
        } else {
            // Cave-liquid pools are a connected-basin generation stage in
            // Vanilla, not independent random wet tiles.
            None
        };

        let collision = gameplay
            .material(foreground)
            .map(|material| collision_byte(material.collision_kind))
            .unwrap_or(1);
        GeneratedBlock {
            foreground,
            background,
            foreground_mod,
            background_mod,
            foreground_hue: if foreground == region.biome.main_block {
                region.biome.material_hue
            } else {
                0
            },
            background_hue: if background == region.biome.main_block {
                region.biome.material_hue
            } else {
                0
            },
            // WorldTemplate::biomeModHueShift only applies to the four biome
            // grass Mods. Ore Mods receive the default zero hue.
            foreground_mod_hue: 0,
            background_mod_hue: 0,
            collision,
            biome_index: region.biome_index,
            environment_biome_index: liquid_region.environment_biome_index,
            biome_transition,
            terrain,
            foreground_cave,
            background_cave,
            liquid,
        }
    }

    fn generate_cave_liquids(
        &self,
        tiles: &mut GenerationTileArray,
        gameplay: &GameplayDatabases,
        biomes: &BTreeMap<u8, Arc<BiomeDefinition>>,
    ) -> Result<()> {
        // Direct translation of WorldGenerator::generateCaveLiquid.  Vanilla
        // executes this once per sector after microdungeons and before the
        // Finalize pass.
        let padding = WORLD_SECTOR_SIZE - 1;
        let mut basin = CaveBasin::default();
        let mut stack = Vec::new();
        for sector_y in 0..tiles.sectors_y {
            for sector_x in 0..tiles.sectors_x {
                let (x_min, x_max_exclusive, y_min, y_max_exclusive) =
                    tiles.sector_bounds(sector_x, sector_y);
                let sample_x = (x_min + x_max_exclusive) / 2;
                let sample_y = (y_min + y_max_exclusive) / 2;
                let sample_weighting = self.weightings(sample_x, sample_y);
                let Some(sample_region) = sample_weighting.first().map(|value| value.region) else {
                    continue;
                };
                let density = sample_region.cave_liquid_seed_density;
                if density <= 0.0 || sample_region.cave_liquid == 0 {
                    continue;
                }
                let frequency = (100.0 / density) as i32;
                if frequency <= 0 {
                    bail!(
                        "caveLiquidSeedDensity {} produces invalid frequency in region '{}'",
                        density,
                        sample_region.name
                    );
                }

                let bounds = [
                    x_min - padding,
                    (y_min - padding).clamp(0, tiles.height - 1),
                    x_max_exclusive - 1 + padding,
                    (y_max_exclusive - 1 + padding).clamp(0, tiles.height - 1),
                ];
                basin.reset(bounds);

                // Seeds lie on the multiples of `frequency` inside the sector.
                let first = |minimum: i32| minimum.div_euclid(frequency) * frequency
                    + if minimum.rem_euclid(frequency) == 0 { 0 } else { frequency };
                let mut open_nodes = std::mem::take(&mut stack);
                for y in (first(y_min)..y_max_exclusive).step_by(frequency as usize) {
                    for x in (first(x_min)..x_max_exclusive).step_by(frequency as usize) {
                        open_nodes.push(TilePos::new(x, y));
                    }
                }

                let fill_liquid = sample_region.cave_liquid;
                let fill_microdungeons = sample_region.fill_microdungeons;
                let enclose_liquids = sample_region.enclose_liquids;
                for x in bounds[0]..=bounds[2] {
                    basin.set(TilePos::new(x, bounds[1]), CaveBasin::BAD);
                    basin.set(TilePos::new(x, bounds[3]), CaveBasin::BAD);
                }
                for y in bounds[1]..=bounds[3] {
                    basin.set(TilePos::new(bounds[0], y), CaveBasin::BAD);
                    basin.set(TilePos::new(bounds[2], y), CaveBasin::BAD);
                }

                // What a position becomes depends on its tile alone, so the
                // order in which open nodes are visited does not matter.
                while let Some(node) = open_nodes.pop() {
                    for position in [
                        TilePos::new(node.x - 1, node.y),
                        TilePos::new(node.x + 1, node.y),
                        TilePos::new(node.x, node.y - 1),
                    ] {
                        if !basin.contains(position)
                            || basin.has(position, CaveBasin::CANDIDATE | CaveBasin::BAD)
                        {
                            continue;
                        }
                        let Some(tile) = tiles.tile(position.x, position.y) else { continue; };
                        if tile.foreground_material != EMPTY_MATERIAL_ID {
                            let is_block_collision = gameplay
                                .material(tile.foreground_material)
                                .map(|material| {
                                    matches!(
                                        material.collision_kind,
                                        CollisionKind::Block | CollisionKind::Slippery
                                    )
                                })
                                .unwrap_or(false);
                            if !is_block_collision {
                                basin.set(position, CaveBasin::BAD);
                            }
                            continue;
                        }
                        let conflicting_liquid = tiles.liquid(position.x, position.y)
                            .is_some_and(|liquid| liquid.liquid_id != 0 && liquid.liquid_id != fill_liquid);
                        let dungeon_reject = tile.dungeon_id != DungeonId::NONE.0
                            && (!fill_microdungeons
                                || tile.dungeon_id != DungeonId::BIOME_MICRO_DUNGEON.0);
                        if dungeon_reject
                            || (!enclose_liquids && tile.background_material == EMPTY_MATERIAL_ID)
                            || conflicting_liquid
                        {
                            basin.set(position, CaveBasin::BAD);
                            continue;
                        }
                        basin.set(position, CaveBasin::CANDIDATE);
                        open_nodes.push(position);
                    }
                }
                stack = open_nodes;
                if !basin.any(CaveBasin::CANDIDATE) { continue; }

                // Everything a bad node can drain into, sideways or upwards,
                // holds no liquid.
                let mut poisoned = std::mem::take(&mut stack);
                poisoned.extend(basin.positions(CaveBasin::BAD));
                while let Some(node) = poisoned.pop() {
                    basin.clear(node, CaveBasin::CANDIDATE);
                    for position in [
                        TilePos::new(node.x - 1, node.y),
                        TilePos::new(node.x + 1, node.y),
                        TilePos::new(node.x, node.y + 1),
                    ] {
                        if !basin.contains(position) || basin.has(position, CaveBasin::VISITED) {
                            continue;
                        }
                        basin.set(position, CaveBasin::VISITED);
                        if tiles.tile(position.x, position.y).is_some_and(|tile| tile.foreground_material == EMPTY_MATERIAL_ID) {
                            poisoned.push(position);
                        }
                    }
                }
                stack = poisoned;

                let candidates = basin.positions(CaveBasin::CANDIDATE).collect::<Vec<_>>();
                for position in &candidates {
                    basin.set(*position, CaveBasin::FILLED);
                    for neighbour in [
                        TilePos::new(position.x + 1, position.y),
                        TilePos::new(position.x - 1, position.y),
                        TilePos::new(position.x, position.y + 1),
                        TilePos::new(position.x, position.y - 1),
                    ] {
                        if tiles.tile(neighbour.x, neighbour.y).is_some_and(|tile| tile.foreground_material != EMPTY_MATERIAL_ID) {
                            basin.set(neighbour, CaveBasin::FILLED);
                        }
                    }
                }

                let drops = determine_liquid_level(&candidates, &mut basin, tiles.width);
                let biome_block = tiles
                    .tile(sample_x, sample_y)
                    .and_then(|tile| biomes.get(&tile.block_biome))
                    .map(|biome| biome.main_block)
                    .unwrap_or(sample_region.biome.main_block);
                for (position, pressure) in drops {
                    if pressure != 0.0 {
                        tiles.set_liquid(
                            position.x,
                            position.y,
                            Some(LiquidState {
                                liquid_id: fill_liquid,
                                source: false,
                                level: 1.0,
                                pressure,
                            }),
                        )?;
                    }
                    if enclose_liquids {
                        if let Some(tile) = tiles.tile_mut(position.x, position.y) {
                            if tile.background_material == EMPTY_MATERIAL_ID {
                                tile.background_material = biome_block;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn finalize_tiles(
        &self,
        tiles: &mut GenerationTileArray,
        gameplay: &GameplayDatabases,
        biomes: &BTreeMap<u8, Arc<BiomeDefinition>>,
    ) -> Result<()> {
        // Direct translation of WorldGenerator::prepareSector's tile pass and
        // placeBiomeGrass. Entity placement is collected separately below.
        // A tile looks at the ones above and below it (the latter already
        // finished) but never sideways, so columns are independent.
        let (width, height) = (tiles.width, tiles.height);
        let mut columns: Vec<Vec<&mut CompactSector>> = Vec::new();
        columns.resize_with(tiles.sectors_x as usize, Vec::new);
        for (index, sector) in tiles.sectors.iter_mut().enumerate() {
            columns[index % tiles.sectors_x as usize].push(sector);
        }
        super::parallel::try_for_each(columns.into_iter().enumerate().collect(), |(sector_x, mut column)| {
            let slot = |x: i32, y: i32| ((y / WORLD_SECTOR_SIZE) as usize, (y % WORLD_SECTOR_SIZE * WORLD_SECTOR_SIZE + x) as usize);
            let tile_at = |column: &[&mut CompactSector], x: i32, y: i32| {
                if !(0..height).contains(&y) { return DenseTile::default(); }
                let (sector, index) = slot(x, y);
                column[sector].tiles[index]
            };
            let first_x = sector_x as i32 * WORLD_SECTOR_SIZE;
            for y in 0..height {
                for local_x in 0..WORLD_SECTOR_SIZE.min(width - first_x) {
                    let x = first_x + local_x;
                    let above = tile_at(&column, local_x, y + 1);
                    let below = tile_at(&column, local_x, y - 1);
                    let mut tile = tile_at(&column, local_x, y);
                    let (sector, index) = slot(local_x, y);

                    if let Some(mut liquid) = column[sector].liquid(index as u16).filter(|liquid| liquid.source) {
                        if !DungeonId(tile.dungeon_id).is_real()
                            && tile.background_material != EMPTY_MATERIAL_ID
                        {
                            liquid.source = false;
                        }
                        let weighting = self.weightings(x, y);
                        if let Some(region) = weighting.first().map(|value| value.region) {
                            if region.ocean_liquid != 0 && y < region.ocean_liquid_level {
                                liquid.pressure = (region.ocean_liquid_level - y) as f32;
                            }
                        }
                        column[sector].set_liquid(index as u16, Some(liquid))?;
                    }

                    if tile.foreground_material >= 65_000 { tile.foreground_color = 0; }
                    if tile.background_material >= 65_000 { tile.background_color = 0; }
                    let block_biome = biomes.get(&tile.block_biome);
                    replace_biome_blocks(&mut tile, block_biome.map(|biome| biome.blocks()));

                    if let Some(biome) = block_biome {
                        place_biome_grass(&mut tile, above, below, biome, gameplay, self.profile.seed, x, y);
                    }

                    if let Some(material) = gameplay.material(tile.foreground_material) {
                        tile.collision = tile.collision.max(collision_byte(material.collision_kind));
                    }
                    column[sector].tiles[index] = tile;
                }
            }
            Ok(())
        })
    }

    fn surface_columns(&self, tiles: &GenerationTileArray) -> Vec<Option<PopulationSurface>> {
        let mut columns = vec![None; tiles.width as usize];
        for x in 0..tiles.width {
            for y in 1..tiles.height - 1 {
                let Some(tile) = tiles.tile(x, y) else { continue; };
                let Some(below) = tiles.tile(x, y - 1) else { continue; };
                if below.foreground_material != EMPTY_MATERIAL_ID
                    && tile.foreground_material == EMPTY_MATERIAL_ID
                    && tile.background_material == EMPTY_MATERIAL_ID
                    && !below.biome_transition()
                {
                    columns[x as usize] = Some(PopulationSurface {
                        y,
                        biome_index: below.block_biome,
                    });
                }
            }
        }
        columns
    }

    /// Direct `WorldTemplate::potentialBiomeItemsAt` + `validBiomeItems`
    /// semantics. Keeping this as the single admission point is important:
    /// MicroDungeons and normal sector population must see exactly the same
    /// potential distributions before they filter item families.
    /// Whether any region's ocean surface is at `y`; the exact region is
    /// only looked up on those rows.
    fn is_ocean_level(&self, y: i32) -> bool {
        self.layers.iter().flat_map(|layer| &layer.cells)
            .any(|region| region.ocean_liquid != 0 && region.ocean_liquid_level == y)
    }

    fn valid_biome_placements_at(
        &self,
        x: i32,
        y: i32,
        tiles: &GenerationTileArray,
        distributions: &[BiomeItemDistribution],
        manifests: &[PlantDistributionManifest],
        placements: &mut Vec<BiomeItemPlacement>,
    ) {
        let height = self.definition.world_size[1] as i32;
        if y <= 0 || y >= height - 1 {
            return;
        }
        let Some(block_tile) = tiles.tile(x, y) else { return; };
        if block_tile.biome_transition() {
            return;
        }
        let Some(below_tile) = tiles.tile(x, y - 1) else { return; };
        let Some(above_tile) = tiles.tile(x, y + 1) else { return; };
        let Some((terrain, foreground_cave, background_cave)) = tiles.block_flags(x, y) else { return; };
        let Some((below_terrain, below_foreground_cave, _)) = tiles.block_flags(x, y - 1) else { return; };
        let Some((above_terrain, above_foreground_cave, _)) = tiles.block_flags(x, y + 1) else { return; };

        // StarWorldTemplate::validBiomeItems conditions.
        let surface_floor = !below_tile.biome_transition()
            && below_terrain
            && !terrain
            && !below_foreground_cave;
        let cave_floor = !below_tile.biome_transition()
            && below_terrain
            && terrain
            && !below_foreground_cave
            && foreground_cave;
        let cave_ceiling = !above_tile.biome_transition()
            && above_terrain
            && terrain
            && !above_foreground_cave
            && foreground_cave;
        let cave_background = terrain && foreground_cave && !background_cave;
        let ocean = self.is_ocean_level(y) && self
            .weightings(x, y)
            .first()
            .is_some_and(|weighting| {
                weighting.region.ocean_liquid != 0
                    && y == weighting.region.ocean_liquid_level
            });

        if !(surface_floor || cave_floor || cave_ceiling || cave_background || ocean) {
            return;
        }

        let lower_biome = below_tile.block_biome;
        let this_biome = block_tile.block_biome;
        let upper_biome = above_tile.block_biome;
        for distribution in distributions {
            let Some(manifest) = manifests.get(distribution.distribution_index) else { continue; };
            // This combined test is exactly the result of
            // potentialBiomeItemsAt's five lists followed by validBiomeItems.
            let valid = match (manifest.underground, distribution.mode) {
                (false, BiomePlacementMode::Floor) => {
                    manifest.biome_index == lower_biome && surface_floor
                }
                (false, BiomePlacementMode::Ocean) => {
                    manifest.biome_index == this_biome && ocean
                }
                (true, BiomePlacementMode::Floor) => {
                    manifest.biome_index == lower_biome && cave_floor
                }
                (true, BiomePlacementMode::Ceiling) => {
                    manifest.biome_index == upper_biome && cave_ceiling
                }
                (true, BiomePlacementMode::Background) => {
                    manifest.biome_index == this_biome && cave_background
                }
                _ => false,
            };
            if valid {
                if let Some(placement) = distribution.item_to_place(x, y) {
                    placements.push(placement);
                }
            }
        }
    }

    /// Each sector's `BiomeItemPlacement` queue in Vanilla's order, of which
    /// `keep` picks the items the caller handles.
    fn placement_queues(
        &self,
        tiles: &GenerationTileArray,
        distributions: &[BiomeItemDistribution],
        manifests: &[PlantDistributionManifest],
        in_dungeons: bool,
        keep: impl Fn(&BiomeItem) -> bool + Sync,
    ) -> Vec<Vec<BiomeItemPlacement>> {
        let height = self.definition.world_size[1] as i32;
        super::parallel::map(tiles.sectors.len(), 16, |index| {
            let (x_min, x_max, y_min, y_max) = tiles.sector_bounds(index as i32 % tiles.sectors_x, index as i32 / tiles.sectors_x);
            let mut queue = Vec::new();
            for x in x_min..x_max {
                for y in y_min.max(1)..y_max.min(height - 1) {
                    if in_dungeons || tiles.tile(x, y).is_some_and(|tile| tile.dungeon_id == DungeonId::NONE.0) {
                        self.valid_biome_placements_at(x, y, tiles, distributions, manifests, &mut queue);
                    }
                }
            }
            // Vanilla sort(): std::sort on the priority alone, whose order of
            // equal priorities depends on the whole queue; filter afterwards.
            crate::game::cpp_sort::sort_by(&mut queue, |left, right| left.priority < right.priority);
            queue.retain(|placement| keep(&placement.item));
            queue
        })
    }

    /// The dungeon a placement picks from its list, with the seed it is
    /// built from.
    fn selected_microdungeon<'a>(&self, placement: &'a BiomeItemPlacement) -> Option<(u64, &'a str)> {
        let BiomeItem::MicroDungeonNames(names) = &placement.item else { return None; };
        if names.is_empty() { return None; }
        let seed = self.seed_for(placement.position.x, placement.position.y);
        let index = random::static_i32_range(0, names.len() as i32 - 1, &[StaticPart::U64(seed)]) as usize;
        Some((seed, names.get(index)?.as_ref()))
    }

    fn generate_biome_microdungeons(
        &self,
        root: &Arc<RustRoot>,
        geometry: WorldGeometry,
        tiles: &mut GenerationTileArray,
        manifests: &[PlantDistributionManifest],
        distributions: &[BiomeItemDistribution],
        biome_map: &BTreeMap<u8, Arc<BiomeDefinition>>,
        dungeon_generation: &mut DungeonGenerationPlan,
    ) -> Result<()> {
        let width = self.definition.world_size[0] as i32;
        let height = self.definition.world_size[1] as i32;
        let padding = WORLD_SECTOR_SIZE - 1;
        let mut placed_count = 0usize;
        let mut candidate_count = 0usize;
        let mut surface_candidates = 0usize;
        let mut underground_candidates = 0usize;
        let mut surface_placed = 0usize;
        let mut underground_placed = 0usize;
        let mut candidates_by_dungeon = BTreeMap::<String, usize>::new();
        let mut placed_by_dungeon = BTreeMap::<String, usize>::new();
        let mut rejected_by_code = BTreeMap::<String, usize>::new();
        let mut rejection_samples = BTreeMap::<String, String>::new();
        let micro_factory = MicroDungeonFactory::default();
        // Dungeon stamps never change the biome, transition or terrain flags
        // a placement depends on, so all queues are known before the first.
        let queues = self.placement_queues(tiles, distributions, manifests, true,
            |item| matches!(item, BiomeItem::MicroDungeonNames(_)));
        root.worldgen().dungeons().prepare(
            queues.iter().flatten().filter_map(|placement| self.selected_microdungeon(placement)).map(|(_, name)| name).collect(),
            root.assets(),
        );
        let mut queues = queues.into_iter();

        // StarWorldGeneration::generateMicroDungeons: one complete queue per
        // sector, sorted by BiomeItemPlacement::priority. Non-micro item
        // variants remain in the queue but are ignored by this pass.
        for sector_y in 0..tiles.sectors_y {
            for sector_x in 0..tiles.sectors_x {
                let (x_min, x_max, y_min, y_max) = tiles.sector_bounds(sector_x, sector_y);
                let bounds = [
                    x_min.saturating_sub(padding),
                    y_min.saturating_sub(padding),
                    x_max.saturating_add(padding),
                    y_max.saturating_add(padding),
                ];
                for placement in queues.next().expect("one placement queue per sector") {
                    let Some((seed, dungeon_name)) = self.selected_microdungeon(&placement) else { continue; };
                    let dungeon_name = dungeon_name.to_owned();
                    candidate_count = candidate_count.saturating_add(1);
                    let underground = manifests
                        .get(placement.distribution_index)
                        .is_some_and(|manifest| manifest.underground);
                    if underground {
                        underground_candidates = underground_candidates.saturating_add(1);
                    } else {
                        surface_candidates = surface_candidates.saturating_add(1);
                    }
                    *candidates_by_dungeon.entry(dungeon_name.clone()).or_default() += 1;
                    if !root.worldgen().dungeons().contains(&dungeon_name) {
                        tracing::warn!(
                            dungeon = %dungeon_name,
                            x = placement.position.x,
                            y = placement.position.y,
                            "Biome microdungeon references an unavailable dungeon definition"
                        );
                        continue;
                    }

                    let attempt = root.worldgen().dungeons().build_micro_stamp_plan(
                        &micro_factory,
                        &dungeon_name,
                        root.assets(),
                        root.gameplay(),
                        geometry,
                        bounds,
                        placement.position,
                        seed,
                        self.threat_level,
                        DungeonId::BIOME_MICRO_DUNGEON.0,
                        false,
                        |position| {
                            if !(0..height).contains(&position.y) {
                                return Ok(DungeonBaseTile {
                                    foreground_solid: false,
                                    background_solid: false,
                                    liquid: false,
                                    dungeon_id: DungeonId::NONE.0,
                                });
                            }
                            let x = position.x.rem_euclid(width);
                            let tile = tiles
                                .tile(x, position.y)
                                .with_context(|| format!("read microdungeon facade tile ({x}, {})", position.y))?;
                            Ok(DungeonBaseTile {
                                foreground_solid: matches!(tile.collision, 0 | 3 | 4 | 5),
                                background_solid: tile.background_material != EMPTY_MATERIAL_ID,
                                liquid: tiles.liquid(x, position.y).is_some(),
                                dungeon_id: tile.dungeon_id,
                            })
                        },
                    )?;

                    let plan = match attempt {
                        DungeonStampAttempt::Placed(plan) => plan,
                        DungeonStampAttempt::Rejected(rejection) => {
                            *rejected_by_code.entry(rejection.code.clone()).or_default() += 1;
                            rejection_samples.entry(rejection.code.clone()).or_insert_with(|| format!(
                                "dungeon={} pos=({}, {}) part={:?} local={:?} world={:?} reason={}",
                                dungeon_name,
                                placement.position.x,
                                placement.position.y,
                                rejection.part,
                                rejection.local_position,
                                rejection.world_position,
                                rejection.reason,
                            ));
                            continue;
                        }
                    };
                    let stats = plan.stats;
                    let bounding_boxes = plan.bounding_boxes;
                    let modified_positions = plan.modified_tiles;
                    let deferred_entities = plan.deferred_entities;
                    let stamped_tiles = plan.tiles.len();

                    for (position, stamp) in plan.tiles {
                        if !(0..height).contains(&position.y) {
                            continue;
                        }
                        let x = position.x.rem_euclid(width);
                        let mut tile = tiles
                            .tile(x, position.y)
                            .with_context(|| format!("microdungeon tile ({x}, {}) is outside the generation array", position.y))?;
                        let mut liquid = tiles.liquid(x, position.y);
                        let layer = self.layer_at(position.y);
                        let region = layer.region_at(x, width);
                        apply_dungeon_stamp(&mut tile, &mut liquid, &stamp, root.gameplay(), region)?;
                        *tiles
                            .tile_mut(x, position.y)
                            .with_context(|| format!("microdungeon tile ({x}, {}) became unavailable", position.y))? = tile;
                        tiles.set_liquid(x, position.y, liquid)?;
                    }

                    // Vanilla calls replaceBiomeBlocks for each modified tile
                    // immediately after MicroDungeonFactory commits.
                    for position in &modified_positions {
                        if !(0..height).contains(&position.y) {
                            continue;
                        }
                        let x = position.x.rem_euclid(width);
                        let biome_index = tiles.tile(x, position.y).map(|tile| tile.block_biome);
                        let biome = biome_index.and_then(|index| biome_map.get(&index));
                        let solid = if let Some(tile) = tiles.tile_mut(x, position.y) {
                            replace_biome_blocks(tile, biome.map(|biome| biome.blocks()));
                            tile.collision = root
                                .gameplay()
                                .material(tile.foreground_material)
                                .map(|material| collision_byte(material.collision_kind))
                                .with_context(|| {
                                    format!(
                                        "microdungeon produced unknown foreground material ID {}",
                                        tile.foreground_material
                                    )
                                })?;
                            matches!(tile.collision, 0 | 3 | 4 | 5)
                        } else {
                            false
                        };
                        if solid {
                            tiles.set_liquid(x, position.y, None)?;
                        }
                    }

                    let (horizontal_span, vertical_span) = dungeon_spans(geometry, &bounding_boxes);
                    dungeon_generation.reservations.push(DungeonReservationManifest {
                        name: dungeon_name.clone(),
                        layer: "biome-microdungeon".to_owned(),
                        base_height: placement.position.y,
                        anchor_x: placement.position.x,
                        x_variance: 0,
                        seed,
                        dungeon_id: DungeonId::BIOME_MICRO_DUNGEON.0,
                        actual_anchor: [placement.position.x, placement.position.y],
                        protected: false,
                        placed_parts: stats.placed_parts,
                        stamped_tiles,
                        deferred_entities: deferred_entities.len(),
                        bounding_boxes,
                        modified_tiles: modified_positions.len(),
                        horizontal_span,
                        vertical_span,
                        placement_attempts: 1,
                        placed: true,
                        failure_code: None,
                        failure_part: None,
                        failure_local_position: None,
                        failure_position: None,
                        failure_reason: None,
                    });
                    // Microdungeons come with their sector's generation; only
                    // template dungeons load sectors at WorldServer::init.
                    let mut stats = stats;
                    stats.part_bounds.clear();
                    dungeon_generation.stats.push(stats);
                    dungeon_generation.deferred_entities.extend(deferred_entities);
                    placed_count = placed_count.saturating_add(1);
                    if underground {
                        underground_placed = underground_placed.saturating_add(1);
                    } else {
                        surface_placed = surface_placed.saturating_add(1);
                    }
                    *placed_by_dungeon.entry(dungeon_name.clone()).or_default() += 1;
                }
            }
        }

        tracing::info!(
            world = %self.profile.world_id,
            candidates = candidate_count,
            placed = placed_count,
            surface_candidates,
            surface_placed,
            underground_candidates,
            underground_placed,
            ?candidates_by_dungeon,
            ?placed_by_dungeon,
            ?rejected_by_code,
            ?rejection_samples,
            "Vanilla BiomeItemDistribution MicroDungeon pass completed"
        );
        Ok(())
    }

    /// Materialize the DungeonGenerator writer phases that create world
    /// population rather than tiles. This mirrors `DungeonGeneratorWorld`:
    /// explicit Objects first, then `biometree`, then `biomeitems`. Unsupported
    /// runtime families (vehicles, wires, items, stagehands, actors) remain as
    /// typed deferred descriptors for their existing authorities.
    #[allow(clippy::type_complexity)]
    fn generate_dungeon_population(
        &self,
        root: &RustRoot,
        tiles: &mut GenerationTileArray,
        distributions: &[BiomeItemDistribution],
        manifests: &[PlantDistributionManifest],
        dungeon_generation: &mut DungeonGenerationPlan,
    ) -> Result<(
        Vec<GeneratedPlantDescriptor>,
        Vec<GeneratedObjectDescriptor>,
        PlantSpaces,
        OccupiedObjectSpaces,
    )> {
        let mut generated_plants = Vec::new();
        let mut generated_objects = Vec::new();
        let mut occupied_plant_spaces = PlantSpaces::default();
        let mut occupied_object_spaces = OccupiedObjectSpaces::default();
        let no_protected_ids = BTreeSet::new();
        let mut remaining = Vec::new();
        let mut explicit_objects = Vec::new();
        let mut biome_trees = Vec::new();
        let mut biome_items = Vec::new();

        for descriptor in std::mem::take(&mut dungeon_generation.deferred_entities) {
            match descriptor.family.trim().to_ascii_lowercase().as_str() {
                "object" => explicit_objects.push(descriptor),
                "biometree" => biome_trees.push(descriptor),
                "biomeitems" => biome_items.push(descriptor),
                _ => remaining.push(descriptor),
            }
        }

        let tile_position = |position: [f32; 2]| {
            TilePos::new(
                position[0].round() as i32,
                position[1].round() as i32,
            )
        };

        // DungeonGenerator Phase::Object. Protection is intentionally ignored
        // here: Vanilla places dungeon-owned Objects while constructing the
        // dungeon and only then exposes the protected region to gameplay.
        for descriptor in explicit_objects {
            let position = tile_position(descriptor.position);
            let direction = if descriptor
                .direction
                .as_deref()
                .is_some_and(|value| value.eq_ignore_ascii_case("right"))
            {
                1u8
            } else {
                0u8
            };
            let parameters = if descriptor.parameters.is_null() {
                json!({})
            } else {
                descriptor.parameters.clone()
            };
            let seed = self.seed_for(position.x, position.y);
            match self.place_generated_object_with_direction(
                root,
                tiles,
                position,
                seed,
                &descriptor.name,
                parameters,
                &format!("dungeon-object:{}", descriptor.source_part),
                direction,
                &no_protected_ids,
                &occupied_plant_spaces,
                &mut occupied_object_spaces,
            ) {
                Ok(Some(object)) => generated_objects.push(object),
                Ok(None) => {
                    let reason = self.generated_object_rejection_summary(
                        root, tiles, position, &descriptor.name, descriptor.parameters.clone(), direction,
                        &no_protected_ids, &occupied_plant_spaces, &occupied_object_spaces,
                    ).unwrap_or_else(|error| format!("diagnostic-error: {error:#}"));
                    tracing::warn!(
                        object = %descriptor.name,
                        x = position.x,
                        y = position.y,
                        source_part = %descriptor.source_part,
                        reason = %reason,
                        "Vanilla dungeon Object brush had no valid Object orientation"
                    );
                },
                Err(error) => tracing::warn!(
                    object = %descriptor.name,
                    x = position.x,
                    y = position.y,
                    source_part = %descriptor.source_part,
                    error = %format!("{error:#}"),
                    "Vanilla dungeon Object brush could not be materialized"
                ),
            }
        }

        self.place_dungeon_biome_brushes(
            root, tiles, distributions, manifests, biome_trees, biome_items,
            &mut occupied_plant_spaces, &mut occupied_object_spaces,
            &mut generated_plants, &mut generated_objects,
        )?;

        dungeon_generation.deferred_entities = remaining;
        tracing::info!(
            world = %self.profile.world_id,
            generated_plants = generated_plants.len(),
            generated_objects = generated_objects.len(),
            remaining_deferred = dungeon_generation.deferred_entities.len(),
            "Dungeon Object/BiomeTree/BiomeItems writer phases materialized"
        );
        Ok((
            generated_plants,
            generated_objects,
            occupied_plant_spaces,
            occupied_object_spaces,
        ))
    }

    /// StarWorldGeneration::prepareSector natural population pass.
    ///
    /// For 0.35.1 the complete queue is attempted. This intentionally removes
    /// the old `candidates.first()` shortcut which discarded almost every
    /// secondary decoration distribution and made worlds look empty.
    fn generate_vanilla_biome_population(
        &self,
        root: &RustRoot,
        tiles: &mut GenerationTileArray,
        distributions: &[BiomeItemDistribution],
        manifests: &[PlantDistributionManifest],
        protected_dungeon_ids: &BTreeSet<u16>,
        mut occupied_plant_spaces: PlantSpaces,
        mut occupied_object_spaces: OccupiedObjectSpaces,
    ) -> Result<(
        Vec<GeneratedPlantDescriptor>,
        Vec<GeneratedObjectDescriptor>,
        crate::diagnostics::inspectors::farmable_crop_placing::FarmableCropPlacingInspection,
    )> {
        let height = self.definition.world_size[1] as i32;
        let mut generated_plants = Vec::new();
        let mut generated_objects = Vec::new();
        let mut plant_candidates = 0usize;
        let mut object_candidates = 0usize;
        let mut treasure_candidates = 0usize;
        let mut plants_rejected = 0usize;
        let mut plant_build_failures = 0usize;
        let mut plant_placement_rejections = BTreeMap::<&'static str, usize>::new();
        let mut plant_rejection_samples = BTreeMap::<&'static str, String>::new();
        let mut plant_build_failure_sample: Option<String> = None;
        let mut objects_rejected = 0usize;
        let mut object_selected_by_name = BTreeMap::<String, usize>::new();
        let mut object_placed_by_name = BTreeMap::<String, usize>::new();
        let mut object_rejected_by_name = BTreeMap::<String, usize>::new();
        let mut treasures_resolved = 0usize;
        let mut farmable_crop_inspection = crate::diagnostics::inspectors::farmable_crop_placing::FarmableCropPlacingInspection::build(
            root,
            &self.profile.world_id,
            self.primary_biome.name.as_ref(),
            self.threat_level,
            manifests,
            distributions,
        );

        // Placing plants and objects changes neither a tile's dungeon nor what
        // a placement depends on. Vanilla suppresses normal population in
        // every dungeon tile (including biome microdungeons).
        let queues = self.placement_queues(tiles, distributions, manifests, false, |_| true);
        // Reading a plant's footprint from its images is the slow part and
        // depends on nothing already placed.
        let footprints = super::parallel::map(queues.len(), 16, |index| {
            queues[index].iter().map(|placement| match &placement.item {
                BiomeItem::Plant(item) => {
                    let seed = self.seed_for(placement.position.x, placement.position.y);
                    Some(build_plant_authority(root.assets(), item, seed, placement.position))
                }
                _ => None,
            }).collect::<Vec<_>>()
        });
        let mut queues = queues.into_iter().zip(footprints);
        for _sector_y in 0..tiles.sectors_y {
            for _sector_x in 0..tiles.sectors_x {
                let (queue, footprints) = queues.next().expect("one placement queue per sector");
                for (placement, footprint) in queue.into_iter().zip(footprints) {
                    let seed = self.seed_for(placement.position.x, placement.position.y);
                    match &placement.item {
                        BiomeItem::Plant(_) => {
                            plant_candidates = plant_candidates.saturating_add(1);
                            let authority = match footprint.expect("every plant has a footprint") {
                                Ok(authority) => authority,
                                Err(error) => {
                                    plants_rejected = plants_rejected.saturating_add(1);
                                    plant_build_failures = plant_build_failures.saturating_add(1);
                                    if plant_build_failure_sample.is_none() {
                                        plant_build_failure_sample = Some(format!(
                                            "pos=({}, {}) distribution={} error={error:#}",
                                            placement.position.x,
                                            placement.position.y,
                                            placement.distribution_index,
                                        ));
                                    }
                                    tracing::trace!(
                                        x = placement.position.x,
                                        y = placement.position.y,
                                        error = %error,
                                        "Biome Plant variant could not be constructed"
                                    );
                                    continue;
                                }
                            };
                            match self.place_generated_plant(
                                root,
                                tiles,
                                placement.position,
                                &authority,
                                &mut occupied_plant_spaces,
                                &occupied_object_spaces,
                                false,
                            )? {
                                PlantPlacementOutcome::Placed => {
                                    generated_plants.push(GeneratedPlantDescriptor {
                                        distribution_index: placement.distribution_index as u32,
                                        position: [placement.position.x, placement.position.y],
                                        selection_position: Some([placement.position.x, placement.position.y]),
                                        force_first_tree: false,
                                        seed,
                                    });
                                }
                                PlantPlacementOutcome::Rejected(reason) => {
                                    plants_rejected = plants_rejected.saturating_add(1);
                                    let name = reason.name();
                                    *plant_placement_rejections.entry(name).or_default() += 1;
                                    plant_rejection_samples.entry(name).or_insert_with(|| format!(
                                        "pos=({}, {}) ceiling={} spaces={:?} roots={:?}",
                                        placement.position.x,
                                        placement.position.y,
                                        authority.ceiling,
                                        authority.spaces,
                                        authority.roots,
                                    ));
                                }
                            }
                        }
                        BiomeItem::ObjectPool(pool) => {
                            object_candidates = object_candidates.saturating_add(1);
                            let Some(entry) = pool.select(seed) else {
                                objects_rejected = objects_rejected.saturating_add(1);
                                continue;
                            };
                            *object_selected_by_name.entry(entry.object_name.to_string()).or_default() += 1;
                            match self.place_generated_object(
                                root,
                                tiles,
                                placement.position,
                                seed,
                                entry.object_name.as_ref(),
                                entry.parameters.clone(),
                                "biome-object-pool",
                                protected_dungeon_ids,
                                &occupied_plant_spaces,
                                &mut occupied_object_spaces,
                            ) {
                                Ok(Some(descriptor)) => {
                                    *object_placed_by_name.entry(entry.object_name.to_string()).or_default() += 1;
                                    generated_objects.push(descriptor);
                                }
                                Ok(None) => {
                                    objects_rejected = objects_rejected.saturating_add(1);
                                    *object_rejected_by_name.entry(entry.object_name.to_string()).or_default() += 1;
                                    farmable_crop_inspection.record_rejection(
                                        entry.object_name.as_ref(),
                                        "no-valid-orientation",
                                        Some(format!("position=({}, {})", placement.position.x, placement.position.y)),
                                    );
                                }
                                Err(error) => {
                                    objects_rejected = objects_rejected.saturating_add(1);
                                    *object_rejected_by_name.entry(entry.object_name.to_string()).or_default() += 1;
                                    farmable_crop_inspection.record_rejection(
                                        entry.object_name.as_ref(),
                                        "placement-error",
                                        Some(format!("position=({}, {}) error={error:#}", placement.position.x, placement.position.y)),
                                    );
                                    tracing::trace!(
                                        object = %entry.object_name,
                                        x = placement.position.x,
                                        y = placement.position.y,
                                        error = %error,
                                        "Biome ObjectPool candidate rejected"
                                    );
                                }
                            }
                        }
                        BiomeItem::TreasureBoxSet(set) => {
                            treasure_candidates = treasure_candidates.saturating_add(1);
                            // createTreasureChest performs its chest/container
                            // selection from this same block seed. Persist the
                            // resolved container as a normal generated Object;
                            // Container authority can consume it once its full
                            // subtype wire creation path is admitted.
                            let selected = root.treasure().select_treasure_chest(
                                set,
                                self.threat_level,
                                seed,
                            );
                            let Ok(Some((container, treasure_pool))) = selected else {
                                continue;
                            };
                            let parameters = json!({"treasurePools": [treasure_pool], "treasureSeed": seed});
                            match self.place_generated_object(
                                root,
                                tiles,
                                placement.position,
                                seed,
                                &container,
                                parameters,
                                "biome-treasure-box",
                                protected_dungeon_ids,
                                &occupied_plant_spaces,
                                &mut occupied_object_spaces,
                            ) {
                                Ok(Some(descriptor)) => {
                                    treasures_resolved = treasures_resolved.saturating_add(1);
                                    generated_objects.push(descriptor);
                                }
                                Ok(None) => objects_rejected = objects_rejected.saturating_add(1),
                                Err(error) => {
                                    objects_rejected = objects_rejected.saturating_add(1);
                                    tracing::trace!(
                                        treasure_set = %set,
                                        container = %container,
                                        x = placement.position.x,
                                        y = placement.position.y,
                                        error = %error,
                                        "Biome TreasureBoxSet candidate rejected"
                                    );
                                }
                            }
                        }
                        BiomeItem::MicroDungeonNames(_) => {
                            // MicroDungeon variants are consumed only by the
                            // earlier generateMicroDungeons pass in Vanilla.
                        }
                    }
                }
            }
        }

        farmable_crop_inspection.finish_counts(
            &object_selected_by_name,
            &object_placed_by_name,
            &object_rejected_by_name,
        );
        let farmable_crop_summary = farmable_crop_inspection.concise_summary();
        let object_selected_top = top_string_counts(&object_selected_by_name, 32);
        let object_placed_top = top_string_counts(&object_placed_by_name, 32);
        let object_rejected_top = top_string_counts(&object_rejected_by_name, 32);

        tracing::info!(
            world = %self.profile.world_id,
            plant_candidates,
            plants_placed = generated_plants.len(),
            plants_rejected,
            plant_build_failures,
            ?plant_build_failure_sample,
            ?plant_placement_rejections,
            ?plant_rejection_samples,
            object_candidates,
            treasure_candidates,
            treasures_resolved,
            objects_placed = generated_objects.len(),
            objects_rejected,
            object_selected_unique = object_selected_by_name.len(),
            object_placed_unique = object_placed_by_name.len(),
            ?object_selected_top,
            ?object_placed_top,
            ?object_rejected_top,
            farmable_crop_inspector = %farmable_crop_summary,
            "Vanilla sector BiomeItem population queue completed"
        );
        Ok((generated_plants, generated_objects, farmable_crop_inspection))
    }


}

fn top_string_counts(counts: &BTreeMap<String, usize>, limit: usize) -> Vec<(String, usize)> {
    let mut entries = counts.iter().map(|(name, count)| (name.clone(), *count)).collect::<Vec<_>>();
    entries.sort_unstable_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    entries.truncate(limit);
    entries
}

fn is_real_material(material: u16) -> bool { material < FIRST_META_MATERIAL_ID }

pub(crate) fn connectable_material(material: u16) -> bool {
    material != NULL_MATERIAL_ID
        && material != EMPTY_MATERIAL_ID
        && material != BOUNDARY_MATERIAL_ID
}

/// The area one cave liquid fill may look at: a flat grid of marks around a
/// sector, reused from one sector to the next.
#[derive(Default)]
struct CaveBasin {
    /// Inclusive x and y minimum, x and y maximum.
    bounds: [i32; 4],
    rows: i32,
    marks: Vec<u8>,
}

impl CaveBasin {
    const CANDIDATE: u8 = 1;
    const BAD: u8 = 2;
    const VISITED: u8 = 4;
    /// Liquid or solid: what holds the neighbouring liquid in place.
    const FILLED: u8 = 8;
    /// A candidate that already belongs to a pool.
    const POOLED: u8 = 16;

    fn reset(&mut self, bounds: [i32; 4]) {
        self.bounds = bounds;
        self.rows = bounds[3] - bounds[1] + 1;
        self.marks.clear();
        self.marks.resize(((bounds[2] - bounds[0] + 1) * self.rows) as usize, 0);
    }

    fn contains(&self, position: TilePos) -> bool {
        (self.bounds[0]..=self.bounds[2]).contains(&position.x) && (self.bounds[1]..=self.bounds[3]).contains(&position.y)
    }

    fn index(&self, position: TilePos) -> Option<usize> {
        self.contains(position).then(|| ((position.x - self.bounds[0]) * self.rows + position.y - self.bounds[1]) as usize)
    }

    fn has(&self, position: TilePos, marks: u8) -> bool {
        self.index(position).is_some_and(|index| self.marks[index] & marks != 0)
    }

    fn set(&mut self, position: TilePos, mark: u8) {
        if let Some(index) = self.index(position) { self.marks[index] |= mark; }
    }

    fn clear(&mut self, position: TilePos, mark: u8) {
        if let Some(index) = self.index(position) { self.marks[index] &= !mark; }
    }

    fn any(&self, mark: u8) -> bool { self.marks.iter().any(|marks| marks & mark != 0) }

    /// Marked positions in `TilePos` order (x, then y).
    fn positions(&self, mark: u8) -> impl Iterator<Item = TilePos> + '_ {
        let (x, y, rows) = (self.bounds[0], self.bounds[1], self.rows);
        self.marks.iter().enumerate().filter(move |(_, marks)| **marks & mark != 0)
            .map(move |(index, _)| TilePos::new(x + index as i32 / rows, y + index as i32 % rows))
    }
}

/// Pressure of every candidate below the level its pool can hold, in
/// `TilePos` order.
fn determine_liquid_level(candidates: &[TilePos], basin: &mut CaveBasin, width: i32) -> Vec<(TilePos, f32)> {
    let mut results = Vec::new();
    let mut pool = Vec::new();
    for start in candidates {
        if basin.has(*start, CaveBasin::POOLED) { continue; }
        pool.clear();
        pool.push(*start);
        basin.set(*start, CaveBasin::POOLED);
        let mut next = 0;
        while let Some(node) = pool.get(next).copied() {
            next += 1;
            for neighbour in [
                TilePos::new(node.x, node.y + 1),
                TilePos::new(node.x, node.y - 1),
                TilePos::new((node.x + 1).rem_euclid(width), node.y),
                TilePos::new((node.x - 1).rem_euclid(width), node.y),
            ] {
                if basin.has(neighbour, CaveBasin::CANDIDATE) && !basin.has(neighbour, CaveBasin::POOLED) {
                    basin.set(neighbour, CaveBasin::POOLED);
                    pool.push(neighbour);
                }
            }
        }
        level_liquid_pool(&pool, basin, &mut results);
    }
    results.sort_unstable_by_key(|(position, _)| *position);
    results
}

fn level_liquid_pool(pool: &[TilePos], basin: &CaveBasin, results: &mut Vec<(TilePos, f32)>) {
    let filled = |x: i32, y: i32| basin.has(TilePos::new(x, y), CaveBasin::FILLED);
    let mut max_y = i32::MIN;
    let mut min_y = i32::MAX;
    for droplet in pool {
        if filled(droplet.x + 1, droplet.y) && filled(droplet.x - 1, droplet.y) && filled(droplet.x, droplet.y - 1) {
            max_y = max_y.max(droplet.y);
            if !filled(droplet.x, droplet.y + 1) {
                min_y = min_y.min(droplet.y);
            }
        } else {
            min_y = min_y.min(droplet.y - 1);
        }
    }
    let liquid_level = max_y.min(min_y);
    for droplet in pool {
        let pressure = liquid_level.saturating_sub(droplet.y);
        if pressure >= 0 {
            results.push((*droplet, 1.0 + pressure as f32));
        }
    }
}


#[derive(Clone)]
struct BlockNoise {
    horizontal_noise: Perlin,
    vertical_noise: Perlin,
    x_noise: Perlin,
    y_noise: Perlin,
}

impl BlockNoise {
    fn build(config: &JsonValue, seed: u64) -> Result<Self> {
        let object = config
            .as_object()
            .context("resolved.blockNoise must be an object")?;
        let perlin = |key: &str, label: &'static str| -> Result<Perlin> {
            let value = object
                .get(key)
                .with_context(|| format!("resolved.blockNoise.{key} is required"))?;
            Perlin::from_json(
                value,
                random::static_u64(&[
                    random::StaticPart::U64(seed),
                    random::StaticPart::Str(label),
                ]),
                &format!("resolved.blockNoise.{key}"),
            )
        };
        Ok(Self {
            horizontal_noise: perlin("horizontalNoise", "HorizontalNoise")?,
            vertical_noise: perlin("verticalNoise", "VerticalNoise")?,
            x_noise: perlin("noise", "XNoise")?,
            // Vanilla intentionally uses lowercase y in this seed label.
            y_noise: perlin("noise", "yNoise")?,
        })
    }

    fn to_json(&self) -> JsonValue {
        json!({
            "horizontalNoise": self.horizontal_noise.to_json(),
            "verticalNoise": self.vertical_noise.to_json(),
            "xNoise": self.x_noise.to_json(),
            "yNoise": self.y_noise.to_json()
        })
    }

    fn apply(&self, input: [i32; 2], world_size: [u32; 2]) -> [i32; 2] {
        let angle = input[0] as f32 / world_size[0] as f32 * std::f32::consts::TAU;
        let xc = angle.sin() / std::f32::consts::TAU * world_size[0] as f32;
        let zc = angle.cos() / std::f32::consts::TAU * world_size[0] as f32;
        let noise_x = (input[0] as f32
            + self.horizontal_noise.get1(input[1] as f32)
            + self.x_noise.get3(xc, input[1] as f32, zc))
            .floor() as i32;
        let noise_y = (input[1] as f32
            + self.vertical_noise.get2(xc, zc)
            + self.y_noise.get3(xc, input[1] as f32, zc))
            .floor() as i32;
        [noise_x, noise_y.clamp(0, world_size[1] as i32)]
    }
}

#[derive(Clone, Copy)]
struct RegionWeighting<'a> {
    weight: f32,
    x_value: i32,
    region: &'a RegionPlan,
}

/// At most three horizontal neighbours in each of two layers. Computed
/// several times for every tile, so it must not allocate.
type RegionWeightings<'a> = SmallVec<[RegionWeighting<'a>; 6]>;

impl LayerPlan {
    fn primary_weighting(&self, x: i32, width: i32) -> RegionWeighting<'_> {
        let local = x.rem_euclid(width);
        let index = self.boundaries.partition_point(|boundary| *boundary < local).min(self.cells.len() - 1);
        RegionWeighting { weight: 1.0, x_value: local, region: self.cells[index].as_ref() }
    }

    fn append_horizontal_weightings<'a>(
        &'a self,
        x: i32,
        width: i32,
        blend: f32,
        factor: f32,
        output: &mut RegionWeightings<'a>,
    ) {
        if self.cells.is_empty() || factor <= 0.0 {
            return;
        }

        let local_x = x.rem_euclid(width);
        let inner_index = self
            .boundaries
            .partition_point(|boundary| *boundary < local_x)
            .min(self.cells.len() - 1);
        let (left_index, left_x) = if inner_index == 0 {
            (self.cells.len() - 1, local_x + width)
        } else {
            (inner_index - 1, local_x)
        };
        let (right_index, right_x) = if inner_index >= self.cells.len() - 1 {
            (0, local_x - width)
        } else {
            (inner_index + 1, local_x)
        };

        let cell_weight = |index: usize, sample_x: i32| -> f32 {
            let x_min = if index > 0 {
                self.boundaries[index - 1]
            } else {
                0
            };
            let x_max = if index < self.boundaries.len() {
                self.boundaries[index]
            } else {
                width
            };
            if sample_x as f32 > (x_min + x_max) as f32 / 2.0 {
                (0.5 - (sample_x - x_max) as f32 / blend).clamp(0.0, 1.0)
            } else {
                (0.5 - (x_min - sample_x) as f32 / blend).clamp(0.0, 1.0)
            }
        };

        let inner_weight = cell_weight(inner_index, local_x);
        let left_weight = cell_weight(left_index, left_x);
        let right_weight = cell_weight(right_index, right_x);
        let total_weight = inner_weight + left_weight + right_weight;
        if total_weight <= 0.0 {
            return;
        }

        for (index, sample_x, raw_weight) in [
            (inner_index, local_x, inner_weight),
            (left_index, left_x, left_weight),
            (right_index, right_x, right_weight),
        ] {
            let weight = raw_weight * factor / total_weight;
            if weight > 0.0 {
                output.push(RegionWeighting {
                    weight,
                    x_value: sample_x,
                    region: self.cells[index].as_ref(),
                });
            }
        }
    }

    fn region_at(&self, x: i32, width: i32) -> &Arc<RegionPlan> {
        let local = x.rem_euclid(width);
        // Vanilla uses lower_bound: a coordinate exactly on a boundary belongs
        // to the cell at that boundary, while the extra wrapped cell covers
        // the interval after the last boundary.
        let index = self.boundaries.partition_point(|boundary| *boundary < local);
        &self.cells[index.min(self.cells.len() - 1)]
    }

    fn manifest(&self) -> LayerManifest {
        LayerManifest {
            name: self.name.clone(),
            minimum_height: self.minimum_height,
            base_height: self.base_height,
            offset: self.offset,
            boundaries: self.boundaries.clone(),
            region_names: self.cells.iter().map(|cell| cell.name.clone()).collect(),
            biomes: self.cells.iter().map(|cell| cell.biome.name.to_string()).collect(),
            dungeons: self.dungeons.clone(),
        }
    }
}


fn build_player_start_search_regions(
    surface: &LayerPlan,
    primary_biome: &str,
    world_size: [u32; 2],
    y_range: i32,
) -> Vec<[i32; 4]> {
    let width = world_size[0] as i32;
    let height = world_size[1] as i32;
    let mut output = Vec::new();
    let mut last_boundary = 0i32;
    for (index, region) in surface.cells.iter().enumerate() {
        let next_boundary = surface
            .boundaries
            .get(index)
            .copied()
            .unwrap_or(width)
            .clamp(0, width);
        let left = last_boundary.clamp(0, width);
        if region.biome.name.as_ref() == primary_biome && next_boundary > left {
            output.push([
                left,
                (surface.base_height - y_range).max(0),
                next_boundary,
                (surface.base_height + y_range).min(height),
            ]);
        }
        last_boundary = next_boundary;
    }
    output
}

fn region_to_client_json(region: &RegionPlan) -> JsonValue {
    json!({
        "terrainSelectorIndex": region.terrain_selector_index,
        "foregroundCaveSelectorIndex": region.foreground_cave_selector_index,
        "backgroundCaveSelectorIndex": region.background_cave_selector_index,
        "blockBiomeIndex": region.biome_index,
        "environmentBiomeIndex": region.environment_biome_index,
        "caveLiquid": region.cave_liquid,
        "caveLiquidSeedDensity": region.cave_liquid_seed_density,
        "oceanLiquid": region.ocean_liquid,
        "oceanLiquidLevel": region.ocean_liquid_level,
        "encloseLiquids": region.enclose_liquids,
        "fillMicrodungeons": region.fill_microdungeons,
        "subBlockSelectorIndexes": region.sub_block_selector_indexes,
        "foregroundOreSelectorIndexes": region.foreground_ore_selector_indexes,
        "backgroundOreSelectorIndexes": region.background_ore_selector_indexes
    })
}

fn build_region_data(
    world_size: [u32; 2],
    layers: &[LayerPlan],
    registry: &LayoutRegistry,
    region_blending: f32,
    block_noise: Option<&BlockNoise>,
    blend_noise: Option<&Perlin>,
    player_start_search_regions: &[[i32; 4]],
) -> Result<JsonValue> {
    let biomes = registry
        .biomes
        .iter()
        .map(|biome| biome.to_client_json())
        .collect::<Vec<_>>();

    let mut layer_stores = Vec::with_capacity(layers.len());
    for layer in layers {
        let cells = layer
            .cells
            .iter()
            .map(|region| region_to_client_json(region))
            .collect::<Vec<_>>();
        layer_stores.push(json!({
            "yStart": layer.minimum_height,
            "boundaries": layer.boundaries,
            "cells": cells
        }));
    }

    Ok(json!({
        "worldSize": world_size,
        "biomes": biomes,
        "terrainSelectors": registry.terrain_selectors,
        "layers": layer_stores,
        "regionBlending": region_blending,
        "blockNoise": block_noise.map(BlockNoise::to_json),
        "blendNoise": blend_noise.map(Perlin::to_json),
        "playerStartSearchRegions": player_start_search_regions
    }))
}

fn exact_optional_region_name(
    value: Option<&JsonValue>,
    seed: u64,
    layer_name: &str,
    region_name: &str,
    path: &str,
) -> Result<Option<String>> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let values = value
        .as_array()
        .with_context(|| format!("{path} must be an array"))?;
    if values.is_empty() {
        return Ok(None);
    }
    let index = random::static_i32_range(
        0,
        values.len().saturating_sub(1) as i32,
        &[
            random::StaticPart::U64(seed),
            random::StaticPart::Str(layer_name),
            random::StaticPart::Str(region_name),
        ],
    ) as usize;
    Ok(Some(
        values[index]
            .as_str()
            .with_context(|| format!("{path}[{index}] must be a string"))?
            .to_owned(),
    ))
}

fn exact_optional_string(
    value: Option<&JsonValue>,
    parts: &[random::StaticPart<'_>],
    path: &str,
) -> Result<Option<String>> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let values = value
        .as_array()
        .with_context(|| format!("{path} must be an array"))?;
    if values.is_empty() {
        return Ok(None);
    }
    let index = random::static_i32_range(
        0,
        values.len().saturating_sub(1) as i32,
        parts,
    ) as usize;
    match &values[index] {
        JsonValue::Null => Ok(None),
        JsonValue::String(value) if value.is_empty() => Ok(None),
        JsonValue::String(value) => Ok(Some(value.clone())),
        _ => bail!("{path}[{index}] must be a string or null"),
    }
}

fn exact_shuffle<T>(values: &mut [T], seed: u64, layer_name: &str, label: &str) {
    if values.len() < 2 {
        return;
    }
    let mut mix = 0i32;
    for maximum in (2..=values.len()).rev() {
        mix += 1;
        let selected = random::static_u32_range(
            0,
            maximum.saturating_sub(1) as u32,
            &[
                random::StaticPart::I32(mix),
                random::StaticPart::U64(seed),
                random::StaticPart::Str(layer_name),
                random::StaticPart::Str(label),
            ],
        ) as usize;
        values.swap(maximum - 1, selected.min(maximum - 1));
    }
}

#[allow(clippy::too_many_arguments)]
/// Vanilla `generateTerrestrialWorldParameters` layer choice (TerrestrialLayer).
#[allow(clippy::too_many_arguments)]
fn choose_layer(
    name: &str,
    config: &JsonMap<String, JsonValue>,
    terrestrial: &TerrestrialDatabase,
    seed: u64,
    threat_level: f32,
    gameplay: &GameplayDatabases,
) -> Result<LayerChoice> {
    let minimum_height = number_i32(config.get("layerLevel"), &format!("layer '{name}'.layerLevel"))?;
    let base_height = number_i32(config.get("baseHeight"), &format!("layer '{name}'.baseHeight"))?;
    let primary_names = string_array(
        config
            .get("primaryRegion")
            .with_context(|| format!("layer '{name}'.primaryRegion is required"))?,
        &format!("layer '{name}'.primaryRegion"),
    )?;
    let primary_index = random::static_i32_range(
        0,
        primary_names.len().saturating_sub(1) as i32,
        &[
            random::StaticPart::U64(seed),
            random::StaticPart::Str(name),
            random::StaticPart::Str("PrimaryRegionSelection"),
        ],
    ) as usize;
    let primary_name = primary_names[primary_index].clone();
    let primary_config = terrestrial.region(&primary_name)?;

    let primary_region = choose_region(&primary_name, primary_config, name, base_height, seed, threat_level, gameplay)?;
    let primary_sub_name = exact_optional_region_name(
        primary_config.get("subRegion"),
        seed,
        name,
        &primary_name,
        &format!("layer '{name}' primary region '{primary_name}'.subRegion"),
    )?
    .unwrap_or_else(|| primary_name.clone());
    let primary_sub_config =
        terrestrial.region(&primary_sub_name)?;
    let primary_sub_region = choose_region(&primary_sub_name, primary_sub_config, name, base_height, seed, threat_level, gameplay)?;

    let secondary_count_range = integer_pair_u32(
        config.get("secondaryRegionCount").with_context(|| {
            format!("layer '{name}'.secondaryRegionCount is required")
        })?,
        &format!("layer '{name}'.secondaryRegionCount"),
    )?;
    let secondary_count = random::static_i32_range(
        secondary_count_range[0] as i32,
        secondary_count_range[1] as i32,
        &[
            random::StaticPart::U64(seed),
            random::StaticPart::Str(name),
            random::StaticPart::Str("SecondaryRegionCount"),
        ],
    )
    .max(0) as usize;
    let mut secondary_names = config
        .get("secondaryRegions")
        .map(|value| string_array(value, &format!("layer '{name}'.secondaryRegions")))
        .transpose()?
        .unwrap_or_default();
    exact_shuffle(
        &mut secondary_names,
        seed,
        name,
        "SecondaryRegionShuffle",
    );
    secondary_names.truncate(secondary_count.min(secondary_names.len()));

    let secondary_region_size_range = numeric_pair(
        config.get("secondaryRegionSize"),
        &format!("layer '{name}'.secondaryRegionSize"),
    )?;
    let sub_region_size_range = numeric_pair(
        config.get("subRegionSize"),
        &format!("layer '{name}'.subRegionSize"),
    )?;
    if sub_region_size_range[1] >= 1.0 {
        bail!("layer '{name}'.subRegionSize must remain below 1.0");
    }

    let mut secondary_regions = Vec::with_capacity(secondary_names.len());
    let mut secondary_sub_regions = Vec::with_capacity(secondary_names.len());
    for secondary_name in &secondary_names {
        let secondary_config =
            terrestrial.region(secondary_name)?;
        secondary_regions.push(choose_region(secondary_name, secondary_config, name, base_height, seed, threat_level, gameplay)?);
        let sub_name = exact_optional_region_name(
            secondary_config.get("subRegion"),
            seed,
            name,
            secondary_name,
            &format!("layer '{name}' secondary region '{secondary_name}'.subRegion"),
        )?
        .unwrap_or_else(|| secondary_name.clone());
        let sub_config = terrestrial.region(&sub_name)?;
        secondary_sub_regions.push(choose_region(&sub_name, sub_config, name, base_height, seed, threat_level, gameplay)?);
    }

    let dungeons =
        select_dungeons(config.get("dungeons"), config.get("dungeonCountRange"), seed, name)?;
    let dungeon_x_variance = config
        .get("dungeonXVariance")
        .map(|value| value.star_i32())
        .transpose()
        .context("dungeonXVariance must use Vanilla Json::getInt semantics")?
        .unwrap_or(0);

    Ok(LayerChoice {
        name: name.to_owned(),
        minimum_height,
        base_height,
        primary_region,
        primary_sub_region,
        secondary_regions,
        secondary_sub_regions,
        secondary_region_size_range,
        sub_region_size_range,
        dungeons,
        dungeon_x_variance,
    })
}

/// `WorldLayout::addLayer` for a chosen layer.
#[allow(clippy::too_many_arguments)]
fn build_layer(
    choice: &LayerChoice,
    seed: u64,
    world_width: u32,
    threat_level: f32,
    root: &RustRoot,
    layout_registry: &mut LayoutRegistry,
    use_secondary_environment_biome_index: bool,
) -> Result<LayerPlan> {
    let name = choice.name.as_str();
    let (minimum_height, base_height) = (choice.minimum_height, choice.base_height);
    let (secondary_region_size_range, sub_region_size_range) =
        (choice.secondary_region_size_range, choice.sub_region_size_range);
    let compile = |region: &RegionChoice, registry: &mut LayoutRegistry| compile_region(
        region, name, base_height, seed, world_width, threat_level, root, registry);
    // WorldLayout::addLayer intentionally builds the primary region once to
    // capture its environment biome index and then builds it again for the
    // actual cell. This extra construction also registers a Biome and all
    // top-level selectors, so it is observable in the serialized layout.
    let primary_environment_biome_index = compile(&choice.primary_region, layout_registry)?.environment_biome_index;
    let primary_region = Arc::new(compile(&choice.primary_region, layout_registry)?);
    let primary_sub_region = with_environment_biome_index(
        Arc::new(compile(&choice.primary_sub_region, layout_registry)?),
        primary_region.environment_biome_index,
    );
    let mut secondary_regions = Vec::with_capacity(choice.secondary_regions.len());
    let mut secondary_sub_regions = Vec::with_capacity(choice.secondary_regions.len());
    for (region, sub) in choice.secondary_regions.iter().zip(&choice.secondary_sub_regions) {
        let secondary_region = Arc::new(compile(region, layout_registry)?);
        let secondary_sub_region = with_environment_biome_index(
            Arc::new(compile(sub, layout_registry)?),
            secondary_region.environment_biome_index,
        );
        secondary_regions.push(secondary_region);
        secondary_sub_regions.push(secondary_sub_region);
    }

    // `WorldLayout::addLayer` calls staticRandomFloatRange twice for every
    // region/sub-region triple, with a monotonically increasing integer mix.
    let mut mix = 0i32;
    let mut groups = Vec::<(Arc<RegionPlan>, Arc<RegionPlan>, f32, f32)>::new();
    mix += 1;
    let primary_size = random::static_f32_range(
        1.0,
        1.0,
        &[
            random::StaticPart::U64(seed),
            random::StaticPart::I32(mix),
            random::StaticPart::I32(minimum_height),
        ],
    );
    mix += 1;
    let primary_sub_size = random::static_f32_range(
        sub_region_size_range[0],
        sub_region_size_range[1],
        &[
            random::StaticPart::U64(seed),
            random::StaticPart::I32(mix),
            random::StaticPart::I32(minimum_height),
        ],
    );
    groups.push((
        primary_region.clone(),
        primary_sub_region.clone(),
        primary_size,
        primary_sub_size,
    ));
    for (region, sub_region) in secondary_regions
        .iter()
        .cloned()
        .zip(secondary_sub_regions.iter().cloned())
    {
        mix += 1;
        let region_size = random::static_f32_range(
            secondary_region_size_range[0],
            secondary_region_size_range[1],
            &[
                random::StaticPart::U64(seed),
                random::StaticPart::I32(mix),
                random::StaticPart::I32(minimum_height),
            ],
        );
        mix += 1;
        let sub_size = random::static_f32_range(
            sub_region_size_range[0],
            sub_region_size_range[1],
            &[
                random::StaticPart::U64(seed),
                random::StaticPart::I32(mix),
                random::StaticPart::I32(minimum_height),
            ],
        );
        groups.push((region, sub_region, region_size, sub_size));
    }

    let mut weighted_cells = Vec::<(Arc<RegionPlan>, f32)>::new();
    let mut total_relative_size = 0.0_f32;
    for (region, sub_region, mut region_size, sub_fraction) in groups {
        if sub_fraction >= 1.0 {
            bail!("layer '{name}' selected a sub-region relative size >= 1.0");
        }
        total_relative_size += region_size;
        let sub_size = sub_fraction * region_size;
        region_size -= sub_size;
        weighted_cells.push((region.clone(), region_size * 0.5));
        weighted_cells.push((sub_region, sub_size));
        weighted_cells.push((region, region_size * 0.5));
    }
    if weighted_cells.is_empty() || total_relative_size <= 0.0 {
        bail!("layer '{name}' generated no region cells");
    }

    let mut cells = weighted_cells
        .iter()
        .map(|(cell, _)| cell.clone())
        .collect::<Vec<_>>();
    let offset = random::static_i32_range(
        0,
        world_width.saturating_sub(1) as i32,
        &[
            random::StaticPart::U64(seed),
            random::StaticPart::I32(minimum_height),
            random::StaticPart::Str("LayerOffset"),
        ],
    );
    let mut boundaries = Vec::with_capacity(weighted_cells.len());
    let mut next_boundary = offset;
    boundaries.push(next_boundary);
    for (_, weight) in weighted_cells.iter().take(weighted_cells.len().saturating_sub(1)) {
        let region_size =
            (world_width as f32 * (*weight / total_relative_size)) as i32;
        next_boundary = next_boundary.saturating_add(region_size);
        boundaries.push(next_boundary);
    }
    while boundaries.last().copied().unwrap_or(0) > world_width as i32 {
        let cell = cells.pop().context("cyclic layer lost its last region cell")?;
        cells.insert(0, cell);
        let boundary = boundaries
            .pop()
            .context("cyclic layer lost its last boundary")?
            - world_width as i32;
        boundaries.insert(0, boundary);
    }
    let wrapped = cells
        .last()
        .cloned()
        .context("cyclic layer generated no usable region cells")?;
    cells.insert(0, wrapped);

    if !use_secondary_environment_biome_index {
        cells = cells
            .into_iter()
            .map(|cell| with_environment_biome_index(cell, primary_environment_biome_index))
            .collect();
    }

    let dungeons = choice.dungeons.clone();
    let dungeon_x_variance = choice.dungeon_x_variance;

    Ok(LayerPlan {
        name: name.to_owned(),
        minimum_height,
        base_height,
        offset,
        boundaries,
        cells,
        primary_region,
        primary_sub_region,
        secondary_regions,
        secondary_sub_regions,
        secondary_region_size_range,
        sub_region_size_range,
        dungeons,
        dungeon_x_variance,
    })
}

#[allow(clippy::too_many_arguments)]
/// Vanilla `generateTerrestrialWorldParameters` region choice: names and
/// liquids only. `compile_region` turns it into the layout (`WorldLayout`).
#[allow(clippy::too_many_arguments)]
fn choose_region(
    name: &str,
    config: &JsonMap<String, JsonValue>,
    layer_name: &str,
    base_height: i32,
    seed: u64,
    threat_level: f32,
    gameplay: &GameplayDatabases,
) -> Result<RegionChoice> {
    let biome_choices = select_binned_strings(
        config
            .get("biome")
            .with_context(|| format!("region '{name}'.biome is required"))?,
        threat_level,
        &format!("region '{name}'.biome"),
    )?;
    let biome_index_choice = random::static_i32_range(
        0,
        biome_choices.len().saturating_sub(1) as i32,
        &[
            random::StaticPart::U64(seed),
            random::StaticPart::Str(layer_name),
        ],
    ) as usize;
    let biome_name = biome_choices[biome_index_choice].clone();

    let choose_selector = |field: &str| -> Result<String> {
        let values = config
            .get(field)
            .and_then(JsonValue::as_array)
            .with_context(|| format!("region '{name}'.{field} must be an array"))?;
        if values.is_empty() {
            bail!("region '{name}'.{field} cannot be empty");
        }
        let index = random::static_i32_range(
            0,
            values.len().saturating_sub(1) as i32,
            &[
                random::StaticPart::U64(seed),
                random::StaticPart::Str(field),
                random::StaticPart::Str(layer_name),
            ],
        ) as usize;
        values[index]
            .as_str()
            .with_context(|| format!("region '{name}'.{field}[{index}] must be a string"))
            .map(str::to_owned)
    };
    let terrain_name = choose_selector("blockSelector")?;
    let fg_cave_name = choose_selector("fgCaveSelector")?;
    let bg_cave_name = choose_selector("bgCaveSelector")?;
    let sub_name = choose_selector("subBlockSelector")?;
    let fg_ore_name = choose_selector("fgOreSelector")?;
    let bg_ore_name = choose_selector("bgOreSelector")?;

    let cave_liquid_name = exact_optional_string(
        config.get("caveLiquid"),
        &[
            random::StaticPart::U64(seed),
            random::StaticPart::Str("caveLiquid"),
        ],
        &format!("region '{name}'.caveLiquid"),
    )?;
    let cave_liquid = cave_liquid_name
        .as_deref()
        .map(|liquid| {
            gameplay.liquid_id(liquid).with_context(|| {
                format!("region '{name}' references unknown cave liquid '{liquid}'")
            })
        })
        .transpose()?
        .unwrap_or(0);
    let cave_density = if cave_liquid == 0 {
        0.0
    } else {
        let range = numeric_pair(
            config.get("caveLiquidSeedDensityRange"),
            &format!("region '{name}'.caveLiquidSeedDensityRange"),
        )?;
        random::static_f32_range(
            range[0],
            range[1],
            &[
                random::StaticPart::U64(seed),
                random::StaticPart::Str("caveLiquidSeedDensity"),
                random::StaticPart::Str(layer_name),
            ],
        )
    };
    let ocean_liquid_name = exact_optional_string(
        config.get("oceanLiquid"),
        &[
            random::StaticPart::U64(seed),
            random::StaticPart::Str("oceanLiquid"),
            random::StaticPart::Str(layer_name),
        ],
        &format!("region '{name}'.oceanLiquid"),
    )?;
    let ocean_liquid = ocean_liquid_name
        .as_deref()
        .map(|liquid| {
            gameplay.liquid_id(liquid).with_context(|| {
                format!("region '{name}' references unknown ocean liquid '{liquid}'")
            })
        })
        .transpose()?
        .unwrap_or(0);
    let ocean_offset = config
        .get("oceanLevelOffset")
        .map(|value| value.star_i32())
        .transpose()
        .with_context(|| format!("region '{name}'.oceanLevelOffset must use Vanilla Json::getInt semantics"))?
        .unwrap_or(0);

    Ok(RegionChoice {
        name: name.to_owned(),
        biome_name,
        terrain_name,
        foreground_cave_name: fg_cave_name,
        background_cave_name: bg_cave_name,
        sub_block_name: sub_name,
        foreground_ore_name: fg_ore_name,
        background_ore_name: bg_ore_name,
        cave_liquid,
        cave_liquid_seed_density: cave_density,
        ocean_liquid,
        ocean_liquid_level: base_height.saturating_add(ocean_offset),
        enclose_liquids: config
            .get("encloseLiquids")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        fill_microdungeons: config
            .get("fillMicrodungeons")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
    })
}

/// `WorldLayout::buildRegion` from a region config (choose, then compile).
#[allow(clippy::too_many_arguments)]
fn build_region(
    name: &str,
    config: &JsonMap<String, JsonValue>,
    layer_name: &str,
    base_height: i32,
    seed: u64,
    world_width: u32,
    threat_level: f32,
    root: &RustRoot,
    layout_registry: &mut LayoutRegistry,
) -> Result<RegionPlan> {
    let choice = choose_region(name, config, layer_name, base_height, seed, threat_level, root.gameplay())?;
    compile_region(&choice, layer_name, base_height, seed, world_width, threat_level, root, layout_registry)
}

/// `WorldLayout::buildRegion`: selectors and Biome for a chosen region.
#[allow(clippy::too_many_arguments)]
fn compile_region(
    choice: &RegionChoice,
    layer_name: &str,
    base_height: i32,
    seed: u64,
    world_width: u32,
    threat_level: f32,
    root: &RustRoot,
    layout_registry: &mut LayoutRegistry,
) -> Result<RegionPlan> {
    let databases = root.worldgen();
    let RegionChoice { terrain_name, foreground_cave_name: fg_cave_name, background_cave_name: bg_cave_name,
        sub_block_name: sub_name, foreground_ore_name: fg_ore_name, background_ore_name: bg_ore_name,
        biome_name, .. } = choice;
    let (terrain_name, fg_cave_name, bg_cave_name, sub_name, fg_ore_name, bg_ore_name, biome_name) =
        (terrain_name.as_str(), fg_cave_name.as_str(), bg_cave_name.as_str(), sub_name.as_str(),
         fg_ore_name.as_str(), bg_ore_name.as_str(), biome_name.as_str());
    let factory = TerrainSelectorFactory::new(databases.terrain());
    let base_parameters = TerrainSelectorParameters {
        world_width,
        base_height: base_height as f32,
        seed: 0,
        commonality: 1.0,
    };
    let terrain_seed = random::static_u64(&[
        random::StaticPart::U64(seed),
        random::StaticPart::Str("Terrain"),
    ]);
    let foreground_cave_seed = random::static_u64(&[
        random::StaticPart::U64(seed),
        random::StaticPart::Str("ForegroundCaveSeed"),
    ]);
    let background_cave_seed = random::static_u64(&[
        random::StaticPart::U64(seed),
        random::StaticPart::Str("BackgroundCave"),
    ]);
    let terrain = factory.compile_named(
        &terrain_name,
        TerrainSelectorParameters {
            seed: terrain_seed,
            ..base_parameters
        },
    )?;
    let foreground_cave = factory.compile_named(
        &fg_cave_name,
        TerrainSelectorParameters {
            seed: foreground_cave_seed,
            ..base_parameters
        },
    )?;
    let background_cave = factory.compile_named(
        &bg_cave_name,
        TerrainSelectorParameters {
            seed: background_cave_seed,
            ..base_parameters
        },
    )?;
    let terrain_selector_index = layout_registry.register_selector(&terrain)?;
    let foreground_cave_selector_index = layout_registry.register_selector(&foreground_cave)?;
    let background_cave_selector_index = layout_registry.register_selector(&background_cave)?;

    // WorldLayout::buildRegion creates and registers the terrain and cave
    // selectors before it constructs the Biome.  Registry indices are part of
    // the serialized WorldLayout contract, so preserve that order exactly.
    let biome = Arc::new(databases.biomes().resolve(
        &biome_name,
        random::static_u64(&[
            random::StaticPart::U64(seed),
            random::StaticPart::Str("BiomeSeed"),
        ]),
        base_height as f32,
        threat_level,
        root.gameplay(),
        databases.functions(),
        root.assets(),
        root.entities().plants(),
    )?);

    let mut sub_blocks = Vec::with_capacity(biome.sub_blocks.len());
    let mut sub_block_selector_indexes = Vec::with_capacity(biome.sub_blocks.len());
    for index in 0..biome.sub_blocks.len() {
        let selector_seed = random::static_u64(&[
            random::StaticPart::U64(seed),
            random::StaticPart::U64(index as u64),
            random::StaticPart::Str("subBlocks"),
        ]);
        let selector = factory.compile_named(
            &sub_name,
            TerrainSelectorParameters {
                seed: selector_seed,
                ..base_parameters
            },
        )?;
        sub_block_selector_indexes.push(layout_registry.register_selector(&selector)?);
        sub_blocks.push(selector);
    }
    let mut foreground_ores = Vec::with_capacity(biome.ores.len());
    let mut background_ores = Vec::with_capacity(biome.ores.len());
    let mut foreground_ore_selector_indexes = Vec::with_capacity(biome.ores.len());
    let mut background_ore_selector_indexes = Vec::with_capacity(biome.ores.len());
    for (index, ore) in biome.ores.iter().enumerate() {
        let foreground_seed = random::static_u64(&[
            random::StaticPart::U64(seed),
            random::StaticPart::U64(index as u64),
            random::StaticPart::Str("FGOreSelector"),
        ]);
        let foreground_selector = factory.compile_named(
            &fg_ore_name,
            TerrainSelectorParameters {
                seed: foreground_seed,
                commonality: ore.commonality,
                ..base_parameters
            },
        )?;
        foreground_ore_selector_indexes
            .push(layout_registry.register_selector(&foreground_selector)?);
        foreground_ores.push(foreground_selector);
        let background_seed = random::static_u64(&[
            random::StaticPart::U64(seed),
            random::StaticPart::U64(index as u64),
            random::StaticPart::Str("BGOreSelector"),
        ]);
        let background_selector = factory.compile_named(
            &bg_ore_name,
            TerrainSelectorParameters {
                seed: background_seed,
                commonality: ore.commonality,
                ..base_parameters
            },
        )?;
        background_ore_selector_indexes
            .push(layout_registry.register_selector(&background_selector)?);
        background_ores.push(background_selector);
    }

    // Vanilla registers the Biome after all sub-block and ore selectors.
    let biome_index = layout_registry.register_biome(biome.clone())?;

    Ok(RegionPlan {
        name: format!("{layer_name}:{}", choice.name),
        terrain_name: choice.terrain_name.clone(),
        foreground_cave_name: choice.foreground_cave_name.clone(),
        background_cave_name: choice.background_cave_name.clone(),
        sub_block_name: choice.sub_block_name.clone(),
        foreground_ore_name: choice.foreground_ore_name.clone(),
        background_ore_name: choice.background_ore_name.clone(),
        biome,
        terrain,
        foreground_cave,
        background_cave,
        sub_blocks,
        foreground_ores,
        background_ores,
        terrain_selector_index,
        foreground_cave_selector_index,
        background_cave_selector_index,
        sub_block_selector_indexes,
        foreground_ore_selector_indexes,
        background_ore_selector_indexes,
        cave_liquid: choice.cave_liquid,
        cave_liquid_seed_density: choice.cave_liquid_seed_density,
        ocean_liquid: choice.ocean_liquid,
        ocean_liquid_level: choice.ocean_liquid_level,
        enclose_liquids: choice.enclose_liquids,
        fill_microdungeons: choice.fill_microdungeons,
        biome_index,
        environment_biome_index: biome_index,
    })
}

fn underground_layer_number(name: &str) -> u32 {
    name.strip_prefix("underground")
        .and_then(|suffix| suffix.parse::<u32>().ok())
        .unwrap_or(u32::MAX)
}

/// Vanilla `generateTerrestrialWorldParameters`: everything a
/// TerrestrialWorldParameters holds, without building the WorldLayout
/// (selectors, region cells). Celestial chunks need only this.
struct TerrestrialParameterChoice {
    definition: ResolvedTerrestrialDefinition,
    seeds: SeedManifest,
    threat_level: f32,
    gravity: f32,
    day_length: f32,
    /// In WorldLayout construction order (bottom to top, enabled only).
    layers: Vec<LayerChoice>,
    parameter_biome: BiomeSky,
    surface_hue_shift: f32,
    surface_liquid: u8,
    client_world_parameters: JsonValue,
}

fn choose_terrestrial_parameters(profile: &PlanetBootstrapProfile, root: &Arc<RustRoot>) -> Result<TerrestrialParameterChoice> {
        // Terrestrial instance worlds have no celestial coordinate.
        if !profile.world_id.starts_with("InstanceWorld:") { profile.validate()?; }
        let definition = root
            .resolve_terrestrial_definition(&profile.terrestrial_type, &profile.planet_size)
            .with_context(|| {
                format!(
                    "resolve asset-defined terrestrial planet type '{}' size '{}'",
                    profile.terrestrial_type, profile.planet_size
                )
            })?;
        let config = definition
            .config
            .as_object()
            .context("resolved terrestrial definition must be an object")?;
        let seeds = SeedManifest::from_root(profile.seed, &definition.layer_names);
        let threat_range = numeric_pair(config.get("threatRange"), "resolved.threatRange")?;
        let threat_level = random::static_f64_range(
            f64::from(threat_range[0]),
            f64::from(threat_range[1]),
            &[random::StaticPart::U64(profile.seed), random::StaticPart::Str("ThreatLevel")],
        ) as f32;
        let gravity_range = numeric_pair(config.get("gravityRange"), "resolved.gravityRange")?;
        let gravity = random::static_f32_range(
            gravity_range[0],
            gravity_range[1],
            &[random::StaticPart::U64(profile.seed), random::StaticPart::Str("WorldGravity")],
        );
        let day_length_range = numeric_pair(config.get("dayLengthRange"), "resolved.dayLengthRange")?;
        let day_length = random::static_f32_range(
            day_length_range[0],
            day_length_range[1],
            &[random::StaticPart::U64(profile.seed), random::StaticPart::Str("DayLength")],
        );
        if day_length <= 0.0 {
            bail!("resolved terrestrial dayLength must be positive");
        }

        let databases = root.worldgen();
        let gameplay = root.gameplay();
        let mut layers = Vec::new();
        for layer_name in bottom_to_top(&definition.layer_names) {
            let layer_config = definition.layers.get(layer_name)
                .with_context(|| format!("resolved terrestrial layer '{layer_name}' missing"))?;
            layers.push(choose_layer(
                layer_name,
                layer_config,
                databases.terrestrial(),
                profile.seed,
                threat_level,
                gameplay,
            )?);
        }
        if layers.is_empty() {
            bail!("resolved terrestrial planet has no enabled layers");
        }
        let mut sorted = layers.iter().collect::<Vec<_>>();
        sorted.sort_by_key(|layer| layer.minimum_height);
        let surface = sorted
            .iter()
            .find(|layer| layer.name == "surface")
            .context("resolved terrestrial planet has no surface layer")?;
        let surface_region = &surface.primary_region;
        // TerrestrialWorldParameters uses the world seed for sky coloring but
        // a separately derived SurfaceBiomeSeed for the public hue shift.
        let parameter_biome = databases.biomes().sky(&surface_region.biome_name, profile.seed)?;
        let surface_hue_biome = databases.biomes().sky(
            &surface_region.biome_name,
            random::static_u64(&[
                random::StaticPart::U64(profile.seed),
                random::StaticPart::Str("SurfaceBiomeSeed"),
            ]),
        )?;
        let surface_hue_shift = surface_hue_biome.hue_shift_degrees;
        let surface_liquid = if surface_region.ocean_liquid != 0 {
            surface_region.ocean_liquid
        } else {
            surface_region.cave_liquid
        };
        let weather_pool = databases.biomes().weather_pool(
            parameter_biome.name.as_ref(),
            profile.seed,
            threat_level,
            root.assets(),
        ).context("resolve primary biome weather pool")?;
        let client_world_parameters = build_client_world_parameters(
            profile,
            &definition,
            config,
            threat_level,
            gravity,
            day_length,
            &parameter_biome,
            &weather_pool,
            surface_hue_shift,
            surface_liquid,
            &sorted,
        );
        Ok(TerrestrialParameterChoice {
            seeds,
            threat_level,
            gravity,
            day_length,
            layers,
            parameter_biome,
            surface_hue_shift,
            surface_liquid,
            client_world_parameters,
            definition,
        })
}

/// `TerrestrialWorldParameters(Json)`: the reverse of
/// `build_client_world_parameters`.
fn stored_terrestrial_parameters(profile: &PlanetBootstrapProfile, world: &JsonValue, root: &Arc<RustRoot>) -> Result<TerrestrialParameterChoice> {
    let float = |value: &JsonValue, key: &str| value.get(key).with_context(|| format!("no {key}"))?.star_f32().with_context(|| key.to_owned());
    let int = |value: &JsonValue, key: &str| value.get(key).with_context(|| format!("no {key}"))?.star_i32().with_context(|| key.to_owned());
    let text = |value: &JsonValue, key: &str| value.get(key).and_then(JsonValue::as_str).map(str::to_owned).with_context(|| format!("no {key}"));
    let flag = |value: &JsonValue, key: &str| value.get(key).and_then(JsonValue::as_bool).unwrap_or(false);
    let liquid = |value: &JsonValue, key: &str| -> Result<u8> { Ok(u8::try_from(int(value, key)?)?) };
    let region = |value: &JsonValue| -> Result<RegionChoice> {
        let biome_name = text(value, "biome")?;
        Ok(RegionChoice {
            // The region's config name is not stored; it only labels it.
            name: biome_name.clone(),
            biome_name,
            terrain_name: text(value, "blockSelector")?,
            foreground_cave_name: text(value, "fgCaveSelector")?,
            background_cave_name: text(value, "bgCaveSelector")?,
            sub_block_name: text(value, "subBlockSelector")?,
            foreground_ore_name: text(value, "fgOreSelector")?,
            background_ore_name: text(value, "bgOreSelector")?,
            cave_liquid: liquid(value, "caveLiquid")?,
            cave_liquid_seed_density: float(value, "caveLiquidSeedDensity")?,
            ocean_liquid: liquid(value, "oceanLiquid")?,
            ocean_liquid_level: int(value, "oceanLiquidLevel")?,
            enclose_liquids: flag(value, "encloseLiquids"),
            fill_microdungeons: flag(value, "fillMicrodungeons"),
        })
    };
    let layer = |name: String, value: &JsonValue| -> Result<LayerChoice> {
        let one = |key: &str| region(value.get(key).with_context(|| format!("no {key}"))?).with_context(|| format!("{name}.{key}"));
        let many = |key: &str| value.get(key).and_then(JsonValue::as_array).into_iter().flatten().map(&region)
            .collect::<Result<Vec<_>>>().with_context(|| format!("{name}.{key}"));
        Ok(LayerChoice {
            minimum_height: int(value, "layerMinHeight")?,
            base_height: int(value, "layerBaseHeight")?,
            primary_region: one("primaryRegion")?,
            primary_sub_region: one("primarySubRegion")?,
            secondary_regions: many("secondaryRegions")?,
            secondary_sub_regions: many("secondarySubRegions")?,
            secondary_region_size_range: numeric_pair(value.get("secondaryRegionSizeRange"), "secondaryRegionSizeRange")?,
            sub_region_size_range: numeric_pair(value.get("subRegionSizeRange"), "subRegionSizeRange")?,
            dungeons: value.get("dungeons").map(|list| string_array(list, "dungeons")).transpose()?.unwrap_or_default(),
            dungeon_x_variance: int(value, "dungeonXVariance")?,
            name: name.clone(),
        })
    };
    let mut stored = Vec::new();
    for (name, key) in [("space", "spaceLayer"), ("atmosphere", "atmosphereLayer"), ("surface", "surfaceLayer"), ("subsurface", "subsurfaceLayer"), ("core", "coreLayer")] {
        if let Some(value) = world.get(key).filter(|value| !value.is_null()) { stored.push((name.to_owned(), value)); }
    }
    for (index, value) in world.get("undergroundLayers").and_then(JsonValue::as_array).into_iter().flatten().enumerate() {
        stored.push((format!("underground{}", index + 1), value));
    }
    let layer_names = stored.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>();
    let layers = bottom_to_top(&layer_names).into_iter().map(|name| {
        let (_, value) = stored.iter().find(|(stored, _)| stored == name).context("layer")?;
        layer(name.to_owned(), value)
    }).collect::<Result<Vec<_>>>()?;
    let size = world.get("worldSize").and_then(JsonValue::as_array).filter(|size| size.len() == 2).context("no worldSize")?;
    let world_size = [size[0].star_u32()?, size[1].star_u32()?];
    Ok(TerrestrialParameterChoice {
        seeds: SeedManifest::from_root(profile.seed, &layer_names),
        threat_level: float(world, "threatLevel")?,
        gravity: float(world, "gravity")?,
        day_length: float(world, "dayLength")?,
        layers,
        parameter_biome: root.worldgen().biomes().sky(&text(world, "primaryBiome")?, profile.seed)?,
        surface_hue_shift: float(world, "hueShift")?,
        surface_liquid: liquid(world, "surfaceLiquid")?,
        client_world_parameters: world.clone(),
        // blendSize, blockNoise and blendNoise carry the same names.
        definition: ResolvedTerrestrialDefinition {
            type_name: text(world, "typeName")?, size_name: text(world, "sizeName").unwrap_or_default(), world_size, layer_names,
            config: Arc::new(world.clone()), layers: Arc::default(),
        },
    })
}

fn build_client_world_parameters(
    profile: &PlanetBootstrapProfile,
    definition: &ResolvedTerrestrialDefinition,
    config: &JsonMap<String, JsonValue>,
    threat_level: f32,
    gravity: f32,
    day_length: f32,
    primary_biome: &BiomeSky,
    weather_pool: &[super::WeatherPoolEntry],
    surface_hue_shift: f32,
    surface_liquid: u8,
    layers: &[&LayerChoice],
) -> JsonValue {
    let region_json = |region: &RegionChoice| {
        json!({
            "biome": region.biome_name,
            "blockSelector": region.terrain_name,
            "fgCaveSelector": region.foreground_cave_name,
            "bgCaveSelector": region.background_cave_name,
            "fgOreSelector": region.foreground_ore_name,
            "bgOreSelector": region.background_ore_name,
            "subBlockSelector": region.sub_block_name,
            "caveLiquid": region.cave_liquid,
            "caveLiquidSeedDensity": region.cave_liquid_seed_density,
            "oceanLiquid": region.ocean_liquid,
            "oceanLiquidLevel": region.ocean_liquid_level,
            "encloseLiquids": region.enclose_liquids,
            "fillMicrodungeons": region.fill_microdungeons
        })
    };
    let layer_json = |layer: &LayerChoice| {
        json!({
            "layerMinHeight": layer.minimum_height,
            "layerBaseHeight": layer.base_height,
            "dungeons": layer.dungeons,
            "dungeonXVariance": layer.dungeon_x_variance,
            "primaryRegion": region_json(&layer.primary_region),
            "primarySubRegion": region_json(&layer.primary_sub_region),
            "secondaryRegions": layer.secondary_regions.iter().map(|region| region_json(region)).collect::<Vec<_>>(),
            "secondarySubRegions": layer.secondary_sub_regions.iter().map(|region| region_json(region)).collect::<Vec<_>>(),
            "secondaryRegionSizeRange": layer.secondary_region_size_range,
            "subRegionSizeRange": layer.sub_region_size_range
        })
    };
    let by_name = |name: &str| {
        layers
            .iter()
            .find(|layer| layer.name == name)
            .map(|layer| layer_json(layer))
    };
    let mut underground = layers
        .iter()
        .filter(|layer| layer.name.starts_with("underground"))
        .collect::<Vec<_>>();
    underground.sort_by_key(|layer| underground_layer_number(&layer.name));
    let underground_layers = underground
        .into_iter()
        .map(|layer| layer_json(layer))
        .collect::<Vec<_>>();
    json!({
        "type": "TerrestrialWorldParameters",
        "typeName": profile.terrestrial_type,
        "threatLevel": threat_level,
        "worldSize": definition.world_size,
        "gravity": gravity,
        "airless": primary_biome.airless,
        "weatherPool": weather_pool,
        "environmentStatusEffects": primary_biome.status_effects,
        "overrideTech": config.get("overrideTech").cloned().unwrap_or(JsonValue::Null),
        "globalDirectives": config.get("globalDirectives").cloned().unwrap_or(JsonValue::Null),
        "beamUpRule": config.get("beamUpRule").and_then(JsonValue::as_str).unwrap_or("Surface"),
        "disableDeathDrops": config.get("disableDeathDrops").and_then(JsonValue::as_bool).unwrap_or(false),
        "terraformed": false,
        "worldEdgeForceRegions": config.get("worldEdgeForceRegions").and_then(JsonValue::as_str).unwrap_or("Top"),
        "primaryBiome": primary_biome.name,
        "surfaceLiquid": surface_liquid,
        "sizeName": profile.planet_size,
        "hueShift": surface_hue_shift,
        "skyColoring": primary_biome.sky_coloring,
        "dayLength": day_length,
        "blockNoise": config.get("blockNoise").cloned().unwrap_or(JsonValue::Null),
        "blendNoise": config.get("blendNoise").cloned().unwrap_or(JsonValue::Null),
        "blendSize": config.get("blendSize").and_then(JsonValue::as_f64).unwrap_or(0.0),
        "spaceLayer": by_name("space").unwrap_or(JsonValue::Null),
        "atmosphereLayer": by_name("atmosphere").unwrap_or(JsonValue::Null),
        "surfaceLayer": by_name("surface").unwrap_or(JsonValue::Null),
        "subsurfaceLayer": by_name("subsurface").unwrap_or(JsonValue::Null),
        "undergroundLayers": underground_layers,
        "coreLayer": by_name("core").unwrap_or(JsonValue::Null)
    })
}

fn build_celestial_parameters(
    profile: &PlanetBootstrapProfile,
    world_parameters: &JsonValue,
) -> JsonValue {
    json!({
        "coordinate": {
            "location": [profile.coordinate[0], profile.coordinate[1], profile.coordinate[2]],
            "planet": profile.coordinate[3],
            "satellite": 0
        },
        "seed": profile.seed,
        "name": profile.display_name,
        "parameters": {
            "worldType": "Terrestrial",
            "worldSize": profile.planet_size,
            "terrestrialType": [profile.terrestrial_type],
            "systemName": profile.system_name
        },
        "visitableParameters": world_parameters
    })
}

fn build_sky_parameters(
    seed: u64,
    day_length: f32,
    biome: &BiomeSky,
    layers: &[LayerPlan],
) -> Result<JsonValue> {
    let space_level = layers
        .iter()
        .find(|layer| layer.name == "space")
        .map(|layer| layer.minimum_height)
        .context("generated terrestrial plan has no space layer")?;
    let surface_level = layers
        .iter()
        .find(|layer| layer.name == "atmosphere")
        .map(|layer| layer.minimum_height)
        .context("generated terrestrial plan has no atmosphere layer")?;
    Ok(json!({
        "seed": seed,
        "dayLength": day_length,
        "planet": null,
        "satellites": [],
        "horizonImages": [],
        "horizonClouds": !biome.airless,
        "skyType": if biome.airless { "atmosphereless" } else { "atmospheric" },
        "skyColoring": biome.sky_coloring,
        "ambientLightLevel": null,
        "spaceLevel": space_level,
        "surfaceLevel": surface_level
    }))
}

fn with_environment_biome_index(
    region: Arc<RegionPlan>,
    environment_biome_index: u8,
) -> Arc<RegionPlan> {
    if region.environment_biome_index == environment_biome_index {
        return region;
    }
    let mut changed = (*region).clone();
    changed.environment_biome_index = environment_biome_index;
    Arc::new(changed)
}

fn build_dungeon_reservations(
    layers: &[LayerPlan],
    seeds: &SeedManifest,
    world_width: u32,
) -> Result<Vec<DungeonReservationManifest>> {
    let mut reservations = Vec::new();
    for layer in layers {
        if layer.dungeons.is_empty() {
            continue;
        }
        let spacing = world_width / u32::try_from(layer.dungeons.len())?;
        // WorldTemplate::dungeons(): staticRandomU32Range(0, width,
        // worldSeed, layerBaseHeight). The modulo preserves Vanilla's possible
        // inclusive-width result without introducing a Flux-only label/seed.
        let mut anchor = random::static_u32_range(
            0,
            world_width,
            &[
                random::StaticPart::U64(seeds.root),
                random::StaticPart::I32(layer.base_height),
            ],
        ) % world_width;
        for name in &layer.dungeons {
            reservations.push(DungeonReservationManifest {
                name: name.clone(),
                layer: layer.name.clone(),
                base_height: layer.base_height,
                anchor_x: i32::try_from(anchor)?,
                x_variance: layer.dungeon_x_variance,
                // DungeonGenerator is constructed with WorldSeed for every
                // selected dungeon and every retry in StarWorldServer.
                seed: seeds.root,
                dungeon_id: DungeonId::NONE.0,
                actual_anchor: [0, 0],
                protected: false,
                placed_parts: 0,
                stamped_tiles: 0,
                deferred_entities: 0,
                bounding_boxes: Vec::new(),
                modified_tiles: 0,
                horizontal_span: 0,
                vertical_span: 0,
                placement_attempts: 0,
                placed: false,
                failure_code: None,
                failure_part: None,
                failure_local_position: None,
                failure_position: None,
                failure_reason: None,
            });
            anchor = anchor.wrapping_add(spacing) % world_width;
        }
    }
    Ok(reservations)
}

fn dungeon_custom_terrain_regions(
    bounds: &[[i32; 4]],
    surface_level: i32,
    extend_surface_free_space: i32,
) -> (Option<CustomTerrainRegion>, Option<CustomTerrainRegion>) {
    let mut terrain_vertices = Vec::new();
    let mut space_vertices = Vec::new();
    for bound in bounds {
        // DungeonGeneratorWriter::m_boundingBoxes are RectI::combine(point)
        // boxes: their max is the last marked tile, one less than the
        // exclusive bounds Flux keeps for region signalling.
        let bound = &[bound[0], bound[1], bound[2] - 1, bound[3] - 1];
        if bound[1] < surface_level {
            let y_max = bound[3].min(surface_level);
            terrain_vertices.extend([
                [bound[0], bound[1]], [bound[2], bound[1]],
                [bound[0], y_max], [bound[2], y_max],
            ]);
        }
        if bound[3] > surface_level {
            let y_min = bound[1].max(surface_level);
            let y_max = bound[3].saturating_add(extend_surface_free_space);
            space_vertices.extend([
                [bound[0], y_min], [bound[2], y_min],
                [bound[0], y_max], [bound[2], y_max],
            ]);
        }
    }
    (
        custom_region_from_points(terrain_vertices, true),
        custom_region_from_points(space_vertices, false),
    )
}

fn custom_region_from_points(points: Vec<[i32; 2]>, solid: bool) -> Option<CustomTerrainRegion> {
    let vertices = convex_hull(points);
    if vertices.len() < 3 { return None; }
    let mut bounds = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
    for point in &vertices {
        bounds[0] = bounds[0].min(point[0]);
        bounds[1] = bounds[1].min(point[1]);
        bounds[2] = bounds[2].max(point[0]);
        bounds[3] = bounds[3].max(point[1]);
    }
    Some(CustomTerrainRegion { vertices, bounds, solid })
}

fn convex_hull(mut points: Vec<[i32; 2]>) -> Vec<[i32; 2]> {
    points.sort_unstable();
    points.dedup();
    if points.len() <= 2 { return points; }
    fn cross(o: [i32; 2], a: [i32; 2], b: [i32; 2]) -> i64 {
        i64::from(a[0] - o[0]) * i64::from(b[1] - o[1])
            - i64::from(a[1] - o[1]) * i64::from(b[0] - o[0])
    }
    let mut lower = Vec::new();
    for &point in &points {
        while lower.len() >= 2 && cross(lower[lower.len()-2], lower[lower.len()-1], point) <= 0 {
            lower.pop();
        }
        lower.push(point);
    }
    let mut upper = Vec::new();
    for &point in points.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len()-2], upper[upper.len()-1], point) <= 0 {
            upper.pop();
        }
        upper.push(point);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

fn polygon_distance(vertices: &[[i32; 2]], point: [f32; 2]) -> f32 {
    if vertices.len() < 3 { return f32::INFINITY; }
    let mut inside = false;
    let mut minimum = f32::INFINITY;
    let mut previous = vertices[vertices.len() - 1];
    for &current in vertices {
        let a = [previous[0] as f32, previous[1] as f32];
        let b = [current[0] as f32, current[1] as f32];
        let crosses = (a[1] > point[1]) != (b[1] > point[1]);
        if crosses {
            let denom = b[1] - a[1];
            if denom != 0.0 {
                let edge_x = (b[0] - a[0]) * (point[1] - a[1]) / denom + a[0];
                if point[0] < edge_x { inside = !inside; }
            }
        }
        let ab = [b[0] - a[0], b[1] - a[1]];
        let ap = [point[0] - a[0], point[1] - a[1]];
        let length_squared = ab[0] * ab[0] + ab[1] * ab[1];
        let t = if length_squared > 0.0 {
            ((ap[0] * ab[0] + ap[1] * ab[1]) / length_squared).clamp(0.0, 1.0)
        } else { 0.0 };
        let closest = [a[0] + ab[0] * t, a[1] + ab[1] * t];
        let dx = point[0] - closest[0];
        let dy = point[1] - closest[1];
        minimum = minimum.min((dx * dx + dy * dy).sqrt());
        previous = current;
    }
    if inside { 0.0 } else { minimum }
}

fn quintic2(x: f32, a: f32, b: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    a + (b - a) * x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

fn dungeon_spans(geometry: WorldGeometry, bounds: &[[i32; 4]]) -> (u32, u32) {
    if bounds.is_empty() {
        return (0, 0);
    }
    let mut min_y = i32::MAX;
    let mut max_y = i32::MIN;
    let mut xs = Vec::new();
    for bound in bounds {
        min_y = min_y.min(bound[1]);
        max_y = max_y.max(bound[3]);
        let mut x = bound[0];
        let width = if bound[2] >= bound[0] {
            bound[2] - bound[0]
        } else {
            geometry.width() as i32 - bound[0] + bound[2]
        }.max(0);
        for _ in 0..width {
            xs.push(geometry.xwrap_i32(x));
            x = x.saturating_add(1);
        }
    }
    xs.sort_unstable();
    xs.dedup();
    let horizontal = if xs.is_empty() {
        0
    } else if xs.len() == 1 {
        1
    } else {
        let width = geometry.width() as i32;
        let mut largest_gap = 0i32;
        for pair in xs.windows(2) {
            largest_gap = largest_gap.max(pair[1] - pair[0] - 1);
        }
        largest_gap = largest_gap.max(xs[0] + width - xs[xs.len() - 1] - 1);
        width.saturating_sub(largest_gap).max(0) as u32
    };
    (horizontal, max_y.saturating_sub(min_y).max(0) as u32)
}

fn select_dungeons(
    pool: Option<&JsonValue>,
    count_range: Option<&JsonValue>,
    seed: u64,
    layer_name: &str,
) -> Result<Vec<String>> {
    let Some(pool) = pool else {
        return Ok(Vec::new());
    };
    if pool.is_null() {
        return Ok(Vec::new());
    }

    let count = count_range
        .map(|value| integer_pair_u32(value, &format!("layer '{layer_name}'.dungeonCountRange")))
        .transpose()?
        .map(|range| {
            random::static_u32_range(
                range[0],
                range[1],
                &[
                    random::StaticPart::U64(seed),
                    random::StaticPart::Str(layer_name),
                    random::StaticPart::Str("DungeonCount"),
                ],
            ) as usize
        })
        .unwrap_or(0);
    if count == 0 {
        return Ok(Vec::new());
    }

    let entries = pool
        .as_array()
        .with_context(|| format!("layer '{layer_name}'.dungeons must be a weighted array"))?;
    let mut weighted = Vec::<(f64, String)>::new();
    let mut total_weight = 0.0_f64;
    for (index, entry) in entries.iter().enumerate() {
        let (weight, name) =
            weighted_entry(entry, &format!("layer '{layer_name}'.dungeons[{index}]"))?;
        if weight > 0.0 {
            total_weight += weight;
            weighted.push((weight, name));
        }
    }
    if weighted.is_empty() || total_weight <= 0.0 {
        return Ok(Vec::new());
    }

    // WeightedPool::selectUniques does not remove selected entries. It keeps
    // drawing from the original pool with staticRandomDouble(++seed), stores
    // unique indexes in an ordered Set, then returns items in index order.
    let target_count = count.min(weighted.len());
    let mut choice_seed = random::static_hash64(&[
        random::StaticPart::U64(seed),
        random::StaticPart::Str(layer_name),
        random::StaticPart::Str("DungeonChoice"),
    ]);
    let mut selected_indexes = BTreeSet::<usize>::new();
    while selected_indexes.len() < target_count {
        choice_seed = choice_seed.wrapping_add(1);
        let target = random::static_f64(&[random::StaticPart::U64(choice_seed)]);
        let mut accumulated = 0.0_f64;
        let mut selected = weighted.len() - 1;
        for (index, (weight, _)) in weighted.iter().enumerate() {
            accumulated += *weight / total_weight;
            if target <= accumulated {
                selected = index;
                break;
            }
        }
        selected_indexes.insert(selected);
    }

    Ok(selected_indexes
        .into_iter()
        .map(|index| weighted[index].1.clone())
        .collect())
}

fn choose_optional_region_name(
    value: Option<&JsonValue>,
    seed: u64,
    label: &str,
) -> Result<Option<String>> {
    let Some(values) = value.and_then(JsonValue::as_array) else {
        return Ok(None);
    };
    if values.is_empty() {
        return Ok(None);
    }
    Ok(Some(random::choose_string(values, seed, label)?))
}

fn choose_optional_string(
    value: Option<&JsonValue>,
    seed: u64,
    path: &str,
) -> Result<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let values = value
        .as_array()
        .with_context(|| format!("{path} must be an array"))?;
    if values.is_empty() {
        return Ok(None);
    }
    let index = random::choose_index(seed, path, values.len())?;
    if values[index].is_null() {
        return Ok(None);
    }
    let text = values[index]
        .as_str()
        .with_context(|| format!("{path}[{index}] must be a string or null"))?
        .trim();
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(text.to_owned()))
}

fn select_binned_strings(value: &JsonValue, target: f32, path: &str) -> Result<Vec<String>> {
    let bins = value
        .as_array()
        .with_context(|| format!("{path} must be an array of [threshold, choices] bins"))?;
    let mut sorted = Vec::<(f32, &JsonValue)>::new();
    for (index, entry) in bins.iter().enumerate() {
        let pair = entry
            .as_array()
            .with_context(|| format!("{path}[{index}] must be [threshold, choices]"))?;
        if pair.len() != 2 {
            bail!("{path}[{index}] must contain exactly two values");
        }
        let threshold = pair[0]
            .as_f64()
            .with_context(|| format!("{path}[{index}][0] must be numeric"))? as f32;
        sorted.push((threshold, &pair[1]));
    }
    sorted.sort_by(|left, right| right.0.total_cmp(&left.0));
    let selected = sorted
        .iter()
        .find(|(threshold, _)| *threshold <= target)
        .map(|(_, value)| *value)
        .with_context(|| format!("{path} contains no bin at or below target {target}"))?;
    string_array(selected, path)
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

fn bottom_to_top(names: &[String]) -> Vec<&str> {
    let mut names = names.iter().map(String::as_str).collect::<Vec<_>>();
    names.sort_by_key(|name| match *name {
        "core" => (0, 0),
        value if value.starts_with("underground") => {
            let index = value.trim_start_matches("underground").parse::<i32>().unwrap_or(i32::MAX);
            (1, -index)
        }
        "subsurface" => (2, 0),
        "surface" => (3, 0),
        "atmosphere" => (4, 0),
        "space" => (5, 0),
        _ => (6, 0),
    });
    names
}

fn string_array(value: &JsonValue, path: &str) -> Result<Vec<String>> {
    value
        .as_array()
        .with_context(|| format!("{path} must be an array"))?
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let text = value
                .as_str()
                .with_context(|| format!("{path}[{index}] must be a string"))?
                .trim();
            if text.is_empty() {
                bail!("{path}[{index}] cannot be empty");
            }
            Ok(text.to_owned())
        })
        .collect()
}

fn numeric_pair(value: Option<&JsonValue>, path: &str) -> Result<[f32; 2]> {
    let value = value.with_context(|| format!("{path} is required"))?;
    let pair = value
        .as_array()
        .with_context(|| format!("{path} must be a two-element array"))?;
    if pair.len() != 2 {
        bail!("{path} must contain exactly two numbers");
    }
    let minimum = pair[0]
        .as_f64()
        .with_context(|| format!("{path}[0] must be numeric"))? as f32;
    let maximum = pair[1]
        .as_f64()
        .with_context(|| format!("{path}[1] must be numeric"))? as f32;
    if !minimum.is_finite() || !maximum.is_finite() || minimum > maximum {
        bail!("{path} must be a finite ordered range");
    }
    Ok([minimum, maximum])
}

fn integer_pair_u32(value: &JsonValue, path: &str) -> Result<[u32; 2]> {
    let pair = value
        .as_array()
        .with_context(|| format!("{path} must be a two-element array"))?;
    if pair.len() != 2 {
        bail!("{path} must contain exactly two integers");
    }
    let minimum = pair[0]
        .star_u32()
        .with_context(|| format!("{path}[0] must be readable as a Vanilla unsigned integer"))?;
    let maximum = pair[1]
        .star_u32()
        .with_context(|| format!("{path}[1] must be readable as a Vanilla unsigned integer"))?;
    if minimum > maximum {
        bail!("{path} must be ordered min..max");
    }
    Ok([minimum, maximum])
}

fn number_i32(value: Option<&JsonValue>, path: &str) -> Result<i32> {
    let number = value
        .and_then(JsonValue::as_f64)
        .with_context(|| format!("{path} must be numeric"))?;
    if !number.is_finite() || number < i32::MIN as f64 || number > i32::MAX as f64 {
        bail!("{path} is outside finite i32 range");
    }
    // Vanilla assigns Json::getFloat results to int here. Vanilla truncates
    // toward zero rather than rounding to the nearest integer.
    Ok(number as i32)
}

fn choose_range(seed: u64, label: &str, range: [f32; 2]) -> f32 {
    random::range_f32(random::derived_seed(seed, label), "Value", range)
}

fn weighted_entry(value: &JsonValue, path: &str) -> Result<(f64, String)> {
    let (weight, name) = match value {
        JsonValue::Array(pair) if pair.len() == 2 => (
            pair[0]
                .as_f64()
                .with_context(|| format!("{path}[0] must be numeric"))?,
            pair[1]
                .as_str()
                .with_context(|| format!("{path}[1] must be a string"))?,
        ),
        JsonValue::Object(object) => (
            object
                .get("weight")
                .and_then(JsonValue::as_f64)
                .with_context(|| format!("{path}.weight must be numeric"))?,
            object
                .get("item")
                .and_then(JsonValue::as_str)
                .with_context(|| format!("{path}.item must be a string"))?,
        ),
        _ => bail!("{path} must be [weight, item] or {{weight, item}}"),
    };
    if !weight.is_finite() || weight < 0.0 || name.trim().is_empty() {
        bail!("{path} contains invalid weight or item");
    }
    Ok((weight, name.trim().to_owned()))
}

fn merge_dungeon_stamp(target: &mut DungeonTileStamp, source: DungeonTileStamp) {
    if source.foreground_material.is_some() {
        target.foreground_material = source.foreground_material;
    }
    if source.background_material.is_some() {
        target.background_material = source.background_material;
    }
    if source.foreground_mod.is_some() {
        target.foreground_mod = source.foreground_mod;
    }
    if source.background_mod.is_some() {
        target.background_mod = source.background_mod;
    }
    if source.foreground_hue.is_some() {
        target.foreground_hue = source.foreground_hue;
    }
    if source.background_hue.is_some() {
        target.background_hue = source.background_hue;
    }
    if source.foreground_mod_hue.is_some() {
        target.foreground_mod_hue = source.foreground_mod_hue;
    }
    if source.background_mod_hue.is_some() {
        target.background_mod_hue = source.background_mod_hue;
    }
    if source.foreground_color.is_some() {
        target.foreground_color = source.foreground_color;
    }
    if source.background_color.is_some() {
        target.background_color = source.background_color;
    }
    // One material per layer: a later dungeon's material or biome material
    // replaces the other kind too.
    if source.foreground_material.is_some() {
        target.foreground_biome_variant = None;
    }
    if source.background_material.is_some() {
        target.background_biome_variant = None;
    }
    if source.foreground_biome_variant.is_some() {
        target.foreground_biome_variant = source.foreground_biome_variant;
        target.foreground_material = None;
    }
    if source.background_biome_variant.is_some() {
        target.background_biome_variant = source.background_biome_variant;
        target.background_material = None;
    }
    if source.clear_liquid {
        target.liquid = None;
        target.clear_liquid = true;
    }
    if source.liquid.is_some() {
        target.liquid = source.liquid;
        target.clear_liquid = false;
    }
    if source.dungeon_id.is_some() {
        target.dungeon_id = source.dungeon_id;
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_dungeon_stamp(
    tile: &mut DenseTile,
    liquid: &mut Option<LiquidState>,
    stamp: &DungeonTileStamp,
    gameplay: &GameplayDatabases,
    region: &RegionPlan,
) -> Result<()> {
    if let Some(variant) = stamp.foreground_biome_variant {
        tile.foreground_material = biome_variant_material(&region.biome, variant);
        tile.foreground_hue = region.biome.material_hue;
    } else if let Some(value) = stamp.foreground_material {
        tile.foreground_material = value;
    }
    if let Some(variant) = stamp.background_biome_variant {
        tile.background_material = biome_variant_material(&region.biome, variant);
        tile.background_hue = region.biome.material_hue;
    } else if let Some(value) = stamp.background_material {
        tile.background_material = value;
    }
    // Dungeon brushes retain BiomeMod / UndergroundBiomeMod meta IDs.
    // WorldGenerator::placeBiomeGrass resolves them in the Finalize stage
    // after neighbouring tiles and dungeon ownership are known.
    if let Some(value) = stamp.foreground_mod {
        tile.foreground_mod = value;
    }
    if let Some(value) = stamp.background_mod {
        tile.background_mod = value;
    }
    if let Some(value) = stamp.foreground_hue {
        if stamp.foreground_biome_variant.is_none() {
            tile.foreground_hue = value;
        }
    }
    if let Some(value) = stamp.background_hue {
        if stamp.background_biome_variant.is_none() {
            tile.background_hue = value;
        }
    }
    if let Some(value) = stamp.foreground_mod_hue {
        tile.foreground_mod_hue = value;
    }
    if let Some(value) = stamp.background_mod_hue {
        tile.background_mod_hue = value;
    }
    if let Some(value) = stamp.foreground_color {
        tile.foreground_color = value;
    }
    if let Some(value) = stamp.background_color {
        tile.background_color = value;
    }
    if stamp.clear_liquid {
        *liquid = None;
    }
    if let Some(value) = stamp.liquid {
        *liquid = Some(value);
    }
    if let Some(value) = stamp.dungeon_id {
        tile.dungeon_id = value;
    }
    tile.collision = gameplay
        .material(tile.foreground_material)
        .map(|material| collision_byte(material.collision_kind))
        .with_context(|| {
            format!(
                "dungeon stamp produced unknown foreground material ID {}",
                tile.foreground_material
            )
        })?;
    if matches!(tile.collision, 0 | 3 | 4 | 5) {
        *liquid = None;
    }
    Ok(())
}

fn biome_variant_material(biome: &BiomeDefinition, variant: u8) -> u16 {
    if variant == 0 || biome.sub_blocks.is_empty() {
        return biome.main_block;
    }
    biome.sub_blocks[(usize::from(variant) - 1) % biome.sub_blocks.len()]
}

/// `Biome::mainBlock` / `subBlocks` / `materialHueShift`: what
/// `WorldGenerator::replaceBiomeBlocks` needs from a tile's block biome.
#[derive(Debug, Clone, Copy)]
pub struct BiomeBlocks<'a> {
    pub main_block: u16,
    pub sub_blocks: &'a [u16],
    pub material_hue: u8,
}

impl BiomeDefinition {
    pub fn blocks(&self) -> BiomeBlocks<'_> {
        BiomeBlocks { main_block: self.main_block, sub_blocks: &self.sub_blocks, material_hue: self.material_hue }
    }
}

fn replace_biome_blocks(tile: &mut DenseTile, biome: Option<BiomeBlocks<'_>>) {
    // Direct translation of WorldGenerator::replaceBiomeBlocks. Dungeon and
    // microdungeon stamps are allowed to leave BiomeMaterialId/Biome1..5 and
    // BiomeModId markers in the tile array until the Finalize stage. Only a
    // replaced biome material gets its hue rewritten
    // (WorldTemplate::biomeMaterialHueShift); other tiles keep theirs.
    if let Some(biome) = biome {
        let resolve = |material: &mut u16, hue: &mut u8| {
            if *material == BIOME_MATERIAL_ID {
                *material = biome.main_block;
            } else if (BIOME1_MATERIAL_ID..=BIOME5_MATERIAL_ID).contains(material) {
                *material = if biome.sub_blocks.is_empty() {
                    biome.main_block
                } else {
                    biome.sub_blocks[usize::from(*material - BIOME1_MATERIAL_ID) % biome.sub_blocks.len()]
                };
            } else {
                return;
            }
            *hue = if *material == biome.main_block { biome.material_hue } else { 0 };
        };
        resolve(&mut tile.foreground_material, &mut tile.foreground_hue);
        resolve(&mut tile.background_material, &mut tile.background_hue);
    } else {
        if is_biome_material(tile.foreground_material) {
            tile.foreground_material = EMPTY_MATERIAL_ID;
            tile.foreground_hue = 0;
        }
        if is_biome_mod(tile.foreground_mod) {
            tile.foreground_mod = NO_MOD_ID;
            tile.foreground_mod_hue = 0;
        }
        if is_biome_material(tile.background_material) {
            tile.background_material = EMPTY_MATERIAL_ID;
            tile.background_hue = 0;
        }
        if is_biome_mod(tile.background_mod) {
            tile.background_mod = NO_MOD_ID;
            tile.background_mod_hue = 0;
        }
    }
}

fn is_biome_material(material: u16) -> bool {
    material == BIOME_MATERIAL_ID
        || (BIOME1_MATERIAL_ID..=BIOME5_MATERIAL_ID).contains(&material)
}

fn is_biome_mod(mod_id: u16) -> bool {
    mod_id == BIOME_MOD_ID || mod_id == UNDERGROUND_BIOME_MOD_ID
}


fn material_supports_mod(
    gameplay: &GameplayDatabases,
    material_id: u16,
    mod_id: u16,
) -> bool {
    if mod_id == NO_MOD_ID {
        return true;
    }
    gameplay.tile_mod(mod_id).is_some()
        && gameplay
            .material(material_id)
            .map(|material| material.supports_mods)
            .unwrap_or(false)
}

fn collision_byte(kind: CollisionKind) -> u8 {
    match kind {
        CollisionKind::Null => 0,
        CollisionKind::None => 1,
        CollisionKind::Platform => 2,
        CollisionKind::Dynamic => 3,
        CollisionKind::Slippery => 4,
        CollisionKind::Block => 5,
    }
}

fn hash_byte(state: &mut u64, byte: u8) {
    *state ^= u64::from(byte);
    *state = state.wrapping_mul(0x0000_0100_0000_01b3);
}

fn hash_u16(state: &mut u64, value: u16) {
    for byte in value.to_le_bytes() {
        hash_byte(state, byte);
    }
}

fn hash_u32(state: &mut u64, value: u32) {
    for byte in value.to_le_bytes() {
        hash_byte(state, byte);
    }
}

fn merge_json_objects(base: &JsonValue, overlay: &JsonValue) -> JsonValue {
    let mut output = base.as_object().cloned().unwrap_or_default();
    if let Some(values) = overlay.as_object() {
        output.extend(values.clone());
    }
    JsonValue::Object(output)
}

fn hash_tile(state: &mut u64, tile: &DenseTile, liquid: Option<LiquidState>) {
    for value in [
        tile.foreground_material,
        tile.background_material,
        tile.foreground_mod,
        tile.background_mod,
        tile.dungeon_id,
    ] {
        hash_u16(state, value);
    }
    for value in [
        tile.foreground_hue,
        tile.foreground_mod_hue,
        tile.foreground_color,
        tile.background_hue,
        tile.background_mod_hue,
        tile.background_color,
        tile.collision,
        tile.block_biome,
        tile.environment_biome,
        tile.flags,
    ] {
        hash_byte(state, value);
    }
    match liquid {
        None => hash_byte(state, 0),
        Some(liquid) => {
            hash_byte(state, 1);
            hash_byte(state, liquid.liquid_id);
            hash_byte(state, u8::from(liquid.source));
            hash_u32(state, liquid.level.to_bits());
            hash_u32(state, liquid.pressure.to_bits());
        }
    }
}

/// A fingerprint of every tile and liquid: one FNV hash per sector, hashed
/// again in sector order.
fn hash_generation_tiles(tiles: &GenerationTileArray) -> u64 {
    const START: u64 = 0xcbf2_9ce4_8422_2325;
    let sectors = super::parallel::map(tiles.sectors.len(), 64, |sector| {
        let sector = &tiles.sectors[sector];
        let mut state = START;
        for index in 0..TILES_PER_SECTOR {
            hash_tile(&mut state, &sector.tiles[index], sector.liquid(index as u16));
        }
        state
    });
    let mut state = START;
    for hash in sectors {
        hash_u32(&mut state, hash as u32);
        hash_u32(&mut state, (hash >> 32) as u32);
    }
    state
}

fn wrapped_distance(a: i32, b: i32, width: i32) -> i32 {
    let direct = (a - b).abs();
    direct.min(width - direct)
}


pub fn export_manifest(path: &Path, manifest: &WorldGenerationManifest) -> Result<()> {
    manifest.validate()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create generation manifest directory {}", parent.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(manifest)?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes)
        .with_context(|| format!("write temporary generation manifest {}", temporary.display()))?;
    if path.exists() {
        fs::remove_file(path)
            .with_context(|| format!("replace generation manifest {}", path.display()))?;
    }
    fs::rename(&temporary, path)
        .with_context(|| format!("publish generation manifest {}", path.display()))?;
    Ok(())
}


/// WorldGenerator::placeBiomeGrass for one tile (with the biome mod hue).
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_biome_grass(
    tile: &mut DenseTile,
    above: DenseTile,
    below: DenseTile,
    biome: &BiomeDefinition,
    gameplay: &GameplayDatabases,
    seed: u64,
    x: i32,
    y: i32,
) {
    let foreground_layer = tile.foreground_material != EMPTY_MATERIAL_ID;
    let selected_mod = if foreground_layer {
        tile.foreground_mod
    } else {
        tile.background_mod
    };
    if selected_mod == BIOME_MOD_ID
        || selected_mod == UNDERGROUND_BIOME_MOD_ID
        || (tile.dungeon_id == DungeonId::NONE.0 && selected_mod == NO_MOD_ID)
    {
        let is_floor = (tile.foreground_material != EMPTY_MATERIAL_ID
            && above.foreground_material == EMPTY_MATERIAL_ID)
            || (tile.background_material != EMPTY_MATERIAL_ID
                && above.background_material == EMPTY_MATERIAL_ID);
        let is_ceiling = !is_floor
            && ((tile.foreground_material != EMPTY_MATERIAL_ID
                && below.foreground_material == EMPTY_MATERIAL_ID)
                || (tile.background_material != EMPTY_MATERIAL_ID
                    && below.background_material == EMPTY_MATERIAL_ID));
        let underground = (is_floor
            && above.background_material != EMPTY_MATERIAL_ID)
            || (is_ceiling
                && below.background_material != EMPTY_MATERIAL_ID);
        let (floor_mod, floor_density, ceiling_mod, ceiling_density) = if underground {
            (
                biome.underground_grass_mod,
                biome.underground_grass_density,
                biome.underground_ceiling_grass_mod,
                biome.underground_ceiling_grass_density,
            )
        } else {
            (
                biome.surface_grass_mod,
                biome.surface_grass_density,
                biome.surface_ceiling_grass_mod,
                biome.surface_ceiling_grass_density,
            )
        };
        let chance = random::static_f32(&[
            StaticPart::U64(seed),
            StaticPart::I32(x),
            StaticPart::I32(y),
        ]);
        let grass_mod = if is_floor
            && gameplay.tile_mod(floor_mod).is_some()
            && chance <= floor_density
        {
            floor_mod
        } else if is_ceiling
            && gameplay.tile_mod(ceiling_mod).is_some()
            && chance <= ceiling_density
        {
            ceiling_mod
        } else {
            NO_MOD_ID
        };
        if foreground_layer {
            tile.foreground_mod = grass_mod;
            tile.background_mod = NO_MOD_ID;
        } else {
            tile.foreground_mod = NO_MOD_ID;
            tile.background_mod = grass_mod;
        }
    }
    let biome_mod_hue = |mod_id: u16| {
        if mod_id == biome.surface_grass_mod
            || mod_id == biome.surface_ceiling_grass_mod
            || mod_id == biome.underground_grass_mod
            || mod_id == biome.underground_ceiling_grass_mod
        {
            biome.material_hue
        } else {
            0
        }
    };
    tile.foreground_mod_hue = biome_mod_hue(tile.foreground_mod);
    tile.background_mod_hue = biome_mod_hue(tile.background_mod);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_profile() -> PlanetBootstrapProfile {
        PlanetBootstrapProfile::development_default()
    }

    #[test]
    fn packed_generation_flags_preserve_neighbours_and_wrapping() {
        let mut tiles=GenerationTileArray::new(13,7);
        assert_eq!(tiles.block_flags.len(),(13usize*7*3).div_ceil(8));
        for index in 0..91 { tiles.set_block_flags(index,(index%8) as u8); }
        for index in 0..91 {
            let bits=(index%8) as u8;
            assert_eq!(tiles.block_flags(index%13,index/13),Some((bits&1!=0,bits&2!=0,bits&4!=0)));
        }
        tiles.set_block_flags(90,7); tiles.set_block_flags(0,0);
        assert_eq!(tiles.block_flags(-1,6),Some((true,true,true)));
        assert_eq!(tiles.block_flags(13,0),Some((false,false,false)));
        assert_eq!(tiles.block_flags(0,7),None);
    }

    /// WorldTemplate keeps only TerrestrialWorldParameters and the seed: the
    /// layout built from them again is the same layout.
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn a_planet_is_rebuilt_from_its_stored_parameters() {
        let assets_path = std::path::PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let assets = Arc::new(crate::assets::AssetDatabase::discover(&[assets_path], Default::default()).unwrap());
        let root = Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
        for (kind, size, seed) in [("garden", "small", 7929221333454961354), ("ocean", "large", 11), ("magma", "medium", 12), ("moon", "small", 13), ("tundra", "medium", 14)] {
            let profile = PlanetBootstrapProfile { terrestrial_type: kind.into(), planet_size: size.into(), seed, ..test_profile() };
            let chosen = TerrestrialWorldPlan::build(profile.clone(), &root).unwrap();
            // As read from a file.
            let stored = serde_json::from_str(&chosen.client_world_parameters.to_string()).unwrap();
            let rebuilt = TerrestrialWorldPlan::build_stored(profile, &stored, &root).unwrap();
            assert_eq!(rebuilt.region_data, chosen.region_data, "{kind}");
            assert_eq!(rebuilt.sky_parameters, chosen.sky_parameters, "{kind}");
            assert_eq!(rebuilt.definition.world_size, chosen.definition.world_size, "{kind}");
            assert_eq!(rebuilt.player_start_search_regions, chosen.player_start_search_regions, "{kind}");
        }
    }

    #[test]
    fn profile_world_id_matches_coordinate() {
        test_profile().validate().unwrap();
    }

    #[test]
    fn dungeon_reservation_accepts_real_zero_and_uses_65535_as_none() {
        assert!(dungeon_reservation_state_consistent(true, 0));
        assert!(dungeon_reservation_state_consistent(false, DungeonId::NONE.0));
        assert!(!dungeon_reservation_state_consistent(false, 0));
        assert!(!dungeon_reservation_state_consistent(true, DungeonId::NONE.0));
    }

    #[test]
    fn bottom_to_top_orders_underground_deepest_first() {
        let names = vec![
            "surface".to_owned(),
            "core".to_owned(),
            "underground1".to_owned(),
            "underground2".to_owned(),
            "space".to_owned(),
        ];
        assert_eq!(
            bottom_to_top(&names),
            ["core", "underground2", "underground1", "surface", "space"]
        );
    }

    #[test]
    fn client_underground_layers_are_shallow_to_deep() {
        let mut names = vec!["underground2", "underground10", "underground1"];
        names.sort_by_key(|name| underground_layer_number(name));
        assert_eq!(names, ["underground1", "underground2", "underground10"]);
    }

    #[test]
    fn persisted_manifest_accepts_older_generator_contract() {
        let profile = test_profile();
        let manifest = WorldGenerationManifest {
            format_version: 1,
            generator_contract: "lunatic-terrestrial-pg1-v0".to_owned(),
            world_id: profile.world_id.clone(),
            display_name: profile.display_name.clone(),
            system_name: profile.system_name.clone(),
            coordinate: profile.coordinate,
            asset_digest: "digest".to_owned(),
            terrestrial_type: profile.terrestrial_type.clone(),
            planet_size: profile.planet_size.clone(),
            world_size: [1, 1],
            primary_biome: "garden".to_owned(),
            threat_level: 1.0,
            gravity: 80.0,
            day_length: 1000.0,
            hue_shift: 0.0,
            surface_liquid: 1,
            spawn: [0.0, 0.0],
            seeds: SeedManifest::from_root(profile.seed, &[]),
            layers: Vec::new(),
            selected_dungeons: Vec::new(),
            dungeon_reservations: Vec::new(),
            dungeon_stamp_stats: Vec::new(),
            dungeon_deferred_entities: Vec::new(),
            plant_distributions: Vec::new(),
            generated_plants: Vec::new(),
            generated_objects: Vec::new(),
            generated_creatures: Vec::new(),
            farmable_crop_inspection: None,
            stage_hashes: BTreeMap::new(),
            terrain_hash: "hash".to_owned(),
            client_world_parameters: JsonValue::Null,
            celestial_parameters: JsonValue::Null,
            sky_parameters: JsonValue::Null,
            region_data: JsonValue::Null,
            central_structure: JsonValue::Null,
            terraform_edits: Vec::new(),
        };
        manifest.validate().unwrap();
        manifest.validate_profile(&profile).unwrap();
    }



    #[test]
    fn persisted_v0230_parallax_bool_repeat_is_normalized_without_regeneration() {
        let profile = test_profile();
        let mut manifest = WorldGenerationManifest {
            format_version: 1,
            generator_contract: GENERATOR_CONTRACT.to_owned(),
            world_id: profile.world_id.clone(),
            display_name: profile.display_name.clone(),
            system_name: profile.system_name.clone(),
            coordinate: profile.coordinate,
            asset_digest: "digest".to_owned(),
            terrestrial_type: profile.terrestrial_type.clone(),
            planet_size: profile.planet_size.clone(),
            world_size: [3000, 2000],
            primary_biome: "garden".to_owned(),
            threat_level: 1.0,
            gravity: 80.0,
            day_length: 1000.0,
            hue_shift: 0.0,
            surface_liquid: 1,
            spawn: [1500.5, 675.0],
            seeds: SeedManifest::from_root(profile.seed, &[]),
            layers: Vec::new(),
            selected_dungeons: Vec::new(),
            dungeon_reservations: Vec::new(),
            dungeon_stamp_stats: Vec::new(),
            dungeon_deferred_entities: Vec::new(),
            plant_distributions: Vec::new(),
            generated_plants: Vec::new(),
            generated_objects: Vec::new(),
            generated_creatures: Vec::new(),
            farmable_crop_inspection: None,
            stage_hashes: BTreeMap::new(),
            terrain_hash: "hash".to_owned(),
            client_world_parameters: JsonValue::Null,
            celestial_parameters: JsonValue::Null,
            sky_parameters: JsonValue::Null,
            region_data: json!({
                "biomes": [{
                    "parallax": {
                        "seed": 7,
                        "verticalOrigin": 100.0,
                        "parallaxTreeVariant": null,
                        "hueShift": 0.0,
                        "imageDirectory": "/parallax/images/",
                        "layers": [{
                            "textures": ["/parallax/images/test/base/1.png"],
                            "directives": "",
                            "parallaxValue": [1.0, 1.0],
                            "repeat": [true, false],
                            "tileLimitTop": null,
                            "tileLimitBottom": null,
                            "verticalOrigin": 100.0,
                            "zLevel": 2.0,
                            "parallaxOffset": [0.0, 0.0],
                            "timeOfDayCorrelation": "",
                            "speed": 0.0,
                            "unlit": false,
                            "lightMapped": false,
                            "fadePercent": 0.0
                        }]
                    }
                }]
            }),
            central_structure: JsonValue::Null,
            terraform_edits: Vec::new(),
        };
        assert!(manifest.normalize_client_stores().unwrap());
        assert_eq!(
            manifest.region_data["biomes"][0]["parallax"]["layers"][0]["repeat"],
            json!([1, 0])
        );
        manifest.validate().unwrap();
    }

    #[test]
    fn dungeon_variance_uses_one_world_seeded_random_stream() {
        let mut first_source = random::RandomSource::new(42);
        let mut second_source = random::RandomSource::new(42);
        let first = (0..16)
            .map(|_| first_source.i64_range(0, 25) as i32)
            .collect::<Vec<_>>();
        let second = (0..16)
            .map(|_| second_source.i64_range(0, 25) as i32)
            .collect::<Vec<_>>();
        assert_eq!(first, second);
        assert!(first.iter().all(|offset| (0..=25).contains(offset)));
    }

    #[test]
    fn later_dungeon_stamp_overlays_only_explicit_fields() {
        let mut target = DungeonTileStamp {
            foreground_material: Some(7),
            background_material: Some(8),
            liquid: Some(LiquidState {
                liquid_id: 1,
                source: false,
                level: 1.0,
                pressure: 0.0,
            }),
            ..DungeonTileStamp::default()
        };
        merge_dungeon_stamp(
            &mut target,
            DungeonTileStamp {
                foreground_material: Some(9),
                clear_liquid: true,
                dungeon_id: Some(3),
                ..DungeonTileStamp::default()
            },
        );
        assert_eq!(target.foreground_material, Some(9));
        assert_eq!(target.background_material, Some(8));
        assert!(target.liquid.is_none());
        assert!(target.clear_liquid);
        assert_eq!(target.dungeon_id, Some(3));
    }
    #[test]
    fn terrain_hash_includes_liquid_pressure() {
        let tile = DenseTile::default();
        let mut first = 0xcbf2_9ce4_8422_2325;
        let mut second = first;
        hash_tile(
            &mut first,
            &tile,
            Some(LiquidState { liquid_id: 1, source: false, level: 1.0, pressure: 0.0 }),
        );
        hash_tile(
            &mut second,
            &tile,
            Some(LiquidState { liquid_id: 1, source: false, level: 1.0, pressure: 2.0 }),
        );
        assert_ne!(first, second);
    }
}


/// Generated Object placement shared by every World generator
/// (terrestrial planets and floating dungeon worlds): ObjectDatabase
/// canPlaceObject + the deterministic per-block seed.
/// `BiomePlaceables::itemDistributions` of one biome (surface, then
/// underground) as persisted distribution recipes.
pub(crate) fn biome_distribution_manifests(biome_index: u8, biome: &BiomeDefinition) -> Vec<PlantDistributionManifest> {
    let recipe = |underground: bool, config: &JsonValue, seed: &u64| PlantDistributionManifest {
        biome_index,
        biome_name: biome.name.to_string(),
        underground,
        config: config.clone(),
        seed: *seed,
        hue_shift: biome.hue_shift_degrees,
    };
    biome.surface_items.iter().zip(biome.surface_item_seeds.iter()).map(|(config, seed)| recipe(false, config, seed))
        .chain(biome.underground_items.iter().zip(biome.underground_item_seeds.iter()).map(|(config, seed)| recipe(true, config, seed)))
        .collect()
}

/// `WorldTemplate::potentialBiomeItemsAt(x, y).surfaceBiomeItems`: Floor-mode
/// surface distributions of the biome of the block below.
pub(crate) fn surface_floor_placements(
    lower_biome: u8,
    x: i32,
    y: i32,
    distributions: &[BiomeItemDistribution],
    manifests: &[PlantDistributionManifest],
) -> Vec<BiomeItemPlacement> {
    distributions.iter().filter_map(|distribution| {
        let manifest = manifests.get(distribution.distribution_index)?;
        (!manifest.underground && manifest.biome_index == lower_biome && distribution.mode == BiomePlacementMode::Floor)
            .then(|| distribution.item_to_place(x, y)).flatten()
    }).collect()
}

/// `BiomePlaceables::firstTreeType` of the surface placeables of a biome.
pub(crate) fn first_surface_tree(
    biome_index: u8,
    distributions: &[BiomeItemDistribution],
    manifests: &[PlantDistributionManifest],
) -> Option<(usize, crate::entity::BiomePlantItem)> {
    distributions.iter().find_map(|distribution| {
        let manifest = manifests.get(distribution.distribution_index)?;
        if manifest.underground || manifest.biome_index != biome_index { return None; }
        distribution.first_tree_primary().map(|tree| (distribution.distribution_index, tree))
    })
}

/// Block biomes of a generated World as `replaceBiomeBlocks` needs them
/// (`WorldLayout::m_biomes`; a tile's `blockBiomeIndex` is 1-based, 0 = none).
#[derive(Debug, Clone, Default)]
pub struct RuntimeBiomes {
    blocks: Vec<(u16, Vec<u16>, u8)>,
}

impl RuntimeBiomes {
    pub fn from_manifest(manifest: &WorldGenerationManifest) -> Self {
        let id = |value: Option<&JsonValue>| value.and_then(JsonValue::as_u64).unwrap_or(u64::from(EMPTY_MATERIAL_ID)) as u16;
        let blocks = manifest.region_data.get("biomes").and_then(JsonValue::as_array).map(|biomes| biomes.iter().map(|biome| (
            id(biome.get("mainBlock")),
            biome.get("subBlocks").and_then(JsonValue::as_array).map(|list| list.iter().map(|v| id(Some(v))).collect()).unwrap_or_default(),
            biome.get("materialHueShift").and_then(JsonValue::as_u64).unwrap_or(0) as u8,
        )).collect()).unwrap_or_default();
        Self { blocks }
    }

    fn blocks(&self, biome_index: u8) -> Option<BiomeBlocks<'_>> {
        let (main_block, sub_blocks, material_hue) = self.blocks.get(usize::from(biome_index).checked_sub(1)?)?;
        Some(BiomeBlocks { main_block: *main_block, sub_blocks, material_hue: *material_hue })
    }
}

/// Tiles a Plant is placed onto: the generation array, or a live World.
pub(crate) trait PlantSite {
fn site_tile(&self, x: i32, y: i32) -> Option<DenseTile>;
fn site_liquid(&self, x: i32, y: i32) -> Option<LiquidState>;
fn site_put(&mut self, x: i32, y: i32, tile: DenseTile, liquid: Option<LiquidState>) -> Result<()>;
}

impl PlantSite for GenerationTileArray {
fn site_tile(&self, x: i32, y: i32) -> Option<DenseTile> { self.tile(x, y) }
fn site_liquid(&self, x: i32, y: i32) -> Option<LiquidState> { self.liquid(x, y) }
fn site_put(&mut self, x: i32, y: i32, tile: DenseTile, liquid: Option<LiquidState>) -> Result<()> {
    *self.tile_mut(x, y).with_context(|| format!("tile ({x}, {y}) is outside the generation array"))? = tile;
    self.set_liquid(x, y, liquid)
}
}

/// `WorldGenerator::placePlant` / `DungeonGeneratorWorld::placePlant`
/// (`allow_dungeon_region` selects the dungeon variant).
pub(crate) fn place_plant_on<T: PlantSite>(
    world_size: [u32; 2],
    tiles: &mut T,
    position: TilePos,
    authority: &crate::entity::PlantAuthority,
    occupied_plant_spaces: &mut PlantSpaces,
    occupied_object_spaces: &BTreeSet<TilePos>,
    allow_dungeon_region: bool,
) -> Result<PlantPlacementOutcome> {
    const PLANT_ADJUSTMENT_LIMIT: i32 = 2;
    let width = world_size[0] as i32;
    let height = world_size[1] as i32;
    let wrap = |position: TilePos| TilePos::new(position.x.rem_euclid(width), position.y);
    let within_adjustment = |relative: TilePos| {
        PLANT_ADJUSTMENT_LIMIT - relative.x.abs() > 0
            && PLANT_ADJUSTMENT_LIMIT - relative.y.abs() > 0
    };

    if !(0..height).contains(&position.y) {
        return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::PositionOutOfBounds));
    }
    let primary_root = TilePos::new(0, if authority.ceiling { 1 } else { -1 });
    let root_position = wrap(TilePos::new(position.x, position.y + primary_root.y));
    if !(0..height).contains(&root_position.y) {
        return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::RootOutOfBounds));
    }
    let Some(primary_tile) = tiles.site_tile(position.x, position.y) else {
        return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::PositionOutOfBounds));
    };
    let Some(root_tile) = tiles.site_tile(root_position.x, root_position.y) else {
        return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::RootOutOfBounds));
    };
    if !allow_dungeon_region
        && (primary_tile.dungeon_id != DungeonId::NONE.0 || root_tile.dungeon_id != DungeonId::NONE.0)
    {
        return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::DungeonRegion));
    }
    if connectable_material(primary_tile.foreground_material) {
        return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::PrimarySpaceSolid));
    }
    if !connectable_material(root_tile.foreground_material) {
        return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::PrimaryRootNotConnectable));
    }

    for relative in authority.spaces.iter().copied() {
        let absolute = wrap(TilePos::new(position.x + relative.x, position.y + relative.y));
        if !(0..height).contains(&absolute.y) {
            return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::PositionOutOfBounds));
        }
        if within_adjustment(relative) && occupied_plant_spaces.contains(&absolute) {
            return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::ExistingPlant));
        }
        // ServerTile::rootSource of generation-time Objects (their material
        // spaces and rooting anchors); other Object spaces do not block.
        if occupied_object_spaces.contains(&absolute) {
            return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::ObjectSpace));
        }
        let Some(tile) = tiles.site_tile(absolute.x, absolute.y) else {
            return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::PositionOutOfBounds));
        };
        if !within_adjustment(relative) {
            let blocked = if allow_dungeon_region {
                tile.foreground_material != EMPTY_MATERIAL_ID
                    && tile.foreground_material != NULL_MATERIAL_ID
            } else {
                tile.foreground_material != EMPTY_MATERIAL_ID
            };
            if blocked {
                return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::NonAdjustmentSpaceSolid));
            }
        }
    }

    // Preserve the observable Vanilla source behavior: WorldGenerator adds
    // the world position to each root before calling withinAdjustment(), so
    // ordinary roots are checked as external roots and must be connectable.
    for relative in authority.roots.iter().copied() {
        let absolute = wrap(TilePos::new(position.x + relative.x, position.y + relative.y));
        if !(0..height).contains(&absolute.y)
            || !tiles.site_tile(absolute.x, absolute.y).is_some_and(|tile| connectable_material(tile.foreground_material))
        {
            return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::RootNotConnectable));
        }
    }

    let adjust_background = primary_tile.background_material == EMPTY_MATERIAL_ID
        || primary_tile.background_material == NULL_MATERIAL_ID;
    let primary_liquid = tiles.site_liquid(position.x, position.y);
    for relative in authority.spaces.iter().copied() {
        if !within_adjustment(relative) {
            continue;
        }
        let absolute = wrap(TilePos::new(position.x + relative.x, position.y + relative.y));
        let Some(current) = tiles.site_tile(absolute.x, absolute.y) else {
            return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::PositionOutOfBounds));
        };
        let (mut tile, liquid) = if connectable_material(current.foreground_material) {
            (primary_tile, primary_liquid)
        } else {
            (current, tiles.site_liquid(absolute.x, absolute.y))
        };
        if adjust_background {
            // Both WorldGenerator::placePlant and DungeonGeneratorWorld::placePlant
            // clear only the background material here; the background mod is
            // deliberately left untouched by Vanilla.
            tile.background_material = EMPTY_MATERIAL_ID;
        }
        tile.collision = collision_byte(CollisionKind::None);
        tiles.site_put(absolute.x, absolute.y, tile, liquid)?;
    }

    // `isRealMaterial` excludes Empty/Null/Boundary. When a generated root
    // currently contains one of those meta materials Vanilla copies the
    // primary root tile into it. Normal surface roots are already real and
    // therefore remain untouched.
    let root_liquid = tiles.site_liquid(root_position.x, root_position.y);
    for relative in authority.roots.iter().copied() {
        let absolute = wrap(TilePos::new(position.x + relative.x, position.y + relative.y));
        let Some(current) = tiles.site_tile(absolute.x, absolute.y) else {
            return Ok(PlantPlacementOutcome::Rejected(PlantPlacementRejection::RootOutOfBounds));
        };
        if !is_real_material(current.foreground_material) {
            tiles.site_put(absolute.x, absolute.y, root_tile, root_liquid)?;
        }
    }

    for relative in authority.spaces.iter().copied() {
        occupied_plant_spaces.insert(wrap(TilePos::new(position.x + relative.x, position.y + relative.y)), authority.ephemeral);
    }
    Ok(PlantPlacementOutcome::Placed)
}

/// Tile spaces taken by generated Objects. `connectable` holds the spaces an
/// Object's collision fills with the objectsolid/objectplatform meta
/// materials (Vanilla Object::materialSpaces, written to the tile array when
/// the Object is added), which later Objects may anchor to.
/// Tile spaces taken by generated Plants. Plants test every Plant
/// (`atTile<Plant>`); Object placement uses `tileIsOccupied` without
/// ephemeral entities, so grass and other ephemeral Plants do not block it.
#[derive(Debug, Clone, Default)]
pub(crate) struct PlantSpaces {
    all: BTreeSet<TilePos>,
    lasting: BTreeSet<TilePos>,
}

impl PlantSpaces {
    pub(crate) fn insert(&mut self, space: TilePos, ephemeral: bool) {
        self.all.insert(space);
        if !ephemeral { self.lasting.insert(space); }
    }
    pub(crate) fn contains(&self, space: &TilePos) -> bool { self.all.contains(space) }
    pub(crate) fn blocks_objects(&self, space: &TilePos) -> bool { self.lasting.contains(space) }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct OccupiedObjectSpaces {
    spaces: BTreeSet<TilePos>,
    pub(crate) connectable: BTreeSet<TilePos>,
    /// Tiles whose ServerTile::rootSource an Object sets
    /// (WorldServer::updateTileEntityTiles): its real material spaces and,
    /// for `rooting` Objects, its anchors. Only these keep Plants out.
    pub(crate) root_sources: BTreeSet<TilePos>,
}

impl std::ops::Deref for OccupiedObjectSpaces {
    type Target = BTreeSet<TilePos>;
    fn deref(&self) -> &BTreeSet<TilePos> { &self.spaces }
}

impl std::ops::DerefMut for OccupiedObjectSpaces {
    fn deref_mut(&mut self) -> &mut BTreeSet<TilePos> { &mut self.spaces }
}

pub(crate) trait GeneratedObjectPlacement {
    fn placement_world_size(&self) -> [u32; 2];
    fn placement_seed(&self) -> u64;
    fn placement_threat_level(&self) -> f32;

    fn place_generated_object_with_direction(
        &self,
        root: &RustRoot,
        tiles: &GenerationTileArray,
        position: TilePos,
        seed: u64,
        object_name: &str,
        parameters: JsonValue,
        source: &str,
        requested_direction: u8,
        protected_dungeon_ids: &BTreeSet<u16>,
        occupied_plant_spaces: &PlantSpaces,
        occupied_object_spaces: &mut OccupiedObjectSpaces,
    ) -> Result<Option<GeneratedObjectDescriptor>> {
        let resolved = root.object_database().resolve_config(object_name, parameters.clone())?;
        let orientations = compile_object_placement_orientations(
            &resolved,
            root.gameplay().as_ref(),
            root.assets(),
        )?;

        let selected = orientations
            .iter()
            .filter(|candidate| candidate.direction_affinity == Some(requested_direction))
            .find(|candidate| self.generated_object_orientation_valid(
                root,
                tiles,
                position,
                candidate,
                protected_dungeon_ids,
                occupied_plant_spaces,
                occupied_object_spaces,
            ))
            .or_else(|| orientations.iter().find(|candidate| self.generated_object_orientation_valid(
                root,
                tiles,
                position,
                candidate,
                protected_dungeon_ids,
                occupied_plant_spaces,
                occupied_object_spaces,
            )));
        let Some(selected) = selected else { return Ok(None); };

        let width = self.placement_world_size()[0] as i32;
        for relative in &selected.orientation.spaces {
            occupied_object_spaces.insert(TilePos::new(
                position.x.saturating_add(relative[0]).rem_euclid(width),
                position.y.saturating_add(relative[1]),
            ));
        }
        for (relative, _material) in &selected.material_spaces {
            let space = TilePos::new(
                position.x.saturating_add(relative[0]).rem_euclid(width),
                position.y.saturating_add(relative[1]),
            );
            occupied_object_spaces.connectable.insert(space);
            occupied_object_spaces.root_sources.insert(space);
        }
        if resolved.config.get("rooting").and_then(JsonValue::as_bool).unwrap_or(false) {
            for anchor in &selected.orientation.anchors {
                occupied_object_spaces.root_sources.insert(TilePos::new(
                    position.x.saturating_add(anchor.position[0]).rem_euclid(width),
                    position.y.saturating_add(anchor.position[1]),
                ));
            }
        }

        Ok(Some(GeneratedObjectDescriptor {
            object_name: object_name.to_owned(),
            parameters,
            position: [position.x, position.y],
            direction: selected.direction_affinity.unwrap_or(requested_direction),
            orientation_index: u32::try_from(selected.index).context("generated Object orientation index exceeds u32")?,
            seed,
            source: source.to_owned(),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn generated_object_rejection_summary(
        &self,
        root: &RustRoot,
        tiles: &GenerationTileArray,
        position: TilePos,
        object_name: &str,
        parameters: JsonValue,
        requested_direction: u8,
        protected_dungeon_ids: &BTreeSet<u16>,
        occupied_plant_spaces: &PlantSpaces,
        occupied_object_spaces: &OccupiedObjectSpaces,
    ) -> Result<String> {
        let resolved = root.object_database().resolve_config(object_name, parameters)?;
        let orientations = compile_object_placement_orientations(&resolved, root.gameplay().as_ref(), root.assets())?;
        let mut ordered = orientations.iter()
            .filter(|candidate| candidate.direction_affinity == Some(requested_direction))
            .chain(orientations.iter().filter(|candidate| candidate.direction_affinity != Some(requested_direction)))
            .take(4);
        let mut reasons = Vec::new();
        while let Some(candidate) = ordered.next() {
            reasons.push(format!(
                "orientation[{}]={}",
                candidate.index,
                self.generated_object_orientation_failure_reason(
                    root, tiles, position, candidate, protected_dungeon_ids,
                    occupied_plant_spaces, occupied_object_spaces,
                ).unwrap_or_else(|| "valid".to_owned())
            ));
        }
        Ok(if reasons.is_empty() { "no configured orientations".to_owned() } else { reasons.join(", ") })
    }

    fn generated_object_orientation_failure_reason(
        &self,
        root: &RustRoot,
        tiles: &GenerationTileArray,
        position: TilePos,
        candidate: &ObjectPlacementOrientation,
        protected_dungeon_ids: &BTreeSet<u16>,
        occupied_plant_spaces: &PlantSpaces,
        occupied_object_spaces: &OccupiedObjectSpaces,
    ) -> Option<String> {
        let width = self.placement_world_size()[0] as i32;
        let height = self.placement_world_size()[1] as i32;
        let absolute = |relative: [i32; 2]| TilePos::new(
            position.x.saturating_add(relative[0]).rem_euclid(width),
            position.y.saturating_add(relative[1]),
        );
        for relative in &candidate.orientation.spaces {
            let space = absolute(*relative);
            if !(0..height).contains(&space.y) {
                return Some(format!("space-out-of-world@{},{} rel={relative:?}", space.x, space.y));
            }
            let Some(tile) = tiles.tile(space.x, space.y) else {
                return Some(format!("space-missing-tile@{},{} rel={relative:?}", space.x, space.y));
            };
            if tile.foreground_material != EMPTY_MATERIAL_ID {
                return Some(format!(
                    "space-foreground-occupied@{},{} rel={relative:?} material={} collision={}",
                    space.x, space.y, tile.foreground_material, tile.collision
                ));
            }
            if protected_dungeon_ids.contains(&tile.dungeon_id) {
                return Some(format!("space-protected@{},{} rel={relative:?} dungeon={}", space.x, space.y, tile.dungeon_id));
            }
            if occupied_plant_spaces.blocks_objects(&space) {
                return Some(format!("space-plant-occupied@{},{} rel={relative:?}", space.x, space.y));
            }
            if occupied_object_spaces.contains(&space) {
                return Some(format!("space-object-occupied@{},{} rel={relative:?}", space.x, space.y));
            }
        }
        if candidate.orientation.anchors.is_empty() { return None; }
        let mut any_valid = false;
        for anchor in &candidate.orientation.anchors {
            let anchor_pos = absolute(anchor.position);
            if !(0..height).contains(&anchor_pos.y) {
                if !candidate.orientation.anchor_any {
                    return Some(format!("anchor-out-of-world@{},{} rel={:?}", anchor_pos.x, anchor_pos.y, anchor.position));
                }
                continue;
            }
            let Some(tile) = tiles.tile(anchor_pos.x, anchor_pos.y) else {
                if !candidate.orientation.anchor_any {
                    return Some(format!("anchor-missing-tile@{},{} rel={:?}", anchor_pos.x, anchor_pos.y, anchor.position));
                }
                continue;
            };
            let (material, tile_mod, layer_name) = match anchor.layer {
                TileLayer::Foreground => (tile.foreground_material, tile.foreground_mod, "front"),
                TileLayer::Background => (tile.background_material, tile.background_mod, "back"),
            };
            let collision_connectable = matches!(anchor.layer, TileLayer::Foreground) && matches!(tile.collision, 2 | 5);
            let material_connectable = connectable_material(material);
            let tilled = root.gameplay().tile_mod(tile_mod).is_some_and(|definition| definition.tilled);
            let soil = root.gameplay().material(material).is_some_and(|definition| definition.soil);
            let material_match = !anchor.material.is_some_and(|required| required != material);
            let valid = (material_connectable || collision_connectable)
                && (!anchor.require_tilled || tilled)
                && (!anchor.require_soil || soil)
                && material_match;
            if valid {
                any_valid = true;
            } else if !candidate.orientation.anchor_any {
                let prefix = format!(
                    "@{},{} rel={:?} layer={layer_name} material={material} collision={} mod={tile_mod}",
                    anchor_pos.x, anchor_pos.y, anchor.position, tile.collision
                );
                if !material_connectable && !collision_connectable {
                    return Some(format!("anchor-not-connectable{prefix}"));
                }
                if anchor.require_tilled && !tilled {
                    return Some(format!("anchor-not-tilled{prefix}"));
                }
                if anchor.require_soil && !soil {
                    return Some(format!("anchor-not-soil{prefix}"));
                }
                if !material_match {
                    return Some(format!("anchor-material-mismatch{prefix} required={:?}", anchor.material));
                }
                return Some(format!("anchor-invalid{prefix}"));
            }
        }
        if any_valid { None } else { Some("anchorAny-no-valid-anchor".to_owned()) }
    }

    fn generated_object_orientation_valid(
        &self,
        root: &RustRoot,
        tiles: &GenerationTileArray,
        position: TilePos,
        candidate: &ObjectPlacementOrientation,
        protected_dungeon_ids: &BTreeSet<u16>,
        occupied_plant_spaces: &PlantSpaces,
        occupied_object_spaces: &OccupiedObjectSpaces,
    ) -> bool {
        let width = self.placement_world_size()[0] as i32;
        let height = self.placement_world_size()[1] as i32;
        let absolute = |relative: [i32; 2]| TilePos::new(
            position.x.saturating_add(relative[0]).rem_euclid(width),
            position.y.saturating_add(relative[1]),
        );

        // ObjectConfig::placementValid.
        for relative in &candidate.orientation.spaces {
            let position = absolute(*relative);
            if !(0..height).contains(&position.y) {
                return false;
            }
            let Some(tile) = tiles.tile(position.x, position.y) else { return false; };
            if tile.foreground_material != EMPTY_MATERIAL_ID
                || protected_dungeon_ids.contains(&tile.dungeon_id)
                || occupied_plant_spaces.blocks_objects(&position)
                || occupied_object_spaces.contains(&position)
            {
                return false;
            }
        }

        // ObjectConfig::anchorsValid.
        if candidate.orientation.anchors.is_empty() {
            return true;
        }
        let mut any_valid = false;
        for anchor in &candidate.orientation.anchors {
            let position = absolute(anchor.position);
            let valid = (0..height).contains(&position.y)
                && (tiles.tile(position.x, position.y).is_some_and(|tile| {
                    self.generated_object_anchor_valid(root, tile, anchor)
                }) || Self::object_material_anchor_valid(occupied_object_spaces, position, anchor));
            if valid {
                any_valid = true;
            } else if !candidate.orientation.anchor_any {
                return false;
            }
        }
        any_valid
    }

    /// An anchor on another Object's meta material: connectable in the
    /// Foreground, never soil, tilled or a named material.
    fn object_material_anchor_valid(spaces: &OccupiedObjectSpaces, position: TilePos, anchor: &ObjectAnchor) -> bool {
        matches!(anchor.layer, TileLayer::Foreground)
            && spaces.connectable.contains(&position)
            && !anchor.require_tilled && !anchor.require_soil && anchor.material.is_none()
    }

    fn generated_object_anchor_valid(
        &self,
        root: &RustRoot,
        tile: DenseTile,
        anchor: &ObjectAnchor,
    ) -> bool {
        let (material, tile_mod) = match anchor.layer {
            TileLayer::Foreground => (tile.foreground_material, tile.foreground_mod),
            TileLayer::Background => (tile.background_material, tile.background_mod),
        };
        // Vanilla WorldTile::isConnectable: configured connectable material,
        // or (Foreground only) a tile collision kind of Platform / Block.
        // The collision fallback matters for dungeon furniture and Farmables
        // anchored to collision-producing meta/material tiles.
        let collision_connectable = matches!(anchor.layer, TileLayer::Foreground)
            && matches!(tile.collision, 2 | 5);
        if !connectable_material(material) && !collision_connectable {
            return false;
        }
        if anchor.require_tilled
            && !root.gameplay().tile_mod(tile_mod).is_some_and(|definition| definition.tilled)
        {
            return false;
        }
        if anchor.require_soil
            && !root.gameplay().material(material).is_some_and(|definition| definition.soil)
        {
            return false;
        }
        if anchor.material.is_some_and(|required| required != material) {
            return false;
        }
        true
    }

    /// Direct semantic port of `WorldGenerator::placePlant` for generation
    /// tiles. Vanilla does not shift a failed Plant to neighbouring positions;
    /// it adjusts terrain inside the 3x3 PlantAdjustmentLimit window.

    /// `DungeonGeneratorWorld::placeSurfaceBiomeItems` deliberately uses the
    /// potential surface-floor list without `validBiomeItems`: the dungeon
    /// brush itself owns the placement site.
    fn surface_biome_placements_at(
        &self,
        x: i32,
        y: i32,
        tiles: &GenerationTileArray,
        distributions: &[BiomeItemDistribution],
        manifests: &[PlantDistributionManifest],
    ) -> Vec<BiomeItemPlacement> {
        let height = self.placement_world_size()[1] as i32;
        if y <= 0 || y >= height - 1 { return Vec::new(); }
        tiles.tile(x, y - 1).map(|tile| surface_floor_placements(tile.block_biome, x, y, distributions, manifests)).unwrap_or_default()
    }

    /// `BiomePlaceables::firstTreeType` for the block biome used by dungeon
    /// `biometree` brushes. Returns the owning distribution index as well so
    /// Generation.json can reconstruct the exact primary TreeVariant later.
    fn first_surface_tree_at(
        &self,
        x: i32,
        y: i32,
        tiles: &GenerationTileArray,
        distributions: &[BiomeItemDistribution],
        manifests: &[PlantDistributionManifest],
    ) -> Option<(usize, crate::entity::BiomePlantItem)> {
        first_surface_tree(tiles.tile(x, y)?.block_biome, distributions, manifests)
    }

    #[allow(clippy::too_many_arguments)]
    fn place_generated_object(
        &self,
        root: &RustRoot,
        tiles: &GenerationTileArray,
        position: TilePos,
        seed: u64,
        object_name: &str,
        parameters: JsonValue,
        source: &str,
        protected_dungeon_ids: &BTreeSet<u16>,
        occupied_plant_spaces: &PlantSpaces,
        occupied_object_spaces: &mut OccupiedObjectSpaces,
    ) -> Result<Option<GeneratedObjectDescriptor>> {
        // WorldGeneration: seed % 2 ? Left : Right. Direction enum is
        // Left=0, Right=1, so odd block seeds select Left.
        let requested_direction = if seed % 2 != 0 { 0u8 } else { 1u8 };
        self.place_generated_object_with_direction(
            root,
            tiles,
            position,
            seed,
            object_name,
            parameters,
            source,
            requested_direction,
            protected_dungeon_ids,
            occupied_plant_spaces,
            occupied_object_spaces,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn place_generated_plant(
        &self,
        _root: &RustRoot,
        tiles: &mut GenerationTileArray,
        position: TilePos,
        authority: &crate::entity::PlantAuthority,
        occupied_plant_spaces: &mut PlantSpaces,
        occupied_object_spaces: &OccupiedObjectSpaces,
        allow_dungeon_region: bool,
    ) -> Result<PlantPlacementOutcome> {
        place_plant_on(self.placement_world_size(), tiles, position, authority, occupied_plant_spaces, &occupied_object_spaces.root_sources, allow_dungeon_region)
    }

    /// DungeonGenerator Phase::BiomeTrees and Phase::BiomeItems
    /// (`DungeonGeneratorWorld::placeBiomeTree` / `placeSurfaceBiomeItems`),
    /// shared by terrestrial and floating dungeon world generation.
    #[allow(clippy::too_many_arguments)]
    fn place_dungeon_biome_brushes(
        &self,
        root: &RustRoot,
        tiles: &mut GenerationTileArray,
        distributions: &[BiomeItemDistribution],
        manifests: &[PlantDistributionManifest],
        biome_trees: Vec<DungeonDeferredEntity>,
        biome_items: Vec<DungeonDeferredEntity>,
        occupied_plant_spaces: &mut PlantSpaces,
        occupied_object_spaces: &mut OccupiedObjectSpaces,
        generated_plants: &mut Vec<GeneratedPlantDescriptor>,
        generated_objects: &mut Vec<GeneratedObjectDescriptor>,
    ) -> Result<()> {
        let no_protected_ids = BTreeSet::new();
        let tile_position = |position: [f32; 2]| TilePos::new(position[0].round() as i32, position[1].round() as i32);
        // DungeonGeneratorWriter::flush places them sorted by y + x / 1000.
        let sort_key = |d: &DungeonDeferredEntity| { let p = tile_position(d.position); p.y as f32 + p.x as f32 / 1000.0 };
        let mut biome_trees = biome_trees;
        let mut biome_items = biome_items;
        crate::game::cpp_sort::sort_by_key_f32(&mut biome_trees, sort_key);
        crate::game::cpp_sort::sort_by_key_f32(&mut biome_items, sort_key);
        // DungeonGenerator Phase::BiomeTrees: blockBiome(pos)->
        // surfacePlaceables.firstTreeType(), always the TreePair primary.
        for descriptor in biome_trees {
            let position = tile_position(descriptor.position);
            let Some((distribution_index, tree)) = self.first_surface_tree_at(
                position.x,
                position.y,
                tiles,
                distributions,
                manifests,
            ) else {
                continue;
            };
            let seed = self.seed_for(position.x, position.y);
            let wire = match build_plant_wire_entity(
                root.assets(),
                &tree,
                seed,
                position,
                EntityId::NULL,
            ) {
                Ok(wire) => wire,
                Err(error) => {
                    tracing::trace!(
                        x = position.x,
                        y = position.y,
                        source_part = %descriptor.source_part,
                        error = %error,
                        "dungeon biometree Plant could not be constructed"
                    );
                    continue;
                }
            };
            if matches!(self.place_generated_plant(
                root,
                tiles,
                position,
                &wire.authority,
                &mut *occupied_plant_spaces,
                &*occupied_object_spaces,
                true,
            )?, PlantPlacementOutcome::Placed) {
                generated_plants.push(GeneratedPlantDescriptor {
                    distribution_index: u32::try_from(distribution_index)
                        .context("dungeon biometree distribution index exceeds u32")?,
                    position: [position.x, position.y],
                    selection_position: Some([position.x, position.y]),
                    force_first_tree: true,
                    seed,
                });
            }
        }

        // DungeonGenerator Phase::BiomeItems. Vanilla requests only the
        // *potential* surface-floor list and sorts it; it does not call
        // `validBiomeItems` because the dungeon brush owns this exact site.
        for descriptor in biome_items {
            let position = tile_position(descriptor.position);
            let mut queue = self.surface_biome_placements_at(
                position.x,
                position.y,
                tiles,
                distributions,
                manifests,
            );
            // Vanilla sort(): std::sort, whose order of equal priorities matters.
            crate::game::cpp_sort::sort_by(&mut queue, |left, right| left.priority < right.priority);
            for placement in queue {
                let seed = self.seed_for(placement.position.x, placement.position.y);
                match &placement.item {
                    BiomeItem::Plant(item) => {
                        let wire = match build_plant_wire_entity(
                            root.assets(),
                            item,
                            seed,
                            placement.position,
                            EntityId::NULL,
                        ) {
                            Ok(wire) => wire,
                            Err(error) => {
                                tracing::trace!(
                                    x = placement.position.x,
                                    y = placement.position.y,
                                    source_part = %descriptor.source_part,
                                    error = %error,
                                    "dungeon biomeitems Plant could not be constructed"
                                );
                                continue;
                            }
                        };
                        if matches!(self.place_generated_plant(
                            root,
                            tiles,
                            placement.position,
                            &wire.authority,
                            &mut *occupied_plant_spaces,
                            &*occupied_object_spaces,
                            true,
                        )?, PlantPlacementOutcome::Placed) {
                            generated_plants.push(GeneratedPlantDescriptor {
                                distribution_index: u32::try_from(placement.distribution_index)
                                    .context("dungeon biomeitems distribution index exceeds u32")?,
                                position: [placement.position.x, placement.position.y],
                                selection_position: Some([placement.position.x, placement.position.y]),
                                force_first_tree: false,
                                seed,
                            });
                        }
                    }
                    BiomeItem::ObjectPool(pool) => {
                        let Some(entry) = pool.select(seed) else { continue; };
                        if let Ok(Some(object)) = self.place_generated_object(
                            root,
                            tiles,
                            placement.position,
                            seed,
                            entry.object_name.as_ref(),
                            entry.parameters.clone(),
                            &format!("dungeon-biomeitems:{}", descriptor.source_part),
                            &no_protected_ids,
                            &*occupied_plant_spaces,
                            &mut *occupied_object_spaces,
                        ) {
                            generated_objects.push(object);
                        }
                    }
                    BiomeItem::TreasureBoxSet(set) => {
                        let Ok(Some((container, treasure_pool))) = root.treasure().select_treasure_chest(
                            set,
                            self.placement_threat_level(),
                            seed,
                        ) else { continue; };
                        if let Ok(Some(object)) = self.place_generated_object(
                            root,
                            tiles,
                            placement.position,
                            seed,
                            &container,
                            json!({"treasurePools": [treasure_pool], "treasureSeed": seed}),
                            &format!("dungeon-biomeitems-treasure:{}", descriptor.source_part),
                            &no_protected_ids,
                            &*occupied_plant_spaces,
                            &mut *occupied_object_spaces,
                        ) {
                            generated_objects.push(object);
                        }
                    }
                    BiomeItem::MicroDungeonNames(_) => {}
                }
            }
        }

        Ok(())
    }

    fn seed_for(&self, x: i32, y: i32) -> u64 {
        random::static_u64(&[
            StaticPart::U64(self.placement_seed()),
            StaticPart::I32(x.rem_euclid(self.placement_world_size()[0] as i32)),
            StaticPart::I32(y),
            StaticPart::Str("Block"),
        ])
    }
}

impl GeneratedObjectPlacement for TerrestrialWorldPlan {
    fn placement_world_size(&self) -> [u32; 2] { self.definition.world_size }
    fn placement_seed(&self) -> u64 { self.profile.seed }
    fn placement_threat_level(&self) -> f32 { self.threat_level }
}
