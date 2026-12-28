//! `WorldServer::placeDungeon` on a live World (universe flag actions for an
//! already existing instance world, and the scripted placement API).

use super::*;

impl RustWorldRuntime {
    /// Place `name` with its anchor at `position`. Returns false when the
    /// dungeon generator rejects the placement (Vanilla `placed = false`).
    pub fn place_dungeon(&mut self, name: &str, position: TilePos, dungeon_id: Option<u16>, force: bool) -> Result<bool> {
        self.place_dungeon_with(name, position, dungeon_id, force, None)
    }

    /// `place_dungeon`, or with `micro_bounds` the MicroDungeonFactory
    /// placement of `WorldGenerator::generateMicroDungeons`.
    pub(super) fn place_dungeon_with(&mut self, name: &str, position: TilePos, dungeon_id: Option<u16>, force: bool,
        micro_bounds: Option<[i32; 4]>) -> Result<bool> {
        let root = self.root.clone().context("placeDungeon requires RustRoot")?;
        let (manifest, geometry) = {
            let storage = self.persistent_storage_mut()?;
            (storage.repository.load_generation_manifest(&storage.metadata.world_key)?
                .context("placeDungeon requires the World generation manifest")?, storage.metadata.geometry)
        };
        let seed = crate::worldgen::block_seed(manifest.seeds.root, geometry.width(), position.x, position.y);
        let biomes = crate::worldgen::RuntimeBiomes::from_manifest(&manifest);
        let id = dungeon_id.unwrap_or(crate::game::DungeonId::NONE.0);
        let placed = {
            let storage = self.persistent_storage_mut()?;
            crate::worldgen::plan_runtime_dungeon(&root, geometry, name, position, seed, manifest.threat_level, id, force, &biomes, micro_bounds, |p| {
                let sector_position = WorldGeometry::tile_to_sector(p);
                ensure_storage_sector_loaded(storage, sector_position)?;
                let local = WorldGeometry::tile_offset_in_sector(p);
                let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
                let sector = storage.cache.get(sector_position).context("placeDungeon sector disappeared")?;
                Ok((sector.tiles[index as usize], sector.liquid(index)))
            })?
        };
        let Some(placed) = placed else { return Ok(false) };
        for clear in &placed.clear_operations { self.clear_dungeon_tile_entities(clear)?; }
        // Tiles: written with tile protection off, then sent to clients.
        for (p, tile, liquid) in &placed.tiles { self.write_generated_tile(*p, *tile, *liquid)?; }
        // WorldServer::placeDungeon runs with m_generatingDungeon: every
        // sector the dungeon touches is loaded (WorldStorage::loadSector).
        let touched: std::collections::BTreeSet<(i32, i32)> = placed.tiles.iter()
            .map(|(p, _, _)| (p.x.div_euclid(32), p.y.div_euclid(32))).collect();
        if let Some(area) = self.ensure_loaded_area() {
            for (sx, sy) in &touched { area.activate_region([sx * 32, sy * 32, sx * 32 + 32, sy * 32 + 32]); }
        }
        if !touched.is_empty() { self.publish_loaded_area(); }
        if dungeon_id.is_some() {
            let storage = self.persistent_storage_mut()?;
            if placed.protected { storage.metadata.protected_dungeon_ids.insert(id); }
            if let Some(g) = placed.gravity { storage.metadata.dungeon_gravity.insert(id, g); }
            if let Some(b) = placed.breathable { storage.metadata.dungeon_breathable.insert(id, b); }
            storage.metadata_dirty = true;
        }
        // DungeonGeneratorWorld::placeObject -> createForPlacement.
        for (object, parameters, at, direction) in placed.objects {
            if let Err(error) = self.place_dungeon_object(&root, &object, parameters, at, direction, manifest.threat_level) {
                tracing::warn!(%object, x = at[0], y = at[1], error = %format!("{error:#}"), "placeDungeon Object could not be placed");
            }
        }
        // Phase::BiomeTrees, Phase::BiomeItems.
        if let Err(error) = self.place_dungeon_biome_population(&root, &manifest, &placed.biome_trees, &placed.biome_items) {
            tracing::warn!(dungeon = name, error = %format!("{error:#}"), "placeDungeon biome brushes could not be placed");
        }
        // spawnNpc / spawnMonster / spawnStagehand brushes.
        let step = crate::game::WorldStep(self.world_step());
        let mut wire_groups = Vec::new();
        for actor in placed.actors {
            // DungeonGeneratorWriter::flush connects the wire groups after
            // the stagehands (global groups first, then local ones).
            if actor.family.eq_ignore_ascii_case("wireGroupGlobal") || actor.family.eq_ignore_ascii_case("wireGroupLocal") {
                wire_groups.push((actor.family.eq_ignore_ascii_case("wireGroupLocal"), super::wiring::dungeon_wire_positions(&actor.parameters)));
                continue;
            }
            let at = Vec2::new(actor.position[0], actor.position[1]);
            let result = match actor.family.to_ascii_lowercase().as_str() {
                "npc" => self.spawn_npc_with_parameters(&actor.name, seed, at, actor.parameters.clone()).map(|_| ()),
                "monster" => {
                    let mut unique = actor.parameters.get("parameters").cloned().filter(serde_json::Value::is_object).unwrap_or_else(|| serde_json::json!({}));
                    if let Some(o) = unique.as_object_mut() { o.entry("persistent").or_insert(serde_json::Value::Bool(true)); }
                    let monster_seed = actor.parameters.get("seed").and_then(serde_json::Value::as_u64).unwrap_or(seed);
                    self.spawn_scripted_monster(&actor.name, at, unique, manifest.threat_level, monster_seed, step)
                }
                "stagehand" => {
                    let type_name = actor.parameters.get("type").and_then(serde_json::Value::as_str).unwrap_or(&actor.name).to_owned();
                    let extra = actor.parameters.get("parameters").cloned().unwrap_or(serde_json::Value::Null);
                    match root.entities().stagehand_config(&type_name, &extra) {
                        Some(config) => self.spawn_stagehand(config, Some(at)).map(|_| ()),
                        None => Err(anyhow::anyhow!("unknown stagehand type '{type_name}'")),
                    }
                }
                "vehicle" => self.spawn_vehicle(&actor.name, at, actor.parameters.clone()).map(|_| ()),
                other => { tracing::debug!(family = other, "placeDungeon brush family not materialized at runtime"); Ok(()) }
            };
            if let Err(error) = result { tracing::warn!(family = %actor.family, name = %actor.name, error = %format!("{error:#}"), "placeDungeon actor could not be spawned"); }
        }
        wire_groups.sort_by_key(|(local, _)| *local);
        for (_, group) in wire_groups {
            if group.is_empty() { continue; }
            if let Err(error) = self.connect_dungeon_wire_group(None, &group) {
                tracing::warn!(dungeon = name, error = %format!("{error:#}"), "placeDungeon wire group could not be connected");
            }
        }
        let storage = self.persistent_storage_mut()?;
        persist_metadata(storage)?;
        self.refresh_all_entity_interests()?;
        Ok(true)
    }

    /// A tile written by world generation on the live World (no protection
    /// check); clients get it with the next tile update.
    pub(super) fn write_generated_tile(&mut self, p: TilePos, tile: DenseTile, liquid: Option<LiquidState>) -> Result<()> {
        let sector_position = WorldGeometry::tile_to_sector(p);
        let local = WorldGeometry::tile_offset_in_sector(p);
        let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
        self.set_tile(sector_position, index, tile)?;
        let storage = self.persistent_storage_mut()?;
        storage.cache.get_mut(sector_position).context("generated tile sector disappeared")?.set_liquid(index, liquid)?;
        self.pending_tile_updates.insert(p);
        self.activate_liquid_location(p);
        Ok(())
    }

    /// `DungeonGeneratorWorld::placePlant` on the live World. False when the
    /// site is not valid for the Plant.
    fn place_live_plant(&mut self, wire: crate::entity::PlantWireEntity, position: TilePos, record: LivePlantRecord) -> Result<bool> {
        let geometry = self.persistent_storage_mut()?.metadata.geometry;
        let (width, height) = (geometry.width() as i32, geometry.height() as i32);
        let authority = &wire.authority;
        let window = authority.spaces.iter().chain(authority.roots.iter())
            .map(|relative| TilePos::new(position.x + relative.x, position.y + relative.y))
            .chain([position, TilePos::new(position.x, position.y - 1), TilePos::new(position.x, position.y + 1)])
            .filter(|p| (0..height).contains(&p.y))
            .map(|p| TilePos::new(p.x.rem_euclid(width), p.y))
            .collect::<BTreeSet<_>>();
        let mut site = LivePlantSite { tiles: BTreeMap::new(), written: BTreeSet::new(), width };
        for p in &window { site.tiles.insert(*p, self.tile_and_liquid(*p)?); }
        // Only Plant-vs-Plant checks read this set, and those count every Plant.
        let mut plant_spaces = crate::worldgen::PlantSpaces::default();
        for space in window.iter().copied().filter(|p| self.plant_by_space.contains_key(p)) { plant_spaces.insert(space, false); }
        let object_spaces = window.iter().copied()
            .filter(|p| self.object_by_space.contains_key(p) || self.container_by_space.contains_key(p)).collect::<BTreeSet<_>>();
        let outcome = crate::worldgen::place_plant_on([width as u32, height as u32], &mut site, position, authority, &mut plant_spaces, &object_spaces, true)?;
        if outcome != crate::worldgen::PlantPlacementOutcome::Placed { return Ok(false); }
        for p in std::mem::take(&mut site.written) {
            let (tile, liquid) = site.tiles[&p];
            self.write_generated_tile(p, tile, liquid)?;
        }
        self.spawn_live_plant(wire, position, Some(record))?;
        Ok(true)
    }

    /// DungeonGenerator Phase::BiomeTrees and Phase::BiomeItems on a live
    /// World (`DungeonGeneratorWorld::placeBiomeTree` /
    /// `placeSurfaceBiomeItems`); the generation-time twin is
    /// `GeneratedObjectPlacement::place_dungeon_biome_brushes`.
    /// DungeonGeneratorWorld::clearTileEntities: Objects, containers and
    /// Plants on the tiles a part changes (or anchored to them) are removed
    /// without dying, so nothing drops.
    fn clear_dungeon_tile_entities(&mut self, clear: &crate::worldgen::DungeonClearOperation) -> Result<()> {
        let (mut objects, mut containers, mut plants) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        for position in &clear.positions {
            let p = TilePos::new(position[0], position[1]);
            objects.extend(self.object_by_space.get(&p));
            containers.extend(self.container_by_space.get(&p));
            plants.extend(self.plant_by_space.get(&p).into_iter().flatten());
            if clear.clear_anchored_objects {
                objects.extend(self.object_by_support.get(&p).into_iter().flatten());
                containers.extend(self.container_by_support.get(&p).into_iter().flatten());
                plants.extend(self.plant_by_support.get(&p).into_iter().flatten());
            }
        }
        for id in objects { self.remove_object_wire(id, false)?; }
        for id in containers { self.destroy_container(id, false, false)?; }
        for id in plants { self.destroy_plant(id)?; }
        Ok(())
    }

    fn place_dungeon_biome_population(&mut self, root: &Arc<RustRoot>, manifest: &crate::worldgen::WorldGenerationManifest,
        trees: &[[i32; 2]], items: &[[i32; 2]]) -> Result<()> {
        use crate::worldgen::BiomeItem;
        if trees.is_empty() && items.is_empty() { return Ok(()); }
        // DungeonGeneratorWriter::flush places them sorted by y + x / 1000.
        let (trees, items) = (crate::worldgen::sorted_brush_positions(trees), crate::worldgen::sorted_brush_positions(items));
        let recipes = &manifest.plant_distributions;
        let distributions = recipes.iter().enumerate()
            .map(|(index, d)| crate::worldgen::BiomeItemDistribution::compile(root.assets(), root.entities().plants(), &d.config, d.seed, d.hue_shift, index))
            .collect::<Result<Vec<_>>>()?;
        let geometry = self.persistent_storage_mut()?.metadata.geometry;
        let seed_for = |p: TilePos| crate::worldgen::block_seed(manifest.seeds.root, geometry.width(), p.x, p.y);
        let threat = manifest.threat_level;

        for at in &trees {
            let position = TilePos::new(at[0], at[1]);
            if !(0..geometry.height() as i32).contains(&position.y) { continue; }
            let biome = self.tile_and_liquid(position)?.0.block_biome;
            let Some((distribution_index, tree)) = crate::worldgen::first_surface_tree(biome, &distributions, recipes) else { continue };
            let seed = seed_for(position);
            let Ok(wire) = crate::entity::build_plant_wire_entity(root.assets(), &tree, seed, position, EntityId::NULL) else { continue };
            self.place_live_plant(wire, position, LivePlantRecord::Generated {
                position: *at, distribution_index: distribution_index as u32, selection_position: *at, force_first_tree: true, seed,
            })?;
        }

        for at in &items {
            // potentialBiomeItemsAt: nothing on the first and last row.
            if at[1] <= 0 || at[1] >= geometry.height() as i32 - 1 { continue; }
            let lower_biome = self.tile_and_liquid(TilePos::new(at[0], at[1] - 1))?.0.block_biome;
            let mut queue = crate::worldgen::surface_floor_placements(lower_biome, at[0], at[1], &distributions, recipes);
            // Vanilla sort(): std::sort, whose order of equal priorities matters.
            crate::game::cpp_sort::sort_by(&mut queue, |left, right| left.priority < right.priority);
            for placement in queue {
                let position = placement.position;
                let seed = seed_for(position);
                let direction = if seed % 2 != 0 { 0u8 } else { 1u8 };
                let placed = match &placement.item {
                    BiomeItem::Plant(item) => {
                        let Ok(wire) = crate::entity::build_plant_wire_entity(root.assets(), item, seed, position, EntityId::NULL) else { continue };
                        self.place_live_plant(wire, position, LivePlantRecord::Generated {
                            position: [position.x, position.y], distribution_index: placement.distribution_index as u32,
                            selection_position: [position.x, position.y], force_first_tree: false, seed,
                        }).map(|_| ())
                    }
                    BiomeItem::ObjectPool(pool) => match pool.select(seed) {
                        Some(entry) => self.place_dungeon_object(root, entry.object_name.as_ref(), entry.parameters.clone(), [position.x, position.y], direction, threat),
                        None => Ok(()),
                    },
                    BiomeItem::TreasureBoxSet(set) => match root.treasure().select_treasure_chest(set, threat, seed) {
                        Ok(Some((container, pool))) => self.place_dungeon_object(root, &container,
                            serde_json::json!({"treasurePools": [pool], "treasureSeed": seed}), [position.x, position.y], direction, threat),
                        _ => Ok(()),
                    },
                    BiomeItem::MicroDungeonNames(_) => Ok(()),
                };
                if let Err(error) = placed {
                    tracing::debug!(x = position.x, y = position.y, error = %format!("{error:#}"), "placeDungeon biome item not placed");
                }
            }
        }
        self.persist_destroyed_plants()?;
        Ok(())
    }

    pub(super) fn place_dungeon_object(&mut self, root: &Arc<RustRoot>, name: &str, parameters: serde_json::Value, at: [i32; 2], direction: u8, threat: f32) -> Result<()> {
        let resolved = root.object_database().resolve_config(name, parameters)?;
        let orientations = crate::item::object::compile_object_placement_orientations(&resolved, root.gameplay().as_ref(), root.assets())?;
        let Some(index) = self.find_valid_object_orientation(at, direction, &orientations)? else {
            bail!("no valid orientation");
        };
        let selected = orientations.get(index).context("orientation disappeared")?;
        let slots = resolved.parameters.get("slotCount").or_else(|| resolved.config.get("slotCount")).and_then(serde_json::Value::as_u64).unwrap_or(0);
        if slots > 0 {
            let containers = self.containers.clone().context("World has no Container service")?;
            let seed = crate::worldgen::block_seed(0, 1, at[0], at[1]);
            let created = containers.create_generated_object_batched(&resolved, at, direction, selected, threat, seed)?;
            containers.flush()?;
            self.spawn_container_object(created.container.id)?;
        } else {
            let objects = self.objects.clone().context("World has no Object service")?;
            let id = objects.create_generated_object(&resolved, at, direction, index)?;
            if let Err(error) = self.spawn_object(id) { let _ = objects.remove(id); return Err(error); }
        }
        Ok(())
    }
}

/// Tiles around one Plant placement on a live World: reads come from a
/// prefetched window, writes are buffered until the placement is valid.
struct LivePlantSite {
    tiles: BTreeMap<TilePos, (DenseTile, Option<LiquidState>)>,
    written: BTreeSet<TilePos>,
    width: i32,
}

impl crate::worldgen::PlantSite for LivePlantSite {
    fn site_tile(&self, x: i32, y: i32) -> Option<DenseTile> {
        self.tiles.get(&TilePos::new(x.rem_euclid(self.width), y)).map(|entry| entry.0)
    }
    fn site_liquid(&self, x: i32, y: i32) -> Option<LiquidState> {
        self.tiles.get(&TilePos::new(x.rem_euclid(self.width), y)).and_then(|entry| entry.1)
    }
    fn site_put(&mut self, x: i32, y: i32, tile: DenseTile, liquid: Option<LiquidState>) -> Result<()> {
        let position = TilePos::new(x.rem_euclid(self.width), y);
        self.tiles.insert(position, (tile, liquid));
        self.written.insert(position);
        Ok(())
    }
}
