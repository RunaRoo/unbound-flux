//! FloatingDungeon instance worlds (Vanilla `generateFloatingDungeonWorldParameters`,
//! `WorldLayout::buildFloatingDungeonLayout`, `WorldServer::init(firstTime)`
//! dungeon placement and `UniverseServer::instanceWorldPromise` flag actions).
//!
//! The world has no terrain: every tile is empty until the primary dungeon
//! (and the `placeDungeon` universe flag actions targeting the instance) are
//! stamped. Dungeon Objects go through the same ObjectDatabase placement as
//! planets; other dungeon brushes stay deferred for their runtime owners.

use super::*;
use crate::worldgen::dungeon_stamp::DungeonStampPlan;

pub const FLOATING_GENERATOR_CONTRACT: &str = "lunatic-floating-dungeon-v1";

/// `/instance_worlds.config` entry options that change the generated world.
#[derive(Debug, Clone, Default)]
pub struct InstanceWorldOverrides {
    /// InstanceWorldId level (threatLevel override).
    pub level: Option<f32>,
    pub beam_up_rule: Option<String>,
    pub disable_death_drops: bool,
    pub sky_parameters: JsonValue,
}

/// A dungeon to stamp after the primary one (`placeDungeon` flag action).
#[derive(Debug, Clone)]
pub struct ExtraDungeon {
    pub dungeon: String,
    pub position: [i32; 2],
}

pub(crate) struct FloatingPlacement {
    pub(crate) world_size: [u32; 2],
    pub(crate) seed: u64,
    pub(crate) threat: f32,
}

impl GeneratedObjectPlacement for FloatingPlacement {
    fn placement_world_size(&self) -> [u32; 2] { self.world_size }
    fn placement_seed(&self) -> u64 { self.seed }
    fn placement_threat_level(&self) -> f32 { self.threat }
}

fn color_json(value: Option<&JsonValue>) -> JsonValue {
    // jsonFromColor drops a 255 alpha.
    match value.and_then(JsonValue::as_array) {
        Some(c) if c.len() == 4 && c[3].as_u64() == Some(255) => JsonValue::Array(c[..3].to_vec()),
        Some(c) => JsonValue::Array(c.clone()),
        None => json!([0, 0, 0]),
    }
}

/// `FloatingDungeonWorldParameters::store()` (+ "type") from
/// `/dungeon_worlds.config:<name>`.
fn world_parameters(name: &str, config: &JsonValue, overrides: &InstanceWorldOverrides) -> Result<JsonValue> {
    let s = |k: &str| config.get(k).and_then(JsonValue::as_str).map(str::to_owned);
    let size = config.get("worldSize").and_then(JsonValue::as_array).context("dungeon world requires worldSize")?;
    let size = [size.first().and_then(JsonValue::as_u64).unwrap_or(0), size.get(1).and_then(JsonValue::as_u64).unwrap_or(0)];
    let base_height = config.get("dungeonBaseHeight").and_then(JsonValue::as_i64).context("dungeon world requires dungeonBaseHeight")?;
    let (day_music, night_music) = match s("musicTrack") { Some(t) => (Some(t.clone()), Some(t)), None => (s("dayMusicTrack"), s("nightMusicTrack")) };
    let (day_noise, night_noise) = match s("ambientNoises") { Some(t) => (Some(t.clone()), Some(t)), None => (s("dayAmbientNoises"), s("nightAmbientNoises")) };
    let threat = overrides.level.map(f64::from).unwrap_or_else(|| config.get("threatLevel").and_then(JsonValue::as_f64).unwrap_or(0.0));
    Ok(json!({
        "type": "FloatingDungeonWorldParameters",
        "typeName": name,
        "threatLevel": threat,
        "worldSize": size,
        "gravity": config.get("gravity").and_then(JsonValue::as_f64).context("dungeon world requires gravity")?,
        "airless": config.get("airless").and_then(JsonValue::as_bool).unwrap_or(false),
        "weatherPool": config.get("weatherPool").cloned().unwrap_or_else(|| json!([])),
        "environmentStatusEffects": config.get("environmentStatusEffects").cloned().unwrap_or_else(|| json!([])),
        "overrideTech": config.get("overrideTech").cloned().unwrap_or(JsonValue::Null),
        "globalDirectives": config.get("globalDirectives").cloned().unwrap_or(JsonValue::Null),
        "beamUpRule": overrides.beam_up_rule.clone().or_else(|| s("beamUpRule")).unwrap_or_else(|| "Surface".to_owned()),
        "disableDeathDrops": overrides.disable_death_drops,
        "terraformed": false,
        "worldEdgeForceRegions": s("worldEdgeForceRegions").unwrap_or_else(|| "Top".to_owned()),
        "dungeonBaseHeight": base_height,
        "dungeonSurfaceHeight": config.get("dungeonSurfaceHeight").and_then(JsonValue::as_i64).unwrap_or(base_height),
        "dungeonUndergroundLevel": config.get("dungeonUndergroundLevel").and_then(JsonValue::as_i64).unwrap_or(0),
        "primaryDungeon": s("primaryDungeon").context("dungeon world requires primaryDungeon")?,
        "biome": s("biome"),
        "ambientLightLevel": color_json(config.get("ambientLightLevel")),
        "dayMusicTrack": day_music,
        "nightMusicTrack": night_music,
        "dayAmbientNoises": day_noise,
        "nightAmbientNoises": night_noise,
    }))
}

/// Vanilla `generateFloatingDungeonWorldParameters(dungeonWorldName)`.
pub(crate) fn floating_dungeon_world_parameters(root: &RustRoot, name: &str) -> Result<JsonValue> {
    let config = root.assets().read_json(&format!("/dungeon_worlds.config:{name}"))?;
    world_parameters(name, &config, &InstanceWorldOverrides::default())
}

/// Mark biome-variant stamps with the Biome meta materials Vanilla's
/// DungeonGeneratorWorld writes; `replace_biome_blocks` resolves them.
fn apply_raw_stamp(tile: &mut DenseTile, liquid: &mut Option<LiquidState>, stamp: &DungeonTileStamp) {
    let meta = |variant: u8| if variant == 0 { BIOME_MATERIAL_ID } else { BIOME1_MATERIAL_ID + (variant - 1).min(4) as u16 };
    if let Some(v) = stamp.foreground_biome_variant { tile.foreground_material = meta(v); }
    else if let Some(m) = stamp.foreground_material { tile.foreground_material = m; }
    if let Some(v) = stamp.background_biome_variant { tile.background_material = meta(v); }
    else if let Some(m) = stamp.background_material { tile.background_material = m; }
    if let Some(v) = stamp.foreground_mod { tile.foreground_mod = v; }
    if let Some(v) = stamp.background_mod { tile.background_mod = v; }
    if let Some(v) = stamp.foreground_hue { tile.foreground_hue = v; }
    if let Some(v) = stamp.background_hue { tile.background_hue = v; }
    if let Some(v) = stamp.foreground_mod_hue { tile.foreground_mod_hue = v; }
    if let Some(v) = stamp.background_mod_hue { tile.background_mod_hue = v; }
    if let Some(v) = stamp.foreground_color { tile.foreground_color = v; }
    if let Some(v) = stamp.background_color { tile.background_color = v; }
    if stamp.clear_liquid { *liquid = None; }
    if let Some(v) = stamp.liquid { *liquid = Some(v); }
    if let Some(v) = stamp.dungeon_id { tile.dungeon_id = v; }
}

pub fn empty_tile() -> DenseTile {
    DenseTile {
        foreground_material: EMPTY_MATERIAL_ID,
        background_material: EMPTY_MATERIAL_ID,
        foreground_mod: NO_MOD_ID,
        background_mod: NO_MOD_ID,
        dungeon_id: DungeonId::NONE.0,
        collision: 1,
        ..DenseTile::default()
    }
}

#[allow(clippy::too_many_arguments)]
pub fn generate_floating_dungeon_world<F>(
    root: &Arc<RustRoot>,
    world_key: &str,
    dungeon_world: &str,
    seed: u64,
    overrides: &InstanceWorldOverrides,
    extra_dungeons: &[ExtraDungeon],
    save_sector: F,
) -> Result<GeneratedPlanet>
where
    F: Fn(&CompactSector) -> Result<()> + Sync,
{
    let config = root.assets().read_json(&format!("/dungeon_worlds.config:{dungeon_world}"))
        .or_else(|_| root.assets().read_json("/dungeon_worlds.config")
            .and_then(|all| all.get(dungeon_world).cloned().map(Arc::new)
                .with_context(|| format!("unknown dungeon world '{dungeon_world}'"))))?;
    let parameters = world_parameters(dungeon_world, &config, overrides)?;
    let size = [parameters["worldSize"][0].as_u64().unwrap_or(0) as u32, parameters["worldSize"][1].as_u64().unwrap_or(0) as u32];
    if size[0] == 0 || size[1] == 0 { bail!("dungeon world '{dungeon_world}' has an empty worldSize"); }
    let geometry = WorldGeometry::new(size[0], size[1]);
    let threat = parameters["threatLevel"].as_f64().unwrap_or(0.0) as f32;
    let gravity = parameters["gravity"].as_f64().unwrap_or(0.0) as f32;
    let base_height = parameters["dungeonBaseHeight"].as_i64().unwrap_or(0) as i32;
    let surface_height = parameters["dungeonSurfaceHeight"].as_i64().unwrap_or(base_height as i64) as i32;
    let primary = parameters["primaryDungeon"].as_str().unwrap_or_default().to_owned();
    let biome_name = parameters["biome"].as_str().map(str::to_owned);

    // buildFloatingDungeonLayout: one layer at y 0, one region whose biome is
    // registered with verticalMidPoint = dungeonSurfaceHeight; buildRegion
    // seeds the Biome with staticRandomU64(seed, "BiomeSeed").
    let biome_seed = crate::worldgen::random::static_u64(&[
        crate::worldgen::random::StaticPart::U64(seed),
        crate::worldgen::random::StaticPart::Str("BiomeSeed"),
    ]);
    let biome = match &biome_name {
        Some(name) => Some(Arc::new(root.worldgen().biomes().resolve(name, biome_seed, surface_height as f32, threat,
            root.gameplay(), root.worldgen().functions(), root.assets(), root.entities().plants())?)),
        None => None,
    };
    let biome_index = u8::from(biome.is_some());
    let region = json!({
        "terrainSelectorIndex": 0, "foregroundCaveSelectorIndex": 0, "backgroundCaveSelectorIndex": 0,
        "blockBiomeIndex": biome_index, "environmentBiomeIndex": biome_index,
        "caveLiquid": 0, "caveLiquidSeedDensity": 0.0, "oceanLiquid": 0, "oceanLiquidLevel": 0,
        "encloseLiquids": false, "fillMicrodungeons": false,
        "subBlockSelectorIndexes": [], "foregroundOreSelectorIndexes": [], "backgroundOreSelectorIndexes": []
    });
    let region_data = json!({
        "worldSize": size,
        "biomes": biome.as_ref().map(|b| vec![b.to_client_json()]).unwrap_or_default(),
        "terrainSelectors": [],
        "layers": [{"yStart": 0, "boundaries": [], "cells": [region]}],
        "regionBlending": 0.0,
        "blockNoise": null,
        "blendNoise": null,
        "playerStartSearchRegions": []
    });

    let mut tiles = GenerationTileArray::new(size[0] as i32, size[1] as i32);
    for sector in &mut tiles.sectors {
        for tile in sector.tiles.iter_mut() {
            *tile = DenseTile { block_biome: biome_index, environment_biome: biome_index, ..empty_tile() };
        }
    }

    // WorldServer::init(firstTime): template dungeons {primaryDungeon,
    // dungeonBaseHeight, baseX 0, xVariance 0, force}, generator seed =
    // worldSeed, dungeon ids from 0; then the instance's flag actions
    // (placeDungeon with seedFor(position), dungeon id 0).
    let mut metadata = RustWorldMetadata::new(world_key, geometry)?;
    metadata.topology = WorldTopology::Cyclic;
    metadata.respawn_in_world = false;
    let mut placements: Vec<(String, TilePos, u64, u16)> = vec![(primary.clone(), TilePos::new(0, base_height), seed, 0)];
    let placement = FloatingPlacement { world_size: size, seed, threat };
    for extra in extra_dungeons {
        placements.push((extra.dungeon.clone(), TilePos::new(geometry.xwrap_i32(extra.position[0]), extra.position[1]),
            placement.seed_for(extra.position[0], extra.position[1]), 0));
    }
    let mut player_start = None;
    let mut deferred = Vec::new();
    let mut stats = Vec::new();
    let mut stamped = BTreeSet::new();
    for (index, (name, anchor, dungeon_seed, dungeon_id)) in placements.into_iter().enumerate() {
        // Template dungeons and flag actions are both force-placed
        // (WorldServer::placeDungeon forcePlacement defaults to true).
        let attempt = root.worldgen().dungeons().build_stamp_plan_with(&name, root.assets(), root.gameplay(), geometry, anchor,
            dungeon_seed, threat, dungeon_id, true, |position| {
                let x = geometry.xwrap_i32(position.x);
                let tile = tiles.tile(x, position.y).unwrap_or_else(empty_tile);
                Ok(DungeonBaseTile {
                    foreground_solid: matches!(tile.collision, 0 | 3 | 4 | 5),
                    background_solid: tile.background_material != EMPTY_MATERIAL_ID,
                    liquid: tiles.liquid(x, position.y).is_some(),
                    dungeon_id: tile.dungeon_id,
                })
            })?;
        let plan: DungeonStampPlan = match attempt {
            DungeonStampAttempt::Placed(plan) => plan,
            DungeonStampAttempt::Rejected(rejection) => {
                if index == 0 { bail!("primary dungeon '{name}' could not be placed: {} {}", rejection.code, rejection.reason); }
                tracing::info!(dungeon = %name, code = %rejection.code, "universe flag dungeon placement rejected");
                continue;
            }
        };
        if index == 0 {
            if let Some(raw) = root.worldgen().dungeons().raw(&name) {
                let meta = raw.get("metadata").unwrap_or(&JsonValue::Null);
                if meta.get("protected").and_then(JsonValue::as_bool).unwrap_or(false) { metadata.protected_dungeon_ids.insert(dungeon_id); }
                if let Some(g) = meta.get("gravity").and_then(JsonValue::as_f64) { metadata.dungeon_gravity.insert(dungeon_id, g as f32); }
                if let Some(b) = meta.get("breathable").and_then(JsonValue::as_bool) { metadata.dungeon_breathable.insert(dungeon_id, b); }
            }
        }
        for (position, stamp) in &plan.tiles {
            if !(0..size[1] as i32).contains(&position.y) { continue; }
            let x = geometry.xwrap_i32(position.x);
            let mut tile = tiles.tile(x, position.y).context("dungeon tile outside the generation array")?;
            let mut liquid = tiles.liquid(x, position.y);
            apply_raw_stamp(&mut tile, &mut liquid, stamp);
            *tiles.tile_mut(x, position.y).context("dungeon tile became unavailable")? = tile;
            tiles.set_liquid(x, position.y, liquid)?;
            stamped.insert(TilePos::new(x, position.y));
        }
        if plan.player_start.is_some() { player_start = plan.player_start; }
        // Vanilla logs each placed part at debug level (DungeonGenerator::buildDungeon).
        tracing::info!(dungeon = %name, seed = dungeon_seed, parts = ?plan.stats.parts, "placed floating dungeon parts");
        deferred.extend(plan.deferred_entities);
        stats.push(plan.stats);
    }
    // DungeonGenerator Phase::Object through ObjectDatabase placement.
    let mut generated_objects = Vec::new();
    let mut remaining = Vec::new();
    let mut occupied_objects = crate::worldgen::planet::OccupiedObjectSpaces::default();
    let mut occupied_plants = crate::worldgen::planet::PlantSpaces::default();
    let no_protection = BTreeSet::new();
    let mut biome_trees = Vec::new();
    let mut biome_items = Vec::new();
    for descriptor in deferred {
        if !descriptor.family.eq_ignore_ascii_case("object") {
            match descriptor.family.to_ascii_lowercase().as_str() {
                "biometree" => biome_trees.push(descriptor),
                "biomeitems" => biome_items.push(descriptor),
                _ => remaining.push(descriptor),
            }
            continue;
        }
        let position = TilePos::new(descriptor.position[0].round() as i32, descriptor.position[1].round() as i32);
        let direction = u8::from(descriptor.direction.as_deref().is_some_and(|d| d.eq_ignore_ascii_case("right")));
        let parameters = if descriptor.parameters.is_null() { json!({}) } else { descriptor.parameters.clone() };
        match placement.place_generated_object_with_direction(root, &tiles, position, placement.seed_for(position.x, position.y),
            &descriptor.name, parameters, &format!("dungeon-object:{}", descriptor.source_part), direction,
            &no_protection, &occupied_plants, &mut occupied_objects) {
            Ok(Some(object)) => generated_objects.push(object),
            Ok(None) => tracing::warn!(object = %descriptor.name, x = position.x, y = position.y, "floating dungeon Object had no valid orientation"),
            Err(error) => tracing::warn!(object = %descriptor.name, error = %format!("{error:#}"), "floating dungeon Object could not be materialized"),
        }
    }

    // DungeonGenerator Phase::BiomeTrees / Phase::BiomeItems against the
    // single biome of buildFloatingDungeonLayout (blockBiomeIndex 1).
    let plant_distributions = biome.as_ref().map(|biome| biome_distribution_manifests(biome_index, biome)).unwrap_or_default();
    let mut generated_plants = Vec::new();
    if !(biome_trees.is_empty() && biome_items.is_empty()) {
        let compiled = plant_distributions.iter().enumerate()
            .map(|(index, d)| BiomeItemDistribution::compile(root.assets(), root.entities().plants(), &d.config, d.seed, d.hue_shift, index))
            .collect::<Result<Vec<_>>>()?;
        placement.place_dungeon_biome_brushes(root, &mut tiles, &compiled, &plant_distributions, biome_trees, biome_items,
            &mut occupied_plants, &mut occupied_objects, &mut generated_plants, &mut generated_objects)?;
    }

    // WorldGenerator::prepareSectorBiomeBlocks: replaceBiomeBlocks and
    // placeBiomeGrass over every dungeon tile (the rest is empty), then the
    // collision kind of the final foreground material. Vanilla runs it in the
    // Finalize generation level, after the dungeon writer placed Objects and
    // Plants: Plant spaces cleared above a block make it a grassy floor, and
    // Plant roots copied onto biome placeholder blocks are resolved here.
    for position in &stamped {
        let mut tile = tiles.tile(position.x, position.y).context("stamped tile")?;
        replace_biome_blocks(&mut tile, biome.as_ref().map(|biome| biome.blocks()));
        if let Some(biome) = biome.as_deref() {
            let above = tiles.tile(position.x, position.y + 1).unwrap_or_default();
            let below = tiles.tile(position.x, position.y - 1).unwrap_or_default();
            crate::worldgen::planet::place_biome_grass(&mut tile, above, below, biome, root.gameplay(), seed, position.x, position.y);
        }
        tile.collision = root.gameplay().material(tile.foreground_material)
            .map(|m| collision_byte(m.collision_kind))
            .with_context(|| format!("dungeon produced unknown material {}", tile.foreground_material))?;
        let blocks_liquid = matches!(tile.collision, 0 | 3 | 4 | 5);
        *tiles.tile_mut(position.x, position.y).context("stamped tile")? = tile;
        if blocks_liquid { tiles.set_liquid(position.x, position.y, None)?; }
    }

    // Without a dungeon playerStart, Vanilla's WorldServer::findPlayerStart falls
    // back to WorldTemplate::findSensiblePlayerStart, which is empty for floating
    // dungeon layouts (no start search regions), so it uses
    // (0, WorldTemplate::surfaceLevel()) = (0, height / 2).
    let spawn = player_start.map(|p| [p.x, p.y]).unwrap_or([0.0, size[1] as f32 / 2.0]);
    metadata.spawn = Vec2::new(spawn[0], spawn[1]);
    let terrain_hash = format!("{:016x}", hash_generation_tiles(&tiles));
    let sector_count = tiles.sectors.len();
    crate::worldgen::parallel::try_for_each(tiles.sectors.iter_mut().collect(), |sector| {
        sector.clear_dirty();
        save_sector(sector)
    })?;
    let mut stage_hashes = BTreeMap::new();
    stage_hashes.insert("Finalize".to_owned(), terrain_hash.clone());
    let manifest = WorldGenerationManifest {
        format_version: 1,
        generator_contract: FLOATING_GENERATOR_CONTRACT.to_owned(),
        world_id: world_key.to_owned(),
        display_name: dungeon_world.to_owned(),
        system_name: String::new(),
        coordinate: [0, 0, 0, 0],
        asset_digest: root.asset_digest_hex(),
        terrestrial_type: String::new(),
        planet_size: String::new(),
        world_size: size,
        primary_biome: biome_name.clone().unwrap_or_else(|| dungeon_world.to_owned()),
        threat_level: threat,
        gravity,
        day_length: 1000.0,
        hue_shift: 0.0,
        surface_liquid: 0,
        spawn,
        seeds: SeedManifest::from_root(seed, &[]),
        layers: Vec::new(),
        selected_dungeons: vec![primary],
        dungeon_reservations: Vec::new(),
        dungeon_stamp_stats: stats,
        dungeon_deferred_entities: remaining,
        plant_distributions,
        generated_plants,
        generated_objects,
        generated_creatures: Vec::new(),
        farmable_crop_inspection: None,
        stage_hashes,
        terrain_hash,
        client_world_parameters: parameters,
        celestial_parameters: JsonValue::Null,
        sky_parameters: overrides.sky_parameters.clone(),
        region_data,
        central_structure: JsonValue::Null,
        terraform_edits: Vec::new(),
    };
    manifest.validate()?;
    Ok(GeneratedPlanet { metadata, sector_count, manifest })
}

/// Result of `WorldServer::placeDungeon` planning against a live World.
pub struct PlacedDungeon {
    /// TileEntities each part removes before anything is written.
    pub clear_operations: Vec<crate::worldgen::DungeonClearOperation>,
    /// Final tile and liquid at every dungeon-written position.
    pub tiles: Vec<(TilePos, DenseTile, Option<LiquidState>)>,
    /// Object brushes: (name, parameters, tile position, direction 0/1).
    pub objects: Vec<(String, JsonValue, [i32; 2], u8)>,
    /// Remaining deferred brushes (npc, monster, stagehand, ...).
    pub actors: Vec<DungeonDeferredEntity>,
    /// `biometree` / `biomeitems` brush positions (after Objects, in order).
    pub biome_trees: Vec<[i32; 2]>,
    pub biome_items: Vec<[i32; 2]>,
    pub protected: bool,
    pub gravity: Option<f32>,
    pub breathable: Option<bool>,
}

/// `WorldTemplate::seedFor(x, y)`.
pub fn block_seed(world_seed: u64, world_width: u32, x: i32, y: i32) -> u64 {
    FloatingPlacement { world_size: [world_width, 1], seed: world_seed, threat: 0.0 }.seed_for(x, y)
}

/// `WorldServer::placeDungeon`: DungeonGenerator over the live tiles, then
/// replaceBiomeBlocks on the written tiles. `read` returns the current tile
/// and liquid of a (wrapped) position. None when the dungeon was rejected.
#[allow(clippy::too_many_arguments)]
pub fn plan_runtime_dungeon(
    root: &RustRoot,
    geometry: WorldGeometry,
    name: &str,
    position: TilePos,
    seed: u64,
    threat: f32,
    dungeon_id: u16,
    force: bool,
    biomes: &RuntimeBiomes,
    micro_bounds: Option<[i32; 4]>,
    mut read: impl FnMut(TilePos) -> Result<(DenseTile, Option<LiquidState>)>,
) -> Result<Option<PlacedDungeon>> {
    let mut base = |p: TilePos| -> Result<DungeonBaseTile> {
        if !(0..geometry.height() as i32).contains(&p.y) {
            return Ok(DungeonBaseTile { foreground_solid: false, background_solid: false, liquid: false, dungeon_id: crate::game::DungeonId::NONE.0 });
        }
        let (tile, liquid) = read(TilePos::new(geometry.xwrap_i32(p.x), p.y))?;
        Ok(DungeonBaseTile {
            foreground_solid: matches!(tile.collision, 0 | 3 | 4 | 5),
            background_solid: tile.background_material != EMPTY_MATERIAL_ID,
            liquid: liquid.is_some(),
            dungeon_id: tile.dungeon_id,
        })
    };
    // `micro_bounds`: WorldGenerator::generateMicroDungeons runs the
    // MicroDungeonFactory inside the padded sector bounds.
    let attempt = match micro_bounds {
        Some(bounds) => root.worldgen().dungeons().build_micro_stamp_plan(&crate::worldgen::microdungeon::MicroDungeonFactory::default(),
            name, root.assets(), root.gameplay(), geometry, bounds, position, seed, threat, dungeon_id, force, &mut base)?,
        None => root.worldgen().dungeons().build_stamp_plan_with(name, root.assets(), root.gameplay(), geometry, position,
            seed, threat, dungeon_id, force, &mut base)?,
    };
    drop(base);
    let plan = match attempt {
        DungeonStampAttempt::Placed(plan) => plan,
        DungeonStampAttempt::Rejected(rejection) => {
            if micro_bounds.is_some() {
                tracing::trace!(dungeon = name, code = %rejection.code, "queued microdungeon rejected");
            } else {
                tracing::info!(dungeon = name, code = %rejection.code, reason = %rejection.reason, "placeDungeon rejected");
            }
            return Ok(None);
        }
    };
    let mut tiles = Vec::with_capacity(plan.tiles.len());
    for (p, stamp) in &plan.tiles {
        if !(0..geometry.height() as i32).contains(&p.y) { continue; }
        let at = TilePos::new(geometry.xwrap_i32(p.x), p.y);
        let (mut tile, mut liquid) = read(at)?;
        apply_raw_stamp(&mut tile, &mut liquid, stamp);
        // replaceBiomeBlocks resolves through the tile's own blockBiomeIndex.
        let block_biome = tile.block_biome;
        replace_biome_blocks(&mut tile, biomes.blocks(block_biome));
        tile.collision = root.gameplay().material(tile.foreground_material)
            .map(|m| collision_byte(m.collision_kind))
            .with_context(|| format!("dungeon produced unknown material {}", tile.foreground_material))?;
        if matches!(tile.collision, 0 | 3 | 4 | 5) { liquid = None; }
        tiles.push((at, tile, liquid));
    }
    let mut objects = Vec::new();
    let mut actors = Vec::new();
    let mut biome_trees = Vec::new();
    let mut biome_items = Vec::new();
    for d in plan.deferred_entities {
        if d.family.eq_ignore_ascii_case("object") {
            let direction = u8::from(d.direction.as_deref().is_some_and(|v| v.eq_ignore_ascii_case("right")));
            let parameters = if d.parameters.is_null() { json!({}) } else { d.parameters.clone() };
            objects.push((d.name.clone(), parameters, [d.position[0].round() as i32, d.position[1].round() as i32], direction));
        } else {
            let at = [d.position[0].round() as i32, d.position[1].round() as i32];
            match d.family.to_ascii_lowercase().as_str() {
                "biometree" => biome_trees.push(at),
                "biomeitems" => biome_items.push(at),
                _ => actors.push(d),
            }
        }
    }
    let meta = root.worldgen().dungeons().raw(name).and_then(|raw| raw.get("metadata").cloned()).unwrap_or(JsonValue::Null);
    Ok(Some(PlacedDungeon {
        clear_operations: plan.clear_operations,
        tiles,
        objects,
        actors,
        biome_trees,
        biome_items,
        protected: meta.get("protected").and_then(JsonValue::as_bool).unwrap_or(false),
        gravity: meta.get("gravity").and_then(JsonValue::as_f64).map(|g| g as f32),
        breathable: meta.get("breathable").and_then(JsonValue::as_bool),
    }))
}

#[cfg(test)]
mod biome_block_tests {
    use super::*;

    /// WorldGenerator::replaceBiomeBlocks: only replaced biome materials get
    /// their hue rewritten, through the tile's own (1-based) block biome.
    #[test]
    fn biome_blocks_resolve_per_tile_and_keep_foreign_hues() {
        let manifest_biomes = RuntimeBiomes { blocks: vec![(10, vec![], 3), (20, vec![21, 22], 7)] };
        assert!(manifest_biomes.blocks(0).is_none() && manifest_biomes.blocks(3).is_none());
        let mut tile = DenseTile { foreground_material: BIOME_MATERIAL_ID, background_material: 55, foreground_hue: 1, background_hue: 9, ..empty_tile() };
        replace_biome_blocks(&mut tile, manifest_biomes.blocks(2));
        assert_eq!((tile.foreground_material, tile.foreground_hue), (20, 7));
        // An ordinary dungeon material keeps the hue its brush set.
        assert_eq!((tile.background_material, tile.background_hue), (55, 9));
        let mut tile = DenseTile { foreground_material: BIOME1_MATERIAL_ID + 3, background_material: BIOME1_MATERIAL_ID, ..empty_tile() };
        replace_biome_blocks(&mut tile, manifest_biomes.blocks(2));
        assert_eq!((tile.foreground_material, tile.foreground_hue), (22, 0));
        replace_biome_blocks(&mut tile, manifest_biomes.blocks(1));
        assert_eq!(tile.background_material, 21);
        let mut tile = DenseTile { background_material: BIOME1_MATERIAL_ID, ..empty_tile() };
        replace_biome_blocks(&mut tile, manifest_biomes.blocks(1));
        assert_eq!((tile.background_material, tile.background_hue), (10, 3));
    }
}
