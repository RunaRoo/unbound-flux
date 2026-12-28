//! Terraforming on the live World: Vanilla `WorldServer::addBiomeRegion` /
//! `expandBiomeRegion` / `setLayerEnvironmentBiome` and
//! `WorldGenerator::reapplyBiome`, which turns the natural blocks of the
//! changed area into the new biome's while keeping what players built.

use super::*;
use crate::root::{CollisionKind, EMPTY_MATERIAL_ID, NO_MOD_ID};
use crate::root::gameplay::FIRST_META_MOD_ID;
use crate::worldgen::{BiomeItem, BiomeItemDistribution, TerraformEdit, TerraformLayout};
use crate::world::w2::sector::CompactSector;
use crate::game::WORLD_SECTOR_SIZE;

/// A tile whose biome changed and that now takes the new biome's items.
struct BiomeItemTile { position: TilePos }

impl RustWorldRuntime {
    /// Apply a layout edit, regenerate the area it covers, and store it with
    /// the World.
    pub(super) fn apply_terraform(&mut self, edit: TerraformEdit) -> Result<()> {
        let root = self.root.clone().context("terraforming requires assets")?;
        let key = self.persistent_storage_mut()?.metadata.world_key.clone();
        let mut manifest = self.persistent_storage_mut()?.repository.load_generation_manifest(&key)?
            .context("terraforming requires the World generation manifest")?;
        if self.terraform_layout.is_none() {
            match TerraformLayout::rebuild(&manifest, &root)? {
                Some(layout) => self.terraform_layout = Some(Box::new(layout)),
                None => {
                    tracing::error!(world = %key, "Cannot terraform a non-terrestrial world!");
                    return Ok(());
                }
            }
        }
        let layout = self.terraform_layout.as_mut().context("terraform layout")?;
        let width = layout.world_width();
        let edit = match edit {
            TerraformEdit::AddBiome { position, biome, sub_block_selector, width: w } =>
                TerraformEdit::AddBiome { position, biome, sub_block_selector, width: w.min(width) },
            TerraformEdit::ExpandBiome { position, width: w } => TerraformEdit::ExpandBiome { position, width: w.min(width) },
            other => other,
        };
        let regions = layout.preview(&edit);
        let regenerates = !matches!(edit, TerraformEdit::LayerEnvironment { .. });
        if regenerates && regions.is_empty() {
            let name = if matches!(edit, TerraformEdit::AddBiome { .. }) { "addBiomeRegion" } else { "expandBiomeRegion" };
            tracing::info!("Aborting {name} as it would have no result!");
            return Ok(());
        }
        layout.apply(&edit, &root)?;

        // Store the edit, the new layout and the item recipes of new biomes.
        manifest.region_data = layout.region_data().clone();
        let known = manifest.plant_distributions.iter().map(|d| d.biome_index).collect::<BTreeSet<_>>();
        for (index, biome) in layout.biomes() {
            if !known.contains(&index) {
                manifest.plant_distributions.extend(crate::worldgen::biome_distribution_manifests(index, biome));
            }
        }
        manifest.terraform_edits.push(edit.clone());
        self.persistent_storage_mut()?.repository.save_generation_manifest(&key, &manifest)?;
        self.refresh_template_info(&manifest);

        if regenerates {
            self.reapply_biome(&root, &manifest, &regions)?;
        } else {
            // Only setLayerEnvironmentBiome sends the layout to clients.
            self.enqueue_packets_to_all(vec![rust_world::world_layout_update(manifest.region_data.clone())?]);
        }
        Ok(())
    }

    /// WorldServer::setPlanetType: the World becomes `planet_type` with the
    /// weather, sky colours and air of `primary_biome`; players on it get the
    /// new WorldParameters at once.
    pub(super) fn set_planet_type(&mut self, planet_type: &str, primary_biome: &str) -> Result<()> {
        let root = self.root.clone().context("setPlanetType requires assets")?;
        let key = self.persistent_storage_mut()?.metadata.world_key.clone();
        let Some(mut manifest) = self.persistent_storage_mut()?.repository.load_generation_manifest(&key)? else { return Ok(()) };
        let parameters = &manifest.client_world_parameters;
        if parameters.get("type").and_then(serde_json::Value::as_str) != Some("TerrestrialWorldParameters") { return Ok(()); }
        if parameters.get("typeName").and_then(serde_json::Value::as_str) == Some(planet_type) { return Ok(()); }
        let seed = manifest.seeds.root;
        let threat = parameters.get("threatLevel").and_then(serde_json::Value::as_f64).map_or(manifest.threat_level, |v| v as f32);
        let biomes = root.worldgen().biomes();
        let weather = biomes.weather_pool(primary_biome, seed, threat, root.assets())?;
        let surface = manifest.layers.iter().find(|l| l.name == "surface").map_or(0, |l| l.base_height);
        let biome = biomes.resolve(primary_biome, seed, surface as f32, threat, root.gameplay(), root.worldgen().functions(), root.assets(), root.entities().plants())?;

        let parameters = &mut manifest.client_world_parameters;
        parameters["typeName"] = serde_json::json!(planet_type);
        parameters["primaryBiome"] = serde_json::json!(primary_biome);
        parameters["weatherPool"] = serde_json::to_value(&weather)?;
        parameters["skyColoring"] = (*biome.sky_coloring).clone();
        parameters["airless"] = serde_json::json!(biome.airless);
        parameters["environmentStatusEffects"] = serde_json::json!([]);
        parameters["terraformed"] = serde_json::json!(true);
        manifest.primary_biome = primary_biome.to_owned();
        // SkyParameters(old, newParameters): readVisitableParameters.
        if manifest.sky_parameters.is_object() {
            let sky = &mut manifest.sky_parameters;
            sky["skyType"] = serde_json::json!(if biome.airless { "atmosphereless" } else { "atmospheric" });
            sky["horizonClouds"] = serde_json::json!(!biome.airless);
            sky["skyColoring"] = (*biome.sky_coloring).clone();
        }
        self.persistent_storage_mut()?.repository.save_generation_manifest(&key, &manifest)?;

        self.native_parameters = manifest.client_world_parameters.clone();
        self.world_breathable = !biome.airless;
        self.world_environment_status_effects = Arc::from(Vec::new());
        self.weather = Some(crate::world::weather::WeatherAuthority::from_generation(&root, Some(&manifest), self.world_underground_level)?);
        self.refresh_template_info(&manifest);
        let store = crate::worldgen::celestial_master::net_store_visitable(&manifest.client_world_parameters)?;
        self.enqueue_packets_to_all(vec![rust_world::world_parameters_update(&store)]);
        Ok(())
    }

    /// The World template scripts see (layers for `inSurfaceLayer`, ...).
    fn refresh_template_info(&mut self, manifest: &crate::worldgen::WorldGenerationManifest) {
        let mut info = crate::gameplay_lua::types::WorldTemplateInfo::from_manifest(&manifest.client_world_parameters,
            manifest.layers.iter().find(|l| l.name == "surface").map(|l| l.base_height), &manifest.region_data);
        info.sky_light = self.template_info.sky_light.clone();
        self.template_info = Arc::new(info);
    }

    /// WorldStorage::triggerTerraformSector for every sector of `regions`,
    /// then WorldGenerator::reapplyBiome on each.
    fn reapply_biome(&mut self, root: &Arc<RustRoot>, manifest: &crate::worldgen::WorldGenerationManifest, regions: &[[i32; 4]]) -> Result<()> {
        let geometry = self.persistent_storage_mut()?.metadata.geometry;
        let (width, height) = (geometry.width() as i32, geometry.height() as i32);
        let size = WORLD_SECTOR_SIZE as i32;
        let mut sectors = BTreeSet::new();
        for &[x0, y0, x1, y1] in regions {
            let (y0, y1) = (y0.max(0), y1.min(height));
            if x1 <= x0 || y1 <= y0 { continue; }
            for sy in (y0 / size)..=((y1 - 1) / size) {
                for sx in x0.div_euclid(size)..=(x1 - 1).div_euclid(size) {
                    let sx = sx.rem_euclid((width + size - 1) / size);
                    sectors.insert(SectorPos::new(sx, sy));
                }
            }
        }
        let mut item_tiles = Vec::new();
        let mut changed = Vec::new();
        for sector in sectors {
            if self.reapply_biome_sector(root, sector, width, height, &mut item_tiles)? { changed.push(sector); }
        }
        self.send_terraformed_sectors(&changed, width)?;
        self.place_terraform_biome_items(root, manifest, &item_tiles, width, height)?;
        self.persist_destroyed_plants()?;
        Ok(())
    }

    /// Whole changed sectors go to the players whose view covers them
    /// (Vanilla: dirty sectors of each client's monitored region); others
    /// load the new tiles when they get there.
    fn send_terraformed_sectors(&mut self, sectors: &[SectorPos], width: i32) -> Result<()> {
        if sectors.is_empty() { return Ok(()); }
        let geometry = self.persistent_storage_mut()?.metadata.geometry;
        let size = WORLD_SECTOR_SIZE as i32;
        let windows = self.server_entities.client_interests()
            .filter_map(|interest| interest.window.map(|w| (interest.connection_id, w))).collect::<Vec<_>>();
        for (connection_id, [x0, y0, x1, y1]) in windows {
            let mut packets = Vec::new();
            for sector in sectors {
                let (sx, sy) = (sector.x * size, sector.y * size);
                let overlaps_y = sy < y1 && sy + size > y0;
                let overlaps_x = [-width, 0, width].iter().any(|shift| sx + shift < x1 && sx + shift + size > x0);
                if !(overlaps_x && overlaps_y) { continue; }
                let storage = self.persistent_storage_mut()?;
                let Some(data) = storage.cache.get(*sector) else { continue };
                packets.push(rust_world::tile_array_update(data, geometry)?);
            }
            if packets.is_empty() { continue; }
            let packets = crate::network::server::bundle_packet_groups(packets, 64);
            self.enqueue_entity_broadcast(EntityBroadcast { recipients: vec![connection_id], packets });
        }
        Ok(())
    }

    /// True when a tile of the sector changed.
    fn reapply_biome_sector(&mut self, root: &Arc<RustRoot>, sector: SectorPos, width: i32, height: i32, item_tiles: &mut Vec<BiomeItemTile>) -> Result<bool> {
        self.ensure_sector_loaded(sector)?;
        let gameplay = root.gameplay().clone();
        let seed = self.world_seed;
        let size = WORLD_SECTOR_SIZE as i32;
        let (x0, y0) = (sector.x * size, sector.y * size);
        let collision = |material: u16| -> u8 {
            let kind = gameplay.material(material).map(|m| m.collision_kind).unwrap_or(CollisionKind::None);
            match kind {
                CollisionKind::Null => 0, CollisionKind::None => 1, CollisionKind::Platform => 2,
                CollisionKind::Dynamic => 3, CollisionKind::Slippery => 4, CollisionKind::Block => 5,
            }
        };
        let supports_mod = |material: u16, mod_id: u16| mod_id == NO_MOD_ID
            || (gameplay.tile_mod(mod_id).is_some() && gameplay.material(material).map_or(false, |m| m.supports_mods));
        let is_real_mod = |mod_id: u16| mod_id < FIRST_META_MOD_ID;
        let mut any_changed = false;

        for x in x0..(x0 + size).min(width) {
            for y in y0..(y0 + size).min(height) {
                let position = TilePos::new(x, y);
                let (mut tile, _) = self.tile_and_liquid(position)?;
                let layout = self.terraform_layout.as_ref().context("terraform layout")?;
                let info = layout.block_biome_info(x, y);
                let mut changed = false;
                if info.block_biome != tile.block_biome {
                    let (Some(new_biome), old_biome) = (layout.biome(info.block_biome).cloned(), layout.biome(tile.block_biome).cloned()) else { continue };
                    self.remove_biome_entities_at(root, position)?;
                    let old_main = old_biome.as_ref().map(|b| b.main_block);
                    let is_old_block = |m: u16| old_main == Some(m) || old_biome.as_ref().map_or(false, |b| b.sub_blocks.contains(&m));
                    tile.block_biome = info.block_biome;
                    tile.environment_biome = info.environment_biome;
                    tile.flags |= 1;
                    if is_old_block(tile.foreground_material) {
                        tile.foreground_material = info.foreground;
                        tile.foreground_color = 0;
                        if tile.foreground_material == new_biome.main_block { tile.foreground_hue = new_biome.material_hue; }
                    }
                    if is_old_block(tile.background_material) {
                        tile.background_material = info.background;
                        tile.background_color = 0;
                        if tile.background_material == new_biome.main_block { tile.background_hue = new_biome.material_hue; }
                    }
                    if tile.foreground_material != EMPTY_MATERIAL_ID || tile.background_material != EMPTY_MATERIAL_ID {
                        let old_grass = |m: u16| old_biome.as_ref().map_or(false, |b| m == b.surface_grass_mod || m == b.surface_ceiling_grass_mod
                            || m == b.underground_grass_mod || m == b.underground_ceiling_grass_mod);
                        if old_grass(tile.foreground_mod) { tile.foreground_mod = NO_MOD_ID; tile.foreground_mod_hue = 0; }
                        if old_grass(tile.background_mod) { tile.background_mod = NO_MOD_ID; tile.background_mod_hue = 0; }
                        let foreground_layer = tile.foreground_material != EMPTY_MATERIAL_ID;
                        let layer_mod = if foreground_layer { tile.foreground_mod } else { tile.background_mod };
                        if layer_mod == NO_MOD_ID {
                            let above = self.tile_and_liquid(TilePos::new(x, y + 1)).map(|t| t.0).unwrap_or_default();
                            let below = self.tile_and_liquid(TilePos::new(x, y - 1)).map(|t| t.0).unwrap_or_default();
                            let is_floor = tile.foreground_material != EMPTY_MATERIAL_ID && above.foreground_material == EMPTY_MATERIAL_ID;
                            let is_ceiling = !is_floor && tile.foreground_material != EMPTY_MATERIAL_ID && below.foreground_material == EMPTY_MATERIAL_ID;
                            let (mod_floor, mod_ceiling) = if foreground_layer { (is_floor, is_ceiling) } else {
                                let floor = tile.background_material != EMPTY_MATERIAL_ID && above.background_material == EMPTY_MATERIAL_ID;
                                (floor, !floor && tile.background_material != EMPTY_MATERIAL_ID && below.background_material == EMPTY_MATERIAL_ID)
                            };
                            let underground = (is_floor && above.background_material != EMPTY_MATERIAL_ID)
                                || (is_ceiling && below.background_material != EMPTY_MATERIAL_ID);
                            let (grass, grass_density, ceiling, ceiling_density) = if underground {
                                (new_biome.underground_grass_mod, new_biome.underground_grass_density, new_biome.underground_ceiling_grass_mod, new_biome.underground_ceiling_grass_density)
                            } else {
                                (new_biome.surface_grass_mod, new_biome.surface_grass_density, new_biome.surface_ceiling_grass_mod, new_biome.surface_ceiling_grass_density)
                            };
                            let chance = || crate::worldgen::random::static_f32(&[
                                crate::worldgen::random::StaticPart::U64(seed),
                                crate::worldgen::random::StaticPart::I32(x),
                                crate::worldgen::random::StaticPart::I32(y),
                            ]);
                            let mut grass_mod = NO_MOD_ID;
                            if mod_floor {
                                if is_real_mod(grass) && chance() <= grass_density { grass_mod = grass; }
                            } else if mod_ceiling && is_real_mod(ceiling) && chance() <= ceiling_density {
                                grass_mod = ceiling;
                            }
                            if foreground_layer && supports_mod(tile.foreground_material, grass_mod) {
                                tile.foreground_mod = grass_mod;
                                tile.background_mod = NO_MOD_ID;
                            } else if !foreground_layer && supports_mod(tile.background_material, grass_mod) {
                                tile.foreground_mod = NO_MOD_ID;
                                tile.background_mod = grass_mod;
                            }
                        }
                    } else {
                        tile.foreground_mod = NO_MOD_ID;
                        tile.background_mod = NO_MOD_ID;
                    }
                    tile.collision = tile.collision.max(collision(tile.foreground_material));
                    changed = true;
                }
                if tile.flags & 1 != 0 && !info.biome_transition {
                    tile.flags &= !1;
                    changed = true;
                    // isSolidColliding: Block or Slippery.
                    if tile.collision < 4 { item_tiles.push(BiomeItemTile { position }); }
                }
                if changed {
                    let local = WorldGeometry::tile_offset_in_sector(position);
                    let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
                    self.set_tile(sector, index, tile)?;
                    any_changed = true;
                }
            }
        }
        Ok(any_changed)
    }

    /// Plants and biome-placed Objects anchored on `position` go with the
    /// old biome (Vanilla `removeEntity(id, false)`: no drops).
    fn remove_biome_entities_at(&mut self, root: &Arc<RustRoot>, position: TilePos) -> Result<()> {
        let plants = self.plant_by_space.get(&position).cloned().unwrap_or_default();
        for id in plants {
            if self.plants.get(&id).map_or(false, |p| p.tile_position == position) {
                self.destroy_plant(id)?;
            }
        }
        if let (Some(&object_id), Some(service)) = (self.object_by_space.get(&position), self.objects.clone()) {
            if let Some(state) = service.get(object_id).filter(|s| s.position == [position.x, position.y]) {
                let biome_placed = root.object_database().resolve_config(&state.object_name, state.parameters.clone())
                    .map(|r| r.config.get("biomePlaced").and_then(serde_json::Value::as_bool).unwrap_or(false))
                    .unwrap_or(false);
                if biome_placed { self.remove_object_wire(object_id, false)?; }
            }
        }
        Ok(())
    }

    /// `positionValid` of WorldGenerator::reapplyBiome's simplePlacePlant:
    /// the Plant fits at `at` as it is (no tile is changed to make room).
    fn simple_plant_position_valid(&mut self, authority: &crate::entity::PlantAuthority, origin: TilePos, at: TilePos, width: i32, height: i32) -> Result<bool> {
        use crate::worldgen::connectable_material;
        let mut tile = |s: &mut Self, p: TilePos| -> Result<DenseTile> {
            if !(0..height).contains(&p.y) { return Ok(DenseTile::default()); }
            Ok(s.tile_and_liquid(TilePos::new(p.x.rem_euclid(width), p.y))?.0)
        };
        let biome_index = tile(self, origin)?.block_biome;
        let Some(biome) = self.terraform_layout.as_ref().and_then(|l| l.biome(biome_index)).cloned() else { return Ok(false) };
        let primary = tile(self, at)?;
        let primary_root = tile(self, TilePos::new(at.x, at.y + if authority.ceiling { 1 } else { -1 }))?;
        if connectable_material(primary.foreground_material) || !connectable_material(primary_root.foreground_material) { return Ok(false); }
        for root in authority.roots.iter() {
            let r = tile(self, TilePos::new(at.x + root.x, at.y + root.y))?;
            if !connectable_material(r.foreground_material) || r.block_biome != primary.block_biome
                || (r.foreground_material != biome.main_block && !biome.sub_blocks.contains(&r.foreground_material)) {
                return Ok(false);
            }
        }
        for space in authority.spaces.iter() {
            let p = TilePos::new((at.x + space.x).rem_euclid(width), at.y + space.y);
            if self.plant_by_space.contains_key(&p) || self.object_by_space.contains_key(&p) || self.container_by_space.contains_key(&p) { return Ok(false); }
            if tile(self, p)?.foreground_material != EMPTY_MATERIAL_ID { return Ok(false); }
        }
        Ok(true)
    }

    /// The end of WorldGenerator::reapplyBiome: the new biome's grass,
    /// bushes, trees and biome-placed objects on the changed tiles.
    fn place_terraform_biome_items(&mut self, root: &Arc<RustRoot>, manifest: &crate::worldgen::WorldGenerationManifest,
        tiles: &[BiomeItemTile], width: i32, height: i32) -> Result<()> {
        use crate::entity::BiomePlacementMode;
        if tiles.is_empty() { return Ok(()); }
        let recipes = &manifest.plant_distributions;
        let distributions = recipes.iter().enumerate()
            .map(|(index, d)| BiomeItemDistribution::compile(root.assets(), root.entities().plants(), &d.config, d.seed, d.hue_shift, index))
            .collect::<Result<Vec<_>>>()?;
        let threat = manifest.threat_level;
        for &BiomeItemTile { position } in tiles {
            let (tile, _) = self.tile_and_liquid(position)?;
            let solid = |t: &DenseTile| t.collision >= 4;
            let above = if position.y + 1 < height { self.tile_and_liquid(TilePos::new(position.x, position.y + 1))?.0 } else { DenseTile::default() };
            let below = if position.y > 0 { self.tile_and_liquid(TilePos::new(position.x, position.y - 1))?.0 } else { DenseTile::default() };
            let mut wanted: Vec<(bool, BiomePlacementMode)> = Vec::new();
            if tile.background_material != EMPTY_MATERIAL_ID {
                wanted.push((true, BiomePlacementMode::Background));
                if solid(&above) { wanted.push((true, BiomePlacementMode::Ceiling)); }
                if solid(&below) { wanted.push((true, BiomePlacementMode::Floor)); }
            } else if solid(&below) {
                wanted.push((false, BiomePlacementMode::Floor));
            }
            for (underground, mode) in wanted {
                for distribution in &distributions {
                    let Some(recipe) = recipes.get(distribution.distribution_index) else { continue };
                    if recipe.underground != underground || recipe.biome_index != tile.block_biome || distribution.mode != mode { continue; }
                    let Some(placement) = distribution.item_to_place(position.x, position.y) else { continue };
                    let seed = crate::worldgen::block_seed(manifest.seeds.root, width as u32, position.x, position.y);
                    match &placement.item {
                        BiomeItem::Plant(item) => {
                            // simplePlacePlant: the first of these spots that fits.
                            let Ok(wire) = crate::entity::build_plant_wire_entity(root.assets(), item, seed, position, EntityId::NULL) else { continue };
                            for (dx, dy) in [(0, 0), (-1, 0), (1, 0), (-2, 0), (2, 0), (-1, 1), (-1, -1), (1, 1), (1, -1)] {
                                let at = TilePos::new(position.x + dx, position.y + dy);
                                if !self.simple_plant_position_valid(&wire.authority, position, at, width, height)? { continue; }
                                let Ok(wire) = crate::entity::build_plant_wire_entity(root.assets(), item, seed, at, EntityId::NULL) else { break };
                                let record = LivePlantRecord::Generated { position: [at.x, at.y], distribution_index: placement.distribution_index as u32,
                                    selection_position: [position.x, position.y], force_first_tree: false, seed };
                                self.spawn_live_plant(wire, at, Some(record))?;
                                break;
                            }
                        }
                        BiomeItem::ObjectPool(pool) => {
                            let Some(entry) = pool.select(seed) else { continue };
                            let biome_placed = root.object_database().resolve_config(entry.object_name.as_ref(), entry.parameters.clone())
                                .map(|r| r.config.get("biomePlaced").and_then(serde_json::Value::as_bool).unwrap_or(false)).unwrap_or(false);
                            if !biome_placed { continue; }
                            let direction = if seed % 2 != 0 { 0u8 } else { 1u8 };
                            if let Err(error) = self.place_dungeon_object(root, entry.object_name.as_ref(), entry.parameters.clone(), [position.x, position.y], direction, threat) {
                                tracing::trace!(x = position.x, y = position.y, error = %format!("{error:#}"), "terraform biome object not placed");
                            }
                        }
                        BiomeItem::TreasureBoxSet(_) | BiomeItem::MicroDungeonNames(_) => {}
                    }
                }
            }
        }
        Ok(())
    }
}
