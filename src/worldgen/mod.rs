#![allow(dead_code)]

//! Asset-driven LunaticEngine world-generation databases and terrestrial planet plan.
//!
//! LunaticEngine contains generation algorithms and typed contracts, not a
//! closed list of Vanilla content. The resolved base assets plus ordered Mod
//! patches define stars, terrestrial types, biomes, selectors and dungeons.

mod biome;
pub(crate) mod biome_placement;
mod celestial;
pub mod celestial_master;
pub mod celestial_sky;
mod dungeon;
mod dungeon_generator;
mod dungeon_stamp;
mod functions;
mod microdungeon;
pub(crate) mod parallel;
mod planet;
pub(crate) mod perlin;
mod perlin_d;
pub(crate) mod random;
mod selector;
mod terrestrial;
mod terrain;

#[allow(unused_imports)]
pub use biome::{BiomeDatabase, BiomeDefinition, BiomeOre, WeatherPoolEntry, WeatherProjectileDefinition, WeatherTypeDefinition};
#[allow(unused_imports)]
pub use dungeon_stamp::{DungeonClearOperation, DungeonDeferredEntity};
#[allow(unused_imports)]
pub use celestial::{CelestialDatabase, CelestialDatabaseSummary};
#[allow(unused_imports)]
pub use dungeon::{DungeonDatabase, DungeonDatabaseSummary, DungeonDefinitionSummary};
#[allow(unused_imports)]
pub use functions::{ConfigFunctionDatabase, ConfigFunctionDefinition};
#[allow(unused_imports)]
pub use planet::{
    export_manifest, generate_bootstrap_planet, DungeonReservationManifest, GeneratedCreatureDescriptor,
    GeneratedObjectDescriptor, GeneratedPlanet, generate_asteroids_world, generate_stored_planet, GeneratedPlantDescriptor, LayerManifest, PlanetBootstrapProfile,
    PlantDistributionManifest, SeedManifest, WorldGenerationManifest,
    GENERATOR_CONTRACT, MAX_DUNGEON_DEFERRED_ENTITIES, MAX_GENERATED_CREATURES,
};
pub use planet::RuntimeBiomes;
pub(crate) use planet::{first_surface_tree, place_plant_on, surface_floor_placements, PlantPlacementOutcome, PlantSite, PlantSpaces};
pub use planet::terraform::{BiomeBlockInfo, TerraformEdit, TerraformLayout};
pub(crate) use planet::{biome_distribution_manifests, connectable_material};
pub(crate) use biome_placement::{BiomeItem, BiomeItemDistribution, BiomeItemPlacement};
pub use planet::ship::{generate_ship_world, ship_generation_manifest, species_ship_structure, species_ship_structures, empty_structure_store, GeneratedShip, WorldStructure, SHIP_WORLD_SIZE};
pub use planet::floating::{block_seed, empty_tile, generate_floating_dungeon_world, plan_runtime_dungeon, ExtraDungeon, InstanceWorldOverrides, PlacedDungeon};
#[allow(unused_imports)]
pub use selector::{
    CompiledTerrainSelector, TerrainSelectorFactory, TerrainSelectorParameters,
};
#[allow(unused_imports)]
pub use terrestrial::{
    ResolvedTerrestrialDefinition, TerrestrialDatabase, TerrestrialDatabaseSummary,
};
#[allow(unused_imports)]
pub use terrain::{TerrainDatabase, TerrainDatabaseSummary, TerrainSelectorDefinition};

use crate::{assets::{star_json::StarJsonExt, AssetDatabase}, root::GameplayDatabases};
use anyhow::{Context, Result};
use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldgenDatabaseReport {
    pub config_functions: usize,
    pub biomes: usize,
    pub weather_types: usize,
    pub system_types: usize,
    pub planetary_types: usize,
    pub satellite_types: usize,
    pub planet_sizes: usize,
    pub terrestrial_types: usize,
    pub region_types: usize,
    pub terrain_selectors: usize,
    pub dungeons: usize,
}

/// Immutable process-wide catalogue consumed by Celestial and Terrestrial
/// generators. Resolved JSON remains owned by these databases and is never
/// copied into each World or generation job.
#[derive(Clone)]
pub struct WorldgenDatabases {
    functions: ConfigFunctionDatabase,
    biomes: BiomeDatabase,
    celestial: CelestialDatabase,
    terrestrial: TerrestrialDatabase,
    terrain: TerrainDatabase,
    dungeons: DungeonDatabase,
    player_start_search_y_range: i32,
    player_start_search_tries: i32,
    player_start_free_blocks_radius: i32,
    player_start_free_blocks_height: i32,
    report: WorldgenDatabaseReport,
}

impl WorldgenDatabases {
    pub fn compile(assets: &AssetDatabase, gameplay: &GameplayDatabases) -> Result<Self> {
        let functions = ConfigFunctionDatabase::compile(assets)
            .context("compile asset-driven config-function registry")?;
        let biomes = BiomeDatabase::compile(assets, gameplay, &functions)
            .context("compile asset-driven biome registry")?;
        let terrain = TerrainDatabase::compile(assets)
            .context("compile asset-driven terrain selector registry")?;
        let dungeons = DungeonDatabase::compile(assets)
            .context("compile asset-driven dungeon registry")?;
        let celestial = CelestialDatabase::compile(assets)
            .context("compile /celestial.config and celestial names")?;
        let terrestrial = TerrestrialDatabase::compile(assets, &terrain, &dungeons)
            .context("compile /terrestrial_worlds.config")?;
        let player_start_search_y_range = assets
            .read_json("/world_template.config:playerStartSearchYRange")
            .context("read /world_template.config:playerStartSearchYRange")?
            .star_i32()
            .context("/world_template.config.playerStartSearchYRange must use Vanilla Json::toInt semantics")?;
        if player_start_search_y_range <= 0 {
            anyhow::bail!("/world_template.config.playerStartSearchYRange must be positive");
        }
        let read_template_int = |query: &str| -> Result<i32> {
            assets
                .read_json(query)
                .with_context(|| format!("read {query}"))?
                .star_i32()
                .with_context(|| format!("{query} must use Vanilla Json::toInt semantics"))
        };
        let player_start_search_tries = read_template_int(
            "/world_template.config:playerStartSearchTries",
        )?;
        let player_start_free_blocks_radius = read_template_int(
            "/world_template.config:playerStartFreeBlocksRadius",
        )?;
        let player_start_free_blocks_height = read_template_int(
            "/world_template.config:playerStartFreeBlocksHeight",
        )?;
        if player_start_search_tries <= 0
            || player_start_free_blocks_radius < 0
            || player_start_free_blocks_height <= 0
        {
            anyhow::bail!("/world_template.config contains invalid player-start search dimensions");
        }

        let report = WorldgenDatabaseReport {
            config_functions: functions.len(),
            biomes: biomes.len(),
            weather_types: biomes.weather_type_count(),
            system_types: celestial.system_type_count(),
            planetary_types: celestial.planetary_type_count(),
            satellite_types: celestial.satellite_type_count(),
            planet_sizes: terrestrial.planet_size_count(),
            terrestrial_types: terrestrial.planet_type_count(),
            region_types: terrestrial.region_type_count(),
            terrain_selectors: terrain.len(),
            dungeons: dungeons.len(),
        };

        Ok(Self {
            functions,
            biomes,
            celestial,
            terrestrial,
            terrain,
            dungeons,
            player_start_search_y_range,
            player_start_search_tries,
            player_start_free_blocks_radius,
            player_start_free_blocks_height,
            report,
        })
    }

    pub fn functions(&self) -> &ConfigFunctionDatabase { &self.functions }
    pub fn biomes(&self) -> &BiomeDatabase { &self.biomes }
    pub fn celestial(&self) -> &CelestialDatabase { &self.celestial }
    pub fn terrestrial(&self) -> &TerrestrialDatabase { &self.terrestrial }
    pub fn terrain(&self) -> &TerrainDatabase { &self.terrain }
    pub fn dungeons(&self) -> &DungeonDatabase { &self.dungeons }
    pub fn player_start_search_y_range(&self) -> i32 { self.player_start_search_y_range }
    pub fn player_start_search_tries(&self) -> i32 { self.player_start_search_tries }
    pub fn player_start_free_blocks_radius(&self) -> i32 { self.player_start_free_blocks_radius }
    pub fn player_start_free_blocks_height(&self) -> i32 { self.player_start_free_blocks_height }
    pub fn report(&self) -> WorldgenDatabaseReport { self.report }
}

/// `DungeonGeneratorWriter::flush` order for biome tree / item brushes:
/// `sortByComputedValue(pos[1] + pos[0] / 1000.0f)`.
pub fn sorted_brush_positions(positions: &[[i32; 2]]) -> Vec<[i32; 2]> {
    let mut sorted = positions.to_vec();
    crate::game::cpp_sort::sort_by_key_f32(&mut sorted, |p| p[1] as f32 + p[0] as f32 / 1000.0);
    sorted
}
