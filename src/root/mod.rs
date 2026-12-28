pub mod behavior;
pub mod collections;
pub mod gameplay;

#[allow(unused_imports)]
pub use gameplay::{
    CollisionKind, GameplayDatabaseReport, GameplayDatabases, ItemDescriptor,
    BOUNDARY_MATERIAL_ID, EMPTY_MATERIAL_ID, FIRST_META_MATERIAL_ID, NO_MOD_ID, NULL_MATERIAL_ID,
    LiquidDefinition, LiquidEngineParameters, LiquidInteractionResult,
    LiquidMaterialInteraction, LiquidModInteraction, MaterialDamageProfile,
    MaterialDefinition, ModDefinition,
};

use crate::{
    assets::AssetDatabase,
    config::LuaConfig,
    entity::{EntityDatabaseReport, EntityDatabases},
    item::{ItemDatabase, ItemDatabaseReport, ObjectDatabase, TreasureDatabase, TreasureDatabaseReport},
    worldgen::{ResolvedTerrestrialDefinition, WorldgenDatabaseReport, WorldgenDatabases},
    starbound_lua::dialect::LuaApiContract,
    scripting::backend::LuaBackendSelector,
    starbound_lua::gameplay::{
        host::RootHost,
        types::{ModApiError, ModApiErrorKind},
    },
};
use anyhow::{bail, Context, Result};
use serde_json::Value as JsonValue;
use std::{collections::{BTreeMap, BTreeSet}, sync::Arc, time::Instant};

#[derive(Debug, Clone, Copy)]
pub struct CelestialBaseInformation {
    pub planet_orbital_levels: i32,
    pub satellite_orbital_levels: i32,
    pub chunk_size: i32,
    pub xy_coord_range: [i32; 2],
    pub z_coord_range: [i32; 2],
}

/// Immutable, process-wide view of the resolved Starbound asset database.
///
/// `AssetDatabase` owns raw files and JSON patches. `RustRoot` compiles
/// immutable gameplay databases and discovery indexes so Worlds never rescan
/// assets or perform filename-driven discovery in their tick path.
#[derive(Clone)]
pub struct RustRoot {
    assets: Arc<AssetDatabase>,
    gameplay: Arc<GameplayDatabases>,
    worldgen: Arc<WorldgenDatabases>,
    entities: Arc<EntityDatabases>,
    items: Arc<ItemDatabase>,
    object_database: Arc<ObjectDatabase>,
    treasure: Arc<TreasureDatabase>,
    behavior: Arc<behavior::BehaviorDatabase>,
    species: Arc<BTreeSet<String>>,
    species_definitions: Arc<BTreeMap<String, Arc<JsonValue>>>,
    biomes: Arc<BTreeSet<String>>,
    entity_definitions: Arc<BTreeMap<String, BTreeSet<String>>>,
    celestial_base: CelestialBaseInformation,
}

impl RustRoot {
    pub fn build(assets: Arc<AssetDatabase>, lua: &LuaConfig) -> Result<Self> {
        let lua_api_contract = LuaApiContract::from_lua_config(lua)
            .map_err(anyhow::Error::msg)
            .context("resolve Starbound Lua API dialect")?;
        let lua_backend = LuaBackendSelector::select(lua, lua_api_contract)
            .context("resolve Starbound gameplay Lua backend")?;
        tracing::info!(
            lua_dialect = lua_api_contract.dialect_name(),
            lua_backend = lua_backend.name(),
            "Resolved Starbound gameplay Lua contract"
        );
        let gameplay_started = Instant::now();
        tracing::info!("Loading material, tile-mod, liquid, and item-drop asset definitions");
        let gameplay = Arc::new(GameplayDatabases::compile(&assets)
            .context("compile Material/Mod/Liquid gameplay databases")?);
        tracing::info!(
            elapsed_seconds = gameplay_started.elapsed().as_secs_f64(),
            materials = gameplay.material_count(),
            tile_mods = gameplay.mod_count(),
            liquids = gameplay.liquid_count(),
            "Gameplay asset definitions loaded"
        );

        let entities_started = Instant::now();
        tracing::info!("Loading Plant, Monster, NPC, and spawn-type definitions");
        let entities = Arc::new(EntityDatabases::compile(&assets)
            .context("compile Monster/NPC entity databases")?);
        tracing::info!(
            elapsed_seconds = entities_started.elapsed().as_secs_f64(),
            monsters = entities.report().monster_types,
            monster_parts = entities.report().monster_parts,
            monster_skills = entities.report().monster_skills,
            monster_color_sets = entities.report().monster_color_sets,
            named_functions = entities.report().named_functions,
            npcs = entities.report().npc_types,
            grasses = entities.report().grass_types,
            bushes = entities.report().bush_types,
            tree_stems = entities.report().tree_stem_types,
            tree_foliage = entities.report().tree_foliage_types,
            spawn_types = entities.report().spawn_types,
            status_effects = entities.report().status_effects,
            rejected_status_effects = entities.report().rejected_status_effects,
            "Entity definition assets loaded"
        );

        crate::diagnostics::heap::log_load_step("entity definitions");
        let items_started = Instant::now();
        tracing::info!("Loading ObjectDatabase, ItemDatabase, and object-item definitions");
        let object_database = Arc::new(ObjectDatabase::compile(assets.clone(), &lua.error_policy)
            .context("compile ObjectDatabase")?);
        crate::diagnostics::heap::log_load_step("object database");
        let items = Arc::new(ItemDatabase::compile(assets.clone(), gameplay.clone(), entities.plants_arc(), &lua.error_policy, lua_api_contract, lua_backend)
            .context("compile ItemDatabase")?);
        let treasure = Arc::new(TreasureDatabase::compile(assets.as_ref(), items.clone())
            .context("compile TreasureDatabase")?);
        let object_report = object_database.report();
        let item_report = items.report();
        let treasure_report = treasure.report();
        tracing::info!(
            elapsed_seconds = items_started.elapsed().as_secs_f64(),
            items = items.count(),
            object_types = object_report.objects,
            world_only_objects = object_report.world_only_objects,
            rejected_objects = object_report.rejected_objects,
            object_items = item_report.object_items,
            rejected_object_items = item_report.rejected_object_items,
            builder_items = item_report.builder_items,
            recipes = item_report.recipes,
            generated_blueprints = item_report.generated_blueprints,
            codexes = item_report.codexes,
            generated_codex_items = item_report.generated_codex_items,
            stored_functions = item_report.stored_functions,
            stored_functions2 = item_report.stored_functions2,
            treasure_pools = treasure_report.pools,
            treasure_chest_sets = treasure_report.chest_sets,
            "Item, recipe, codex and treasure definitions loaded"
        );

        #[cfg(feature = "rustlua")]
        crate::starbound_lua::luars::release_item_context();
        crate::diagnostics::heap::log_load_step("treasure");
        let worldgen_started = Instant::now();
        tracing::info!("Loading biome, terrain selector, dungeon, and celestial assets");
        let worldgen = Arc::new(WorldgenDatabases::compile(&assets, gameplay.as_ref())
            .context("compile Celestial/Terrestrial world-generation databases")?);
        tracing::info!(
            elapsed_seconds = worldgen_started.elapsed().as_secs_f64(),
            biomes = worldgen.report().biomes,
            weather_types = worldgen.report().weather_types,
            terrain_selectors = worldgen.report().terrain_selectors,
            dungeons = worldgen.report().dungeons,
            "World-generation assets loaded"
        );

        crate::diagnostics::heap::log_load_step("worldgen databases");
        let index_started = Instant::now();
        tracing::info!("Indexing species, biome, object, plant, grass, and bush definitions");
        let mut species = BTreeSet::new();
        let mut species_definitions = BTreeMap::new();
        for path in assets.scan_suffix(".species") {
            let value = match assets.read_json(&path) {
                Ok(value) => value,
                Err(error) => {
                    tracing::debug!(asset = %path, %error, "skipping unreadable species definition");
                    continue;
                }
            };
            let name = value
                .get("kind")
                .or_else(|| value.get("species"))
                .and_then(|value| value.as_str())
                .unwrap_or_else(|| {
                    path.rsplit('/').next().unwrap_or(path.as_str()).trim_end_matches(".species")
                })
                .trim()
                .to_ascii_lowercase();
            if !name.is_empty() {
                species.insert(name.clone());
                if species_definitions.insert(name.clone(), value.clone()).is_some() {
                    bail!("species '{name}' is defined more than once in the resolved asset graph");
                }
            }
        }

        let mut biomes = BTreeSet::new();
        for path in assets.scan_suffix(".biome") {
            let value = match assets.read_json(&path) {
                Ok(value) => value,
                Err(error) => {
                    tracing::debug!(asset = %path, %error, "skipping unreadable biome definition");
                    continue;
                }
            };
            let name = value
                .get("name")
                .or_else(|| value.get("biomeName"))
                .and_then(|value| value.as_str())
                .unwrap_or_else(|| {
                    path.rsplit('/').next().unwrap_or(path.as_str()).trim_end_matches(".biome")
                })
                .trim()
                .to_ascii_lowercase();
            if !name.is_empty() {
                biomes.insert(name);
            }
        }

        let mut entity_definitions = BTreeMap::<String, BTreeSet<String>>::new();
        for (kind, suffix, keys) in [
            ("npc", ".npctype", &["type", "npcType", "name"][..]),
            ("monster", ".monstertype", &["type", "monsterType", "name"][..]),
            ("object", ".object", &["objectName", "name"][..]),
            ("plantStem", ".modularstem", &["name", "stemName"][..]),
            ("plantFoliage", ".modularfoliage", &["name", "foliageName"][..]),
            ("grass", ".grass", &["name", "grassName"][..]),
            ("bush", ".bush", &["name", "bushName"][..]),
        ] {
            let definitions = entity_definitions.entry(kind.to_ascii_lowercase()).or_default();
            for path in assets.scan_suffix(suffix) {
                let value = match assets.read_json(&path) {
                    Ok(value) => value,
                    Err(error) => {
                        tracing::debug!(asset = %path, %error, "skipping unreadable entity definition");
                        continue;
                    }
                };
                let declared = keys
                    .iter()
                    .find_map(|key| value.get(*key).and_then(|value| value.as_str()))
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        path.rsplit('/').next().unwrap_or(path.as_str()).trim_end_matches(suffix).to_owned()
                    })
                    .trim()
                    .to_ascii_lowercase();
                if !declared.is_empty() {
                    definitions.insert(declared);
                }
            }
        }

        let celestial = worldgen.celestial();
        let celestial_base = CelestialBaseInformation {
            planet_orbital_levels: celestial.planet_orbital_levels(),
            satellite_orbital_levels: celestial.satellite_orbital_levels(),
            chunk_size: celestial.chunk_size(),
            xy_coord_range: celestial.xy_coord_range(),
            z_coord_range: celestial.z_coord_range(),
        };

        if species.is_empty() {
            tracing::warn!("RustRoot found no .species definitions; login species checks will be audit-only");
        }

        let startup_json_cache_entries = assets.json_cache_entries();
        tracing::info!(
            materials = gameplay.material_count(),
            meta_materials = gameplay.meta_material_count(),
            tile_mods = gameplay.mod_count(),
            liquids = gameplay.liquid_count(),
            material_errors = gameplay.report().material_errors,
            mod_errors = gameplay.report().mod_errors,
            liquid_errors = gameplay.report().liquid_errors,
            species = species.len(),
            biomes = biomes.len(),
            npc_types = entities.report().npc_types,
            monster_types = entities.report().monster_types,
            monster_parts = entities.report().monster_parts,
            monster_skills = entities.report().monster_skills,
            monster_color_sets = entities.report().monster_color_sets,
            named_functions = entities.report().named_functions,
            rejected_npcs = entities.report().rejected_npcs,
            rejected_monsters = entities.report().rejected_monsters,
            rejected_plants = entities.report().rejected_plants,
            spawn_types = entities.report().spawn_types,
            rejected_spawn_types = entities.report().rejected_spawn_types,
            object_types = entity_definitions.get("object").map_or(0, BTreeSet::len),
            item_definitions = items.count(),
            object_items = items.report().object_items,
            rejected_object_items = items.report().rejected_object_items,
            builder_items = items.report().builder_items,
            plant_stems = entities.report().tree_stem_types,
            plant_foliage = entities.report().tree_foliage_types,
            grasses = entities.report().grass_types,
            bushes = entities.report().bush_types,
            config_functions = worldgen.report().config_functions,
            compiled_biomes = worldgen.report().biomes,
            weather_types = worldgen.report().weather_types,
            system_types = worldgen.report().system_types,
            planetary_types = worldgen.report().planetary_types,
            satellite_types = worldgen.report().satellite_types,
            terrestrial_types = worldgen.report().terrestrial_types,
            planet_sizes = worldgen.report().planet_sizes,
            region_types = worldgen.report().region_types,
            terrain_selectors = worldgen.report().terrain_selectors,
            dungeons = worldgen.report().dungeons,
            asset_digest = %assets.digest_hex(),
            startup_json_cache_entries,
            elapsed_seconds = index_started.elapsed().as_secs_f64(),
            "RustRoot gameplay asset indexes compiled"
        );
        crate::diagnostics::heap::log_load_step("definition index");
        assets.clear_json_cache();
        crate::diagnostics::heap::log_load_step("json cache cleared");
        tracing::info!(
            released_json_entries = startup_json_cache_entries,
            "Released transient startup JSON cache; selected lazy assets will be reloaded on demand"
        );
        let behavior = Arc::new(behavior::BehaviorDatabase::compile(assets.as_ref())
            .context("compile BehaviorDatabase")?);
        crate::diagnostics::heap::log_load_step("behavior trees");
        tracing::info!(behavior_trees = behavior.tree_count(), "BehaviorDatabase loaded");
        Ok(Self {
            behavior,
            assets,
            gameplay,
            worldgen,
            entities,
            items,
            object_database,
            treasure,
            species: Arc::new(species),
            species_definitions: Arc::new(species_definitions),
            biomes: Arc::new(biomes),
            entity_definitions: Arc::new(entity_definitions),
            celestial_base,
        })
    }

    pub fn assets(&self) -> &Arc<AssetDatabase> { &self.assets }
    pub fn asset_digest_hex(&self) -> String { self.assets.digest_hex() }
    pub fn asset_count(&self) -> usize { self.assets.asset_count() }
    pub fn material_count(&self) -> usize { self.gameplay.material_count() }
    pub fn meta_material_count(&self) -> usize { self.gameplay.meta_material_count() }
    pub fn mod_count(&self) -> usize { self.gameplay.mod_count() }
    pub fn liquid_count(&self) -> usize { self.gameplay.liquid_count() }
    pub fn gameplay_database_report(&self) -> GameplayDatabaseReport { self.gameplay.report() }
    pub fn gameplay(&self) -> &Arc<GameplayDatabases> { &self.gameplay }
    pub fn worldgen(&self) -> &Arc<WorldgenDatabases> { &self.worldgen }
    pub fn entities(&self) -> &Arc<EntityDatabases> { &self.entities }
    pub fn items(&self) -> &Arc<ItemDatabase> { &self.items }
    pub fn object_database(&self) -> &Arc<ObjectDatabase> { &self.object_database }
    pub fn treasure(&self) -> &Arc<TreasureDatabase> { &self.treasure }
    pub fn behavior(&self) -> &Arc<behavior::BehaviorDatabase> { &self.behavior }
    pub fn item_count(&self) -> usize { self.items.count() }
    pub fn item_database_report(&self) -> ItemDatabaseReport { self.items.report() }
    pub fn treasure_database_report(&self) -> TreasureDatabaseReport { self.treasure.report() }
    pub fn entity_database_report(&self) -> EntityDatabaseReport { self.entities.report() }
    pub fn worldgen_database_report(&self) -> WorldgenDatabaseReport { self.worldgen.report() }
    pub fn resolve_terrestrial_definition(&self, type_name: &str, size_name: &str) -> Result<ResolvedTerrestrialDefinition> {
        self.worldgen.terrestrial().resolve(type_name, size_name)
    }
    pub fn species_count(&self) -> usize { self.species.len() }

    /// Deterministic fallback used only when an NPC asset does not specify a
    /// species. The ordering is the resolved asset key ordering, not a
    /// hard-coded Vanilla preference list.
    pub fn first_species(&self) -> Option<String> {
        self.species.iter().next().cloned()
    }

    pub fn species_definition(&self, species: &str) -> Result<Arc<JsonValue>> {
        let canonical = species.trim().to_ascii_lowercase();
        if canonical.is_empty() {
            bail!("species definition lookup cannot use an empty name");
        }
        self.species_definitions
            .get(&canonical)
            .cloned()
            .with_context(|| format!("resolved assets contain no species definition '{species}'"))
    }
    pub fn biome_count(&self) -> usize { self.biomes.len() }
    pub fn has_biome(&self, name: &str) -> bool { self.biomes.contains(&name.trim().to_ascii_lowercase()) }

    /// Temporary bootstrap-only biome selection. The real Celestial/Terrestrial
    /// pipeline supplies the generated planet's primary biome; LunaticEngine does
    /// not contain a closed preference list of Vanilla biome names.
    pub fn preferred_biome(&self) -> Result<String> {
        self.biomes
            .iter()
            .next()
            .cloned()
            .context("RustRoot has no usable .biome definition")
    }
    pub fn celestial_base_information(&self) -> CelestialBaseInformation { self.celestial_base }
    pub fn entity_definition_count(&self, kind: &str) -> usize {
        self.entity_definitions.get(&kind.trim().to_ascii_lowercase()).map_or(0, BTreeSet::len)
    }
    pub fn has_entity_definition(&self, kind: &str, name: &str) -> bool {
        self.entity_definitions
            .get(&kind.trim().to_ascii_lowercase())
            .is_some_and(|definitions| definitions.contains(&name.trim().to_ascii_lowercase()))
    }

    pub fn material_id(&self, name: &str) -> Option<u16> { self.gameplay.material_id(name) }
    pub fn mod_id(&self, name: &str) -> Option<u16> { self.gameplay.mod_id(name) }
    pub fn liquid_id(&self, name: &str) -> Option<u8> { self.gameplay.liquid_id(name) }

    pub fn material_definition(&self, material_id: u16) -> Option<&MaterialDefinition> {
        self.gameplay.material(material_id)
    }

    pub fn mod_definition(&self, mod_id: u16) -> Option<&ModDefinition> {
        self.gameplay.tile_mod(mod_id)
    }

    pub fn liquid_definition(&self, liquid_id: u8) -> Option<&LiquidDefinition> {
        self.gameplay.liquid(liquid_id)
    }

    pub fn material_damage_profile(&self, material_id: u16) -> Option<MaterialDamageProfile> {
        self.gameplay.material_damage_profile(material_id)
    }

    pub fn liquid_interaction(&self, target: u8, other: u8) -> Option<LiquidInteractionResult> {
        self.gameplay.liquid_interaction(target, other)
    }

    pub fn liquid_material_interaction(&self, liquid: u8, material: u16) -> Option<LiquidMaterialInteraction> {
        self.gameplay.liquid_material_interaction(liquid, material)
    }

    pub fn liquid_mod_interaction(&self, liquid: u8, tile_mod: u16) -> Option<LiquidModInteraction> {
        self.gameplay.liquid_mod_interaction(liquid, tile_mod)
    }

    pub fn preferred_ground_material(&self) -> Result<(String, u16)> {
        for name in ["dirt", "cobblestone", "stone", "rock01"] {
            if let Some(id) = self.material_id(name) {
                return Ok((name.to_owned(), id));
            }
        }
        self.gameplay.first_real_material()
            .map(|definition| (definition.name.to_string(), definition.id))
            .context("RustRoot has no material suitable for generated terrain")
    }

    /// Validate a species declared in ClientConnect against the resolved asset
    /// database. Empty species indexes are accepted in audit mode because some
    /// heavily modified asset packs hide species behind non-standard files.
    pub fn validate_player_species(&self, species: &str) -> Result<()> {
        if self.species.is_empty() {
            return Ok(());
        }
        let canonical = species.trim().to_ascii_lowercase();
        if canonical.is_empty() {
            bail!("ClientConnect player species is empty");
        }
        if !self.species.contains(&canonical) {
            bail!(
                "ClientConnect species '{species}' is absent from the resolved Rust asset database"
            );
        }
        Ok(())
    }
}


impl RootHost for RustRoot {
    fn asset_exists(&self, path: &str) -> std::result::Result<bool, ModApiError> {
        Ok(self.assets.asset_exists(path))
    }

    fn asset_json(&self, path: &str) -> std::result::Result<JsonValue, ModApiError> {
        self.assets
            .read_json(path)
            .map(|value| value.as_ref().clone())
            .map_err(|error| {
                let kind = if self.assets.asset_exists(path) {
                    ModApiErrorKind::HostRejected
                } else {
                    ModApiErrorKind::MissingAsset
                };
                ModApiError::new(
                    kind,
                    format!("RustRoot could not resolve JSON asset '{path}': {error:#}"),
                )
            })
    }

    fn item_config(
        &self,
        descriptor: &JsonValue,
        level: Option<f64>,
        seed: Option<u64>,
    ) -> std::result::Result<JsonValue, ModApiError> {
        let descriptor = ItemDescriptor::parse(descriptor).map_err(|error| {
            ModApiError::new(ModApiErrorKind::InvalidArgument, format!("invalid item descriptor: {error:#}"))
        })?;
        if descriptor.is_null() {
            return Ok(JsonValue::Null);
        }
        self.items.resolve_config(&descriptor, level, seed)
            .map(|config| config.to_root_json())
            .map_err(|error| {
                let kind = if self.items.contains(descriptor.name()) {
                    ModApiErrorKind::HostRejected
                } else {
                    ModApiErrorKind::MissingAsset
                };
                ModApiError::new(kind, format!("RustRoot itemConfig failed for '{}': {error:#}", descriptor.name()))
            })
    }
}
