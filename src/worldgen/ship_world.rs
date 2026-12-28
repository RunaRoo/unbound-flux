//! Client ship worlds (Vanilla `UniverseServer::shipWorldPromise` creation
//! branch, `WorldStructure`, `WorldServer::setCentralStructure`).
//!
//! A new ship World is an empty 2048x2048 World without WorldParameters
//! (`WorldServer(Vec2U(2048, 2048), ...)`); the species' first ship structure
//! from `/universe_server.config:speciesShips` is anchored at the World
//! centre: foreground/background blocks, then the structure Objects through
//! ObjectDatabase placement, and the player start at the first `playerSpawn`
//! flagged block + (0, 1).

use super::*;
use super::floating::{empty_tile, FloatingPlacement};
use crate::worldgen::dungeon_stamp::{decode_png, starbound_png_row};

pub const SHIP_GENERATOR_CONTRACT: &str = "lunatic-client-ship-v1";
/// `WorldServer(Vec2U(2048, 2048), File::ephemeralFile())`.
pub const SHIP_WORLD_SIZE: [u32; 2] = [2048, 2048];

#[derive(Debug, Clone, PartialEq)]
pub struct StructureBlock {
    pub position: [i32; 2],
    pub material_id: u16,
    pub residual: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructureObject {
    pub position: [i32; 2],
    pub name: String,
    /// 0 = left, 1 = right.
    pub direction: u8,
    pub parameters: JsonValue,
    pub residual: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructureOverlay {
    pub min: [f32; 2],
    pub image: String,
    pub fullbright: bool,
}

/// Vanilla `WorldStructure`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorldStructure {
    /// RectI as [xMin, yMin, xMax, yMax]; None = RectI::null().
    pub region: Option<[i32; 4]>,
    pub anchor_position: [i32; 2],
    pub config: JsonValue,
    pub background_overlays: Vec<StructureOverlay>,
    pub foreground_overlays: Vec<StructureOverlay>,
    pub background_blocks: Vec<StructureBlock>,
    pub foreground_blocks: Vec<StructureBlock>,
    pub objects: Vec<StructureObject>,
    pub flagged_blocks: BTreeMap<String, Vec<[i32; 2]>>,
}

/// `AssetPath::relativeTo`.
fn relative_to(config_path: &str, path: &str) -> String {
    if path.starts_with('/') { return path.to_owned(); }
    let base = config_path.split(':').next().unwrap_or(config_path);
    match base.rfind('/') {
        Some(index) => format!("{}{}", &base[..=index], path),
        None => format!("/{path}"),
    }
}

/// `jsonToColor(...).toRgba()`.
fn color_key(value: &JsonValue) -> Result<[u8; 4]> {
    let array = value.as_array().context("blockKey value must be a color array")?;
    if array.len() != 3 && array.len() != 4 { bail!("Json not an array of size 3 or 4 in jsonToColor"); }
    let channel = |i: usize| -> Result<u8> {
        let v = array[i].as_i64().context("color channel must be an integer")?;
        Ok(v.clamp(0, 255) as u8)
    };
    Ok([channel(0)?, channel(1)?, channel(2)?, if array.len() == 4 { channel(3)? } else { 255 }])
}

fn combine(region: &mut Option<[i32; 4]>, rect: [i32; 4]) {
    *region = Some(match *region {
        None => rect,
        Some(r) => [r[0].min(rect[0]), r[1].min(rect[1]), r[2].max(rect[2]), r[3].max(rect[3])],
    });
}

struct BlockKey {
    anchor: bool,
    foreground_block: bool,
    foreground_mat: u16,
    foreground_residual: bool,
    background_block: bool,
    background_mat: u16,
    background_residual: bool,
    object: String,
    object_direction: u8,
    object_parameters: JsonValue,
    object_residual: bool,
    flags: Vec<String>,
}

impl WorldStructure {
    /// `WorldStructure(String const& configPath)`.
    pub fn load(root: &RustRoot, config_path: &str) -> Result<Self> {
        let assets = root.assets();
        let settings = assets.read_json(config_path).with_context(|| format!("read ship structure {config_path}"))?;
        let mut structure = WorldStructure {
            config: settings.get("config").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({})),
            ..Default::default()
        };
        for (key, target) in [("backgroundOverlays", 0), ("foregroundOverlays", 1)] {
            for overlay in settings.get(key).and_then(JsonValue::as_array).into_iter().flatten() {
                let position = overlay.get("position").and_then(JsonValue::as_array).context("overlay position")?;
                let min = [position.first().and_then(JsonValue::as_f64).unwrap_or(0.0) as f32,
                    position.get(1).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32];
                let image = relative_to(config_path, overlay.get("image").and_then(JsonValue::as_str).context("overlay image")?);
                let size = crate::assets::image_metadata::image_size(assets, &image)
                    .with_context(|| format!("ship overlay image size {image}"))?;
                let width = (size[0] as f32 / 8.0).ceil() as i32;
                let height = (size[1] as f32 / 8.0).ceil() as i32;
                let x = min[0].floor() as i32;
                let y = min[1].floor() as i32;
                combine(&mut structure.region, [x, y, x + width, y + height]);
                let overlay = StructureOverlay { min, image, fullbright: overlay.get("fullbright").and_then(JsonValue::as_bool).unwrap_or(false) };
                if target == 0 { structure.background_overlays.push(overlay) } else { structure.foreground_overlays.push(overlay) }
            }
        }

        let block_position = settings.get("blocksPosition").and_then(JsonValue::as_array)
            .map(|p| [p.first().and_then(JsonValue::as_i64).unwrap_or(0) as i32, p.get(1).and_then(JsonValue::as_i64).unwrap_or(0) as i32])
            .unwrap_or([0, 0]);
        // assets->fetchJson(blockKey, configPath): inline array or a path.
        let block_key_json = match settings.get("blockKey") {
            Some(JsonValue::String(path)) => (*assets.read_json(&relative_to(config_path, path))?).clone(),
            Some(value) => value.clone(),
            None => json!([]),
        };
        let gameplay = root.gameplay();
        let material = |name: &str| -> Result<u16> {
            if name.is_empty() { return Ok(crate::root::gameplay::STRUCTURE_MATERIAL_ID); }
            gameplay.material_id(name).with_context(|| format!("unknown ship material '{name}'"))
        };
        let mut keys: BTreeMap<[u8; 4], BlockKey> = BTreeMap::new();
        for key in block_key_json.as_array().into_iter().flatten() {
            let b = |k: &str| key.get(k).and_then(JsonValue::as_bool).unwrap_or(false);
            let s = |k: &str| key.get(k).and_then(JsonValue::as_str).unwrap_or("").to_owned();
            let direction = s("objectDirection");
            keys.insert(color_key(key.get("value").context("blockKey entry needs a value")?)?, BlockKey {
                anchor: b("anchor"),
                foreground_block: b("foregroundBlock"),
                foreground_mat: material(&s("foregroundMat"))?,
                foreground_residual: b("foregroundResidual"),
                background_block: b("backgroundBlock"),
                background_mat: material(&s("backgroundMat"))?,
                background_residual: b("backgroundResidual"),
                object: s("object"),
                object_direction: u8::from(direction.eq_ignore_ascii_case("right")),
                object_parameters: key.get("objectParameters").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({})),
                object_residual: b("objectResidual"),
                flags: key.get("flags").and_then(JsonValue::as_array).into_iter().flatten()
                    .filter_map(|f| f.as_str().map(str::to_owned)).collect(),
            });
        }

        if let Some(image_path) = settings.get("blockImage").and_then(JsonValue::as_str) {
            let image_path = relative_to(config_path, image_path);
            let image = decode_png(&assets.read(&image_path).with_context(|| format!("read ship block image {image_path}"))?)?;
            let mut anchor = None;
            for y in 0..image.height {
                for x in 0..image.width {
                    // Starbound images have y = 0 at the bottom row.
                    let pixel = image.pixel(x, starbound_png_row(image.height, y));
                    let pos = [block_position[0] + x as i32, block_position[1] + y as i32];
                    if let Some(key) = keys.get(&pixel) {
                        if key.anchor {
                            if let Some(first) = anchor {
                                bail!("Multiple anchor points defined in blockImage, first point is at {first:?}, second at {pos:?}");
                            }
                            anchor = Some(pos);
                        }
                        if key.foreground_block {
                            structure.foreground_blocks.push(StructureBlock { position: pos, material_id: key.foreground_mat, residual: key.foreground_residual });
                        }
                        if key.background_block {
                            structure.background_blocks.push(StructureBlock { position: pos, material_id: key.background_mat, residual: key.background_residual });
                        }
                        if !key.object.is_empty() {
                            structure.objects.push(StructureObject { position: pos, name: key.object.clone(),
                                direction: key.object_direction, parameters: key.object_parameters.clone(), residual: key.object_residual });
                        }
                        for flag in &key.flags {
                            structure.flagged_blocks.entry(flag.clone()).or_default().push(pos);
                        }
                    }
                    // RectI::combine(Vec2I): the point becomes part of the region.
                    combine(&mut structure.region, [pos[0], pos[1], pos[0], pos[1]]);
                }
            }
            structure.anchor_position = match (anchor, structure.region) {
                (Some(anchor), _) => anchor,
                // RectI::center() (integer division).
                (None, Some(r)) => [(r[0] + r[2]) / 2, (r[1] + r[3]) / 2],
                (None, None) => [0, 0],
            };
            // Objects are listed top to bottom; placed bottom to top.
            structure.objects.reverse();
        }
        Ok(structure)
    }

    pub fn translate(&mut self, d: [i32; 2]) {
        if let Some(r) = &mut self.region { *r = [r[0] + d[0], r[1] + d[1], r[2] + d[0], r[3] + d[1]]; }
        self.anchor_position = [self.anchor_position[0] + d[0], self.anchor_position[1] + d[1]];
        for o in self.background_overlays.iter_mut().chain(self.foreground_overlays.iter_mut()) {
            o.min = [o.min[0] + d[0] as f32, o.min[1] + d[1] as f32];
        }
        for b in self.background_blocks.iter_mut().chain(self.foreground_blocks.iter_mut()) {
            b.position = [b.position[0] + d[0], b.position[1] + d[1]];
        }
        for o in &mut self.objects { o.position = [o.position[0] + d[0], o.position[1] + d[1]]; }
        for positions in self.flagged_blocks.values_mut() {
            for p in positions { *p = [p[0] + d[0], p[1] + d[1]]; }
        }
    }

    pub fn set_anchor_position(&mut self, anchor: [i32; 2]) {
        self.translate([anchor[0] - self.anchor_position[0], anchor[1] - self.anchor_position[1]]);
    }

    pub fn config_value(&self, name: &str) -> JsonValue {
        self.config.get(name).cloned().unwrap_or(JsonValue::Null)
    }

    /// `WorldStructure::store()` (also the CentralStructureUpdate body).
    pub fn store(&self) -> JsonValue {
        let overlay = |o: &StructureOverlay| json!({"min": o.min, "image": o.image, "fullbright": o.fullbright});
        let block = |b: &StructureBlock| json!({"position": b.position, "materialId": b.material_id, "residual": b.residual});
        // jsonFromRectI of RectI::null() is [max, max, min, min].
        let region = self.region.unwrap_or([i32::MAX, i32::MAX, i32::MIN, i32::MIN]);
        json!({
            "region": region,
            "anchorPosition": self.anchor_position,
            "config": self.config,
            "backgroundOverlays": self.background_overlays.iter().map(overlay).collect::<Vec<_>>(),
            "foregroundOverlays": self.foreground_overlays.iter().map(overlay).collect::<Vec<_>>(),
            "backgroundBlocks": self.background_blocks.iter().map(block).collect::<Vec<_>>(),
            "foregroundBlocks": self.foreground_blocks.iter().map(block).collect::<Vec<_>>(),
            "objects": self.objects.iter().map(|o| json!({
                "position": o.position, "name": o.name,
                "direction": if o.direction == 1 { "right" } else { "left" },
                "parameters": o.parameters, "residual": o.residual,
            })).collect::<Vec<_>>(),
            "flaggedBlocks": self.flagged_blocks.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<serde_json::Map<_, _>>(),
        })
    }
}

impl WorldStructure {
    /// `WorldStructure(Json const& store)`: the inverse of `store()`.
    pub fn from_store(store: &JsonValue) -> Result<Self> {
        if store.is_null() { return Ok(Self::default()); }
        let pos = |v: &JsonValue| -> Result<[i32; 2]> {
            let a = v.as_array().filter(|a| a.len() == 2).context("structure position must be [x, y]")?;
            Ok([a[0].as_i64().context("x")? as i32, a[1].as_i64().context("y")? as i32])
        };
        let list = |key: &str| store.get(key).and_then(JsonValue::as_array).cloned().unwrap_or_default();
        let region = match store.get("region").and_then(JsonValue::as_array) {
            Some(r) if r.len() == 4 => {
                let r: Vec<i64> = r.iter().map(|v| v.as_i64().unwrap_or(0)).collect();
                let r = [r[0] as i32, r[1] as i32, r[2] as i32, r[3] as i32];
                (r[0] <= r[2] && r[1] <= r[3]).then_some(r)
            }
            _ => None,
        };
        let overlays = |key: &str| -> Result<Vec<StructureOverlay>> {
            list(key).iter().map(|o| {
                let min = o.get("min").and_then(JsonValue::as_array).filter(|a| a.len() == 2).context("overlay min")?;
                Ok(StructureOverlay {
                    min: [min[0].as_f64().unwrap_or(0.0) as f32, min[1].as_f64().unwrap_or(0.0) as f32],
                    image: o.get("image").and_then(JsonValue::as_str).unwrap_or_default().to_owned(),
                    fullbright: o.get("fullbright").and_then(JsonValue::as_bool).unwrap_or(false),
                })
            }).collect()
        };
        let blocks = |key: &str| -> Result<Vec<StructureBlock>> {
            list(key).iter().map(|b| Ok(StructureBlock {
                position: pos(b.get("position").context("block position")?)?,
                material_id: b.get("materialId").and_then(JsonValue::as_u64).context("block materialId")? as u16,
                residual: b.get("residual").and_then(JsonValue::as_bool).unwrap_or(false),
            })).collect()
        };
        let objects = list("objects").iter().map(|o| Ok(StructureObject {
            position: pos(o.get("position").context("object position")?)?,
            name: o.get("name").and_then(JsonValue::as_str).context("object name")?.to_owned(),
            direction: u8::from(o.get("direction").and_then(JsonValue::as_str) == Some("right")),
            parameters: o.get("parameters").cloned().unwrap_or_else(|| json!({})),
            residual: o.get("residual").and_then(JsonValue::as_bool).unwrap_or(false),
        })).collect::<Result<Vec<_>>>()?;
        let mut flagged_blocks = BTreeMap::new();
        if let Some(map) = store.get("flaggedBlocks").and_then(JsonValue::as_object) {
            for (flag, positions) in map {
                let positions = positions.as_array().map(|a| a.iter().map(pos).collect::<Result<Vec<_>>>()).transpose()?.unwrap_or_default();
                flagged_blocks.insert(flag.clone(), positions);
            }
        }
        Ok(Self {
            region,
            anchor_position: store.get("anchorPosition").map(pos).transpose()?.unwrap_or([0, 0]),
            config: store.get("config").cloned().unwrap_or_else(|| json!({})),
            background_overlays: overlays("backgroundOverlays")?,
            foreground_overlays: overlays("foregroundOverlays")?,
            background_blocks: blocks("backgroundBlocks")?,
            foreground_blocks: blocks("foregroundBlocks")?,
            objects,
            flagged_blocks,
        })
    }
}

/// `speciesShips.<species>` (one structure path per ship level).
pub fn species_ship_structures(root: &RustRoot, species: &str) -> Result<Vec<String>> {
    let config = root.assets().read_json("/universe_server.config")?;
    let list = config.get("speciesShips").and_then(|s| s.get(species)).and_then(JsonValue::as_array)
        .with_context(|| format!("no speciesShips entry for species '{species}'"))?;
    Ok(list.iter().filter_map(JsonValue::as_str).map(str::to_owned).collect())
}

/// The empty `WorldStructure().store()` Vanilla sends to Worlds without one.
pub fn empty_structure_store() -> JsonValue { WorldStructure::default().store() }

/// `SkyParameters()` default `toJson()`; the Sky itself is set to Orbital.
pub fn default_sky_parameters() -> JsonValue {
    json!({
        "seed": 0,
        "dayLength": null,
        "planet": null,
        "satellites": [],
        "horizonImages": [],
        "horizonClouds": false,
        "skyType": "barren",
        "skyColoring": null,
        "ambientLightLevel": [0, 0, 0],
        "spaceLevel": null,
        "surfaceLevel": null,
    })
}

/// First structure of `/universe_server.config:speciesShips.<species>`.
pub fn species_ship_structure(root: &RustRoot, species: &str) -> Result<String> {
    let config = root.assets().read_json("/universe_server.config")?;
    config.get("speciesShips").and_then(|s| s.get(species)).and_then(JsonValue::as_array)
        .and_then(|list| list.first()).and_then(JsonValue::as_str).map(str::to_owned)
        .with_context(|| format!("no speciesShips entry for species '{species}'"))
}

/// Generated ship World plus the anchored structure (for upgrades).
pub struct GeneratedShip {
    pub planet: GeneratedPlanet,
    pub structure: WorldStructure,
}

/// New ship World from `structure_path` (`shipWorldPromise` creation +
/// `setCentralStructure`).
pub fn generate_ship_world<F>(root: &Arc<RustRoot>, world_key: &str, structure_path: &str, save_sector: F) -> Result<GeneratedShip>
where
    F: Fn(&CompactSector) -> Result<()> + Sync,
{
    let size = SHIP_WORLD_SIZE;
    let geometry = WorldGeometry::new(size[0], size[1]);
    let mut structure = WorldStructure::load(root, structure_path)?;
    structure.set_anchor_position([size[0] as i32 / 2, size[1] as i32 / 2]);
    let spawn_block = structure.flagged_blocks.get("playerSpawn").and_then(|v| v.first()).copied()
        .with_context(|| format!("ship structure {structure_path} has no playerSpawn block"))?;
    let player_start = [spawn_block[0] as f32, spawn_block[1] as f32 + 1.0];

    let mut tiles = GenerationTileArray::new(size[0] as i32, size[1] as i32);
    for sector in &mut tiles.sectors {
        for tile in sector.tiles.iter_mut() { *tile = empty_tile(); }
    }
    let gameplay = root.gameplay();
    for block in &structure.foreground_blocks {
        let x = geometry.xwrap_i32(block.position[0]);
        let Some(tile) = tiles.tile_mut(x, block.position[1]) else { continue };
        if tile.foreground_material == EMPTY_MATERIAL_ID {
            tile.foreground_material = block.material_id;
            tile.collision = gameplay.material(block.material_id).map(|m| collision_byte(m.collision_kind))
                .with_context(|| format!("ship structure uses unknown material {}", block.material_id))?;
        }
    }
    for block in &structure.background_blocks {
        let x = geometry.xwrap_i32(block.position[0]);
        let Some(tile) = tiles.tile_mut(x, block.position[1]) else { continue };
        if tile.background_material == EMPTY_MATERIAL_ID { tile.background_material = block.material_id; }
    }

    // objectDatabase->createForPlacement for each structure Object.
    let placement = FloatingPlacement { world_size: size, seed: 0, threat: 0.0 };
    let mut generated_objects = Vec::new();
    let mut occupied_objects = crate::worldgen::planet::OccupiedObjectSpaces::default();
    let occupied_plants = crate::worldgen::planet::PlantSpaces::default();
    let no_protection = BTreeSet::new();
    for object in &structure.objects {
        let position = TilePos::new(geometry.xwrap_i32(object.position[0]), object.position[1]);
        match placement.place_generated_object_with_direction(root, &tiles, position, placement.seed_for(position.x, position.y),
            &object.name, object.parameters.clone(), "ship-structure", object.direction,
            &no_protection, &occupied_plants, &mut occupied_objects) {
            Ok(Some(descriptor)) => generated_objects.push(descriptor),
            Ok(None) => tracing::warn!(object = %object.name, x = position.x, y = position.y, "ship structure Object has no valid placement"),
            Err(error) => tracing::warn!(object = %object.name, error = %format!("{error:#}"), "ship structure Object could not be created"),
        }
    }

    let mut metadata = RustWorldMetadata::new(world_key, geometry)?;
    metadata.topology = WorldTopology::Cyclic;
    metadata.respawn_in_world = false;
    metadata.spawn = Vec2::new(player_start[0], player_start[1]);
    let terrain_hash = format!("{:016x}", hash_generation_tiles(&tiles));
    let sector_count = tiles.sectors.len();
    crate::worldgen::parallel::try_for_each(tiles.sectors.iter_mut().collect(), |sector| {
        sector.clear_dirty();
        save_sector(sector)
    })?;
    let mut stage_hashes = BTreeMap::new();
    stage_hashes.insert("Finalize".to_owned(), terrain_hash.clone());
    let manifest = ship_generation_manifest(root, world_key, structure_path, player_start, generated_objects,
        stage_hashes, terrain_hash, structure.store())?;
    Ok(GeneratedShip { planet: GeneratedPlanet { metadata, sector_count, manifest }, structure })
}


/// The generation manifest of a ship World: no terrain layers, the ship sky
/// and the central structure (shipWorldPromise; an imported Vanilla ship
/// has no generated objects of its own).
#[allow(clippy::too_many_arguments)]
pub fn ship_generation_manifest(
    root: &Arc<RustRoot>,
    world_key: &str,
    display_name: &str,
    player_start: [f32; 2],
    generated_objects: Vec<GeneratedObjectDescriptor>,
    stage_hashes: BTreeMap<String, String>,
    terrain_hash: String,
    central_structure: JsonValue,
) -> Result<WorldGenerationManifest> {
    let size = SHIP_WORLD_SIZE;
    let gravity = root.assets().read_json("/world_template.config").ok()
        .and_then(|c| c.get("defaultGravity").and_then(JsonValue::as_f64)).unwrap_or(80.0) as f32;
    let manifest = WorldGenerationManifest {
        format_version: 1,
        generator_contract: SHIP_GENERATOR_CONTRACT.to_owned(),
        world_id: world_key.to_owned(),
        display_name: display_name.to_owned(),
        system_name: String::new(),
        coordinate: [0, 0, 0, 0],
        asset_digest: root.asset_digest_hex(),
        terrestrial_type: String::new(),
        planet_size: String::new(),
        world_size: size,
        primary_biome: "ship".to_owned(),
        threat_level: 0.0,
        gravity,
        day_length: 1000.0,
        hue_shift: 0.0,
        surface_liquid: 0,
        spawn: player_start,
        seeds: SeedManifest::from_root(0, &[]),
        layers: Vec::new(),
        selected_dungeons: Vec::new(),
        dungeon_reservations: Vec::new(),
        dungeon_stamp_stats: Vec::new(),
        dungeon_deferred_entities: Vec::new(),
        plant_distributions: Vec::new(),
        generated_plants: Vec::new(),
        generated_objects,
        generated_creatures: Vec::new(),
        farmable_crop_inspection: None,
        stage_hashes,
        terrain_hash,
        // WorldTemplate(Vec2U): no celestial/world parameters, no layout.
        client_world_parameters: JsonValue::Null,
        celestial_parameters: JsonValue::Null,
        sky_parameters: default_sky_parameters(),
        region_data: JsonValue::Null,
        central_structure,
        terraform_edits: Vec::new(),
    };
    manifest.validate()?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{AssetDatabase, AssetDatabaseOptions};

    fn root() -> Arc<RustRoot> {
        let path = std::path::PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let assets = Arc::new(AssetDatabase::discover(&[path], AssetDatabaseOptions::default()).unwrap());
        Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap())
    }

    /// Every species ship in `speciesShips` builds like
    /// shipWorldPromise + setCentralStructure.
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn every_species_ship_generates_with_spawn_objects_and_structure() {
        let root = root();
        let config = root.assets().read_json("/universe_server.config").unwrap();
        let species: Vec<String> = config["speciesShips"].as_object().unwrap().keys().cloned().collect();
        assert!(species.len() >= 7);
        for name in species {
            let path = species_ship_structure(&root, &name).unwrap();
            let key = "ClientShipWorld:00112233445566778899aabbccddeeff";
            let sectors = std::sync::atomic::AtomicUsize::new(0);
            let ship = generate_ship_world(&root, key, &path, |_| { sectors.fetch_add(1, std::sync::atomic::Ordering::Relaxed); Ok(()) })
                .unwrap_or_else(|e| panic!("{name} ship {path}: {e:#}"));
            let manifest = &ship.planet.manifest;
            assert_eq!(manifest.world_size, SHIP_WORLD_SIZE);
            assert!(manifest.client_world_parameters.is_null());
            assert_eq!(ship.structure.anchor_position, [1024, 1024], "{name}: anchored at the World centre");
            let spawn = ship.structure.flagged_blocks["playerSpawn"][0];
            assert_eq!(manifest.spawn, [spawn[0] as f32, spawn[1] as f32 + 1.0]);
            assert!(!ship.structure.foreground_blocks.is_empty() && !ship.structure.background_blocks.is_empty(), "{name}: blocks");
            assert!(!ship.structure.background_overlays.is_empty(), "{name}: hull image overlays");
            let placed: Vec<&str> = manifest.generated_objects.iter().map(|o| o.object_name.as_str()).collect();
            assert!(placed.iter().any(|o| o.contains("teleporter")), "{name}: teleporter placed, got {placed:?}");
            assert!(placed.iter().any(|o| o.contains("shiplocker")), "{name}: ship locker placed, got {placed:?}");
            assert_eq!(placed.len(), ship.structure.objects.len(), "{name}: every structure Object placed");
            let store = &manifest.central_structure;
            assert_eq!(store["anchorPosition"], json!([1024, 1024]));
            assert!(store["backgroundOverlays"][0]["image"].as_str().unwrap().starts_with("/ships/"));
            assert_eq!(sectors.into_inner(), ship.planet.sector_count);
            eprintln!("{name}: {} fg, {} bg, objects {placed:?}", ship.structure.foreground_blocks.len(), ship.structure.background_blocks.len());
        }
    }
}
