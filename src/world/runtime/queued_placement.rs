//! `world.enqueuePlacement` (WorldServer::enqueuePlacement ->
//! WorldGenerator::m_queuedPlacements).
//!
//! Vanilla adds the queued distributions to every sector that generates
//! afterwards (`generateMicroDungeons`) and fulfils the promise with the
//! first microdungeon that fits. Flux generates whole Worlds up front, so
//! the same per-sector pass runs over the existing terrain instead: nearest
//! sectors to the Players first, never inside their view, a few sectors per
//! tick. `validBiomeItems` reads the World template's terrain/cave flags;
//! they are not kept after generation, so the live tiles stand in for them
//! (solid floor below an empty tile, background wall = inside terrain).

use super::*;
use crate::entity::BiomePlacementMode;
use crate::worldgen::{BiomeItem, BiomeItemDistribution, BiomeItemPlacement};

/// Sectors searched per World step.
const SECTORS_PER_STEP: usize = 6;
/// Sectors whose centre is this close to a Player (tiles) are in view.
const VIEW_HALF_WIDTH: i32 = 100;
const VIEW_HALF_HEIGHT: i32 = 70;

pub(super) struct QueuedPlacement {
    token: u64,
    distributions: Vec<BiomeItemDistribution>,
    dungeon_id: Option<u16>,
    /// Remaining sectors (search order), filled on the first step.
    sectors: Option<std::collections::VecDeque<(i32, i32)>>,
    root_seed: u64,
}

impl RustWorldRuntime {
    pub(super) fn enqueue_placement(&mut self, token: u64, configs: Vec<serde_json::Value>, dungeon_id: Option<u16>)
        -> Result<()> {
        let root = self.root.clone().context("enqueuePlacement requires RustRoot")?;
        let manifest = {
            let storage = self.persistent_storage_mut()?;
            storage.repository.load_generation_manifest(&storage.metadata.world_key)?
                .context("enqueuePlacement requires the World generation manifest")?
        };
        // BiomeItemDistribution(config, Random::randu64()).
        let distributions = configs.iter().enumerate()
            .map(|(index, config)| BiomeItemDistribution::compile(root.assets(), root.entities().plants(), config,
                crate::worldgen::random::process_u64(), 0.0, index))
            .collect::<Result<Vec<_>>>()?;
        self.queued_placements.push(QueuedPlacement {
            token, distributions, dungeon_id, sectors: None, root_seed: manifest.seeds.root,
        });
        Ok(())
    }

    /// One budgeted search step for the oldest queued placement. Returns
    /// finished promises as (token, result).
    pub(super) fn advance_queued_placements(&mut self) -> Result<Vec<(u64, serde_json::Value)>> {
        let mut finished = Vec::new();
        let step = self.world_step();
        if self.queued_placements.is_empty() || self.last_placement_step == Some(step) { return Ok(finished); }
        self.last_placement_step = Some(step);
        let geometry = self.persistent_storage_mut()?.metadata.geometry;
        let mut queued = self.queued_placements.remove(0);
        if queued.sectors.is_none() { queued.sectors = Some(self.placement_search_order(geometry)); }
        let mut placed = None;
        for _ in 0..SECTORS_PER_STEP {
            let Some((sx, sy)) = queued.sectors.as_mut().and_then(|s| s.pop_front()) else { break; };
            if let Some(position) = self.try_queued_placement_in_sector(&queued, geometry, sx, sy)? {
                placed = Some(position);
                break;
            }
        }
        match placed {
            Some(p) => {
                tracing::info!(world = %self.world_id(), x = p.x, y = p.y, dungeon_id = ?queued.dungeon_id, "queued placement placed");
                finished.push((queued.token, serde_json::json!([p.x, p.y])));
            }
            None if queued.sectors.as_ref().is_some_and(|s| s.is_empty()) => {
                tracing::warn!(world = %self.world_id(), dungeon_id = ?queued.dungeon_id,
                    "queued placement found no valid site in the whole World");
                finished.push((queued.token, serde_json::Value::Null));
            }
            None => self.queued_placements.insert(0, queued),
        }
        Ok(finished)
    }

    /// Every sector, nearest to a Player first, without the ones in view.
    fn placement_search_order(&self, geometry: WorldGeometry) -> std::collections::VecDeque<(i32, i32)> {
        let size = crate::game::WORLD_SECTOR_SIZE;
        let sectors_x = (geometry.width() as i32 + size - 1) / size;
        let sectors_y = (geometry.height() as i32 + size - 1) / size;
        let players = self.server_entities.client_interests()
            .map(|interest| (interest.center.x.floor() as i32, interest.center.y.floor() as i32))
            .collect::<Vec<_>>();
        let mut order = Vec::with_capacity((sectors_x * sectors_y).max(0) as usize);
        for sy in 0..sectors_y {
            for sx in 0..sectors_x {
                let cx = sx * size + size / 2;
                let cy = sy * size + size / 2;
                let mut nearest = i64::MAX;
                let mut visible = false;
                for (px, py) in &players {
                    let dx = geometry.diff_i32(cx, *px).abs();
                    let dy = (cy - py).abs();
                    if dx < VIEW_HALF_WIDTH + size / 2 && dy < VIEW_HALF_HEIGHT + size / 2 { visible = true; }
                    nearest = nearest.min(i64::from(dx) * i64::from(dx) + i64::from(dy) * i64::from(dy));
                }
                if !visible { order.push((nearest, sx, sy)); }
            }
        }
        order.sort_unstable();
        order.into_iter().map(|(_, sx, sy)| (sx, sy)).collect()
    }

    /// `generateMicroDungeons` for one sector with only the queued
    /// distributions: candidates sorted by priority, first fit wins.
    fn try_queued_placement_in_sector(&mut self, queued: &QueuedPlacement, geometry: WorldGeometry, sx: i32, sy: i32)
        -> Result<Option<TilePos>> {
        let size = crate::game::WORLD_SECTOR_SIZE;
        let height = geometry.height() as i32;
        let x_min = sx * size;
        let x_max = (x_min + size).min(geometry.width() as i32);
        let y_min = sy * size;
        let y_max = (y_min + size).min(height);
        // Columns of (tile, liquid) from y_min - 1 to y_max inclusive.
        let mut queue = Vec::<BiomeItemPlacement>::new();
        for x in x_min..x_max {
            let mut column = Vec::with_capacity((y_max - y_min + 2) as usize);
            for y in (y_min - 1)..=y_max {
                column.push(if (0..height).contains(&y) { Some(self.tile_and_liquid(TilePos::new(x, y))?) } else { None });
            }
            for y in y_min.max(1)..y_max.min(height - 1) {
                let at = |dy: i32| column[(y - y_min + 1 + dy) as usize];
                let (Some((tile, liquid)), Some((below, below_liquid)), Some((above, above_liquid))) = (at(0), at(-1), at(1)) else { continue; };
                if tile.dungeon_id != crate::game::DungeonId::NONE.0 { continue; }
                let solid = |t: &DenseTile| matches!(t.collision, 0 | 3 | 4 | 5);
                let open = !solid(&tile) && liquid.is_none();
                let inside = tile.background_material != crate::root::gameplay::EMPTY_MATERIAL_ID;
                let floor = open && solid(&below);
                let surface_floor = floor && !inside;
                let cave_floor = floor && inside;
                let cave_ceiling = open && inside && solid(&above);
                let cave_background = open && inside;
                // y == oceanLiquidLevel: the first open row above the sea.
                let ocean = open && !inside && !solid(&below) && below_liquid.is_some_and(|l| !l.is_empty())
                    && above_liquid.is_none();
                for distribution in &queued.distributions {
                    // addPotentialBiomeItems for Surface and Underground.
                    let valid = match distribution.mode {
                        BiomePlacementMode::Floor => surface_floor || cave_floor,
                        BiomePlacementMode::Ocean => ocean,
                        BiomePlacementMode::Ceiling => cave_ceiling,
                        BiomePlacementMode::Background => cave_background,
                        #[allow(unreachable_patterns)]
                        _ => false,
                    };
                    if valid {
                        if let Some(placement) = distribution.item_to_place(x, y) { queue.push(placement); }
                    }
                }
            }
        }
        queue.sort_by(|a, b| a.priority.total_cmp(&b.priority));
        let padding = size - 1;
        let bounds = [x_min - padding, y_min - padding, x_max + padding, y_max + padding];
        for placement in queue {
            let BiomeItem::MicroDungeonNames(names) = &placement.item else { continue; };
            if names.is_empty() { continue; }
            let p = placement.position;
            let seed = crate::worldgen::block_seed(queued.root_seed, geometry.width(), p.x, p.y);
            let index = crate::worldgen::random::static_i32_range(0, names.len() as i32 - 1,
                &[crate::worldgen::random::StaticPart::U64(seed)]) as usize;
            let Some(name) = names.get(index) else { continue; };
            match self.place_dungeon_with(name, p, queued.dungeon_id, false, Some(bounds)) {
                Ok(true) => return Ok(Some(p)),
                Ok(false) => {}
                Err(error) => tracing::debug!(dungeon = %name, error = %format!("{error:#}"), "queued microdungeon attempt failed"),
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{AssetDatabase, AssetDatabaseOptions};

    /// bountymanager.lua spawnDungeon on a generated small garden planet:
    /// the promise resolves with a site and the dungeon tiles get its id.
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn bounty_dungeon_is_placed_by_enqueue_placement() {
        let assets_path = PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let directory = std::env::temp_dir().join(format!("flux-enqueue-placement-{}-{}", crate::runtime::process_id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&directory).unwrap();
        let assets = Arc::new(AssetDatabase::discover(&[assets_path], AssetDatabaseOptions::default()).unwrap());
        let root = Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
        let repository = Arc::new(RustWorldRepository::new(directory.join("worlds")).unwrap());
        let key = "InstanceWorld:bountytest:-:-";
        let transaction = repository.begin_create_transaction(key).unwrap();
        let profile = crate::worldgen::PlanetBootstrapProfile {
            format_version: 1, display_name: "garden".into(), world_id: key.into(), coordinate: [0, 0, 0, 1],
            system_name: String::new(), terrestrial_type: "garden".into(), planet_size: "small".into(),
            seed: 4704108147901732113, export_manifest: String::new(),
        };
        let generated = crate::worldgen::generate_bootstrap_planet(profile, &root, &crate::config::EngineConfig::default(),
            |sector| transaction.save_sector(sector)).unwrap();
        transaction.save_generation_manifest(&generated.manifest).unwrap();
        transaction.commit(&generated.metadata).unwrap();
        let mut world = RustWorldRuntime::persistent(generated.metadata.clone(), repository, Some(root), 8).unwrap();
        let spawn = generated.metadata.spawn;
        world.server_entities.set_client_interest(crate::entity::ClientEntityInterest {
            connection_id: 1, center: Vec2::new(spawn.x, spawn.y), radius: 64.0, window: None, player_entity_id: None,
        }).unwrap();

        let placement = serde_json::json!({"mode": "floor", "priority": -10.0, "variants": 1,
            "distribution": "/biomes/distributions.config:mainBiomeMicrodungeon",
            "type": "microdungeon", "microdungeons": ["safehouse", "vault"]});
        world.enqueue_placement(7, vec![placement], Some(4321)).unwrap();
        let mut result = None;
        for _ in 0..20_000 {
            world.last_placement_step = None;
            if let Some((token, value)) = world.advance_queued_placements().unwrap().pop() {
                assert_eq!(token, 7);
                result = Some(value);
                break;
            }
        }
        let value = result.expect("placement finished");
        let p = value.as_array().expect("a site was found");
        let (x, y) = (p[0].as_i64().unwrap() as i32, p[1].as_i64().unwrap() as i32);
        let width = generated.metadata.geometry.width() as i32;
        let dx = generated.metadata.geometry.diff_i32(x, spawn.x as i32).abs();
        eprintln!("bounty dungeon at {x},{y} (spawn {spawn:?}, width {width}, dx {dx})");
        // Outside the view sideways or up/down: the position is random.
        assert!(dx >= VIEW_HALF_WIDTH || (y - spawn.y as i32).abs() >= VIEW_HALF_HEIGHT, "not placed in the Player's view");
        let mut tagged = 0;
        for ty in y - 20..y + 40 { for tx in x - 40..x + 40 {
            if world.tile_and_liquid(TilePos::new(geometry_wrap(width, tx), ty)).unwrap().0.dungeon_id == 4321 { tagged += 1; }
        } }
        assert!(tagged > 50, "dungeon tiles carry the queued DungeonId ({tagged})");
        drop(world);
        let _ = std::fs::remove_dir_all(directory);
    }

    fn geometry_wrap(width: i32, x: i32) -> i32 { x.rem_euclid(width) }
}
