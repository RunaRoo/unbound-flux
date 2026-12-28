//! `WorldServer::setCentralStructure` / `removeCentralStructure` on a live
//! World (ship upgrades swap the ship structure in place).

use super::*;
use crate::worldgen::WorldStructure;

impl RustWorldRuntime {
    /// The World's central structure (persisted in the generation manifest).
    pub fn central_structure(&mut self) -> Result<WorldStructure> {
        let storage = self.persistent_storage_mut()?;
        let manifest = storage.repository.load_generation_manifest(&storage.metadata.world_key)?;
        WorldStructure::from_store(manifest.as_ref().map_or(&serde_json::Value::Null, |m| &m.central_structure))
    }

    /// `WorldServer::setCentralStructure`: removes the current structure,
    /// anchors `structure` at the World centre, fills only empty tiles, then
    /// places its Objects. Returns the anchored structure.
    pub fn set_central_structure(&mut self, mut structure: WorldStructure) -> Result<WorldStructure> {
        let root = self.root.clone().context("setCentralStructure requires RustRoot")?;
        let old = self.central_structure()?;
        self.remove_central_structure(&old)?;

        let geometry = self.persistent_storage_mut()?.metadata.geometry;
        structure.set_anchor_position([geometry.width() as i32 / 2, geometry.height() as i32 / 2]);
        let spawn = structure.flagged_blocks.get("playerSpawn").and_then(|v| v.first()).copied()
            .context("central structure has no playerSpawn block")?;

        let gameplay = root.gameplay();
        for block in &structure.foreground_blocks {
            let p = TilePos::new(block.position[0], block.position[1]);
            let (mut tile, liquid) = self.tile_and_liquid(p)?;
            if tile.foreground_material == EMPTY_MATERIAL_ID {
                tile.foreground_material = block.material_id;
                tile.collision = gameplay.material(block.material_id).map(|m| collision_byte(m.collision_kind))
                    .with_context(|| format!("central structure uses unknown material {}", block.material_id))?;
                self.write_generated_tile(p, tile, liquid)?;
            }
        }
        for block in &structure.background_blocks {
            let p = TilePos::new(block.position[0], block.position[1]);
            let (mut tile, liquid) = self.tile_and_liquid(p)?;
            if tile.background_material == EMPTY_MATERIAL_ID {
                tile.background_material = block.material_id;
                self.write_generated_tile(p, tile, liquid)?;
            }
        }
        let threat = self.world_threat_level;
        for object in &structure.objects {
            if let Err(error) = self.place_dungeon_object(&root, &object.name, object.parameters.clone(), object.position, object.direction, threat) {
                // ObjectDatabase::createForPlacement returns null and Vanilla
                // skips the Object silently. Expected on upgrades: residual
                // Objects of the old ship (SAIL console, door) still occupy
                // the spot.
                tracing::debug!(object = %object.name, x = object.position[0], y = object.position[1], error = %format!("{error:#}"), "central structure Object could not be placed");
            }
        }

        // m_playerStart = first playerSpawn + (0, 1); the structure persists
        // with the World (WorldServer metadata).
        let respawn_in_world = self.persistent_storage_mut()?.metadata.respawn_in_world;
        self.set_spawn(Vec2::new(spawn[0] as f32, spawn[1] as f32 + 1.0), respawn_in_world)?;
        let storage = self.persistent_storage_mut()?;
        if let Some(mut manifest) = storage.repository.load_generation_manifest(&storage.metadata.world_key)? {
            manifest.central_structure = structure.store();
            manifest.spawn = [spawn[0] as f32, spawn[1] as f32 + 1.0];
            storage.repository.save_generation_manifest(&storage.metadata.world_key, &manifest)?;
        }
        persist_metadata(storage)?;
        self.refresh_all_entity_interests()?;
        Ok(structure)
    }

    /// `WorldServer::removeCentralStructure`: non-residual Objects matching
    /// name and position are removed without dying; non-residual blocks are
    /// cleared (with their mods) where the material still matches.
    fn remove_central_structure(&mut self, old: &WorldStructure) -> Result<()> {
        for object in old.objects.iter().filter(|o| !o.residual) {
            if let Some(objects) = self.objects.clone() {
                for state in objects.list().into_iter().filter(|s| s.position == object.position && s.object_name.as_ref() == object.name) {
                    self.remove_object_wire(state.id, false)?;
                }
            }
            if let Some(containers) = self.containers.clone() {
                for snapshot in containers.list().into_iter().filter(|s| s.position == object.position && s.object_name == object.name) {
                    self.destroy_container(snapshot.id, false, false)?;
                }
            }
        }
        for block in old.background_blocks.iter().filter(|b| !b.residual) {
            let p = TilePos::new(block.position[0], block.position[1]);
            let (mut tile, liquid) = self.tile_and_liquid(p)?;
            if tile.background_material == block.material_id {
                tile.background_material = EMPTY_MATERIAL_ID;
                tile.background_mod = NO_MOD_ID;
                self.write_generated_tile(p, tile, liquid)?;
            }
        }
        for block in old.foreground_blocks.iter().filter(|b| !b.residual) {
            let p = TilePos::new(block.position[0], block.position[1]);
            let (mut tile, liquid) = self.tile_and_liquid(p)?;
            if tile.foreground_material == block.material_id {
                tile.foreground_material = EMPTY_MATERIAL_ID;
                tile.foreground_mod = NO_MOD_ID;
                tile.collision = collision_byte(crate::root::CollisionKind::None);
                self.write_generated_tile(p, tile, liquid)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{AssetDatabase, AssetDatabaseOptions};

    /// Ship upgrade: T0 -> T1 swaps the central structure like
    /// `setCentralStructure` (old non-residual Objects removed, new
    /// structure Objects placed, player start and stored structure updated).
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn ship_upgrade_replaces_central_structure() {
        let _ = tracing_subscriber::fmt().with_max_level(tracing::Level::WARN).try_init();
        let assets_path = PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let directory = std::env::temp_dir().join(format!("flux-ship-upgrade-{}-{}", crate::runtime::process_id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&directory).unwrap();
        let assets = Arc::new(AssetDatabase::discover(&[assets_path], AssetDatabaseOptions::default()).unwrap());
        let root = Arc::new(RustRoot::build(assets.clone(), &crate::config::LuaConfig::default()).unwrap());
        let inventories = Arc::new(crate::item::PlayerInventoryService::compile(
            root.assets(), root.items().clone(), directory.join("players")).unwrap());
        let containers = Arc::new(crate::item::ContainerService::new(
            root.items().clone(), root.treasure().clone(), inventories.clone(), directory.join("Containers.json")).unwrap());
        let objects = Arc::new(crate::item::ObjectService::new(
            root.object_database().clone(), root.treasure().clone(), root.gameplay().clone(), root.assets().clone(),
            directory.join("Objects.json")).unwrap());
        let drops = Arc::new(crate::item::ItemDropService::new(
            &assets, root.items().clone(), inventories, directory.join("ItemDrops.json")).unwrap());

        let key = "ClientShipWorld:00112233445566778899aabbccddeeff";
        let structures = crate::worldgen::species_ship_structures(&root, "human").unwrap();
        assert!(structures.len() >= 2);
        let repository = Arc::new(RustWorldRepository::new(directory.join("worlds")).unwrap());
        let transaction = repository.begin_create_transaction(key).unwrap();
        let generated = crate::worldgen::generate_ship_world(&root, key, &structures[0], |s| transaction.save_sector(s)).unwrap();
        transaction.save_generation_manifest(&generated.planet.manifest).unwrap();
        transaction.commit(&generated.planet.metadata).unwrap();
        let mut world = RustWorldRuntime::persistent_with_engine(
            generated.planet.metadata.clone(), repository.clone(), Some(root.clone()), Some(drops), Some(containers.clone()), Some(objects.clone()),
            crate::config::EngineConfig::default(), 64,
        ).unwrap();

        // Re-set T0 through the live path so its Objects are live entities.
        let t0 = world.set_central_structure(crate::worldgen::WorldStructure::load(&root, &structures[0]).unwrap()).unwrap();
        let live = |objects: &crate::item::ObjectService, containers: &crate::item::ContainerService| -> Vec<(String, [i32; 2])> {
            objects.list().into_iter().map(|o| (o.object_name.to_string(), o.position))
                .chain(containers.list().into_iter().map(|c| (c.object_name, c.position))).collect()
        };
        let before = live(&objects, &containers);
        assert!(before.iter().any(|(n, _)| n.contains("teleporter")), "T0 teleporter live: {before:?}");

        let t1 = world.set_central_structure(crate::worldgen::WorldStructure::load(&root, &structures[1]).unwrap()).unwrap();
        let after = live(&objects, &containers);
        for object in t0.objects.iter().filter(|o| !o.residual) {
            let kept_by_t1 = t1.objects.iter().any(|n| n.name == object.name && n.position == object.position);
            assert!(kept_by_t1 || !after.iter().any(|(n, p)| *n == object.name && *p == object.position),
                "non-residual T0 Object {} at {:?} removed", object.name, object.position);
        }
        let placed = t1.objects.iter().filter(|o| after.iter().any(|(n, p)| *n == o.name && *p == o.position)).count();
        assert!(placed * 10 >= t1.objects.len() * 8, "most T1 Objects placed ({placed}/{})", t1.objects.len());
        for block in t1.foreground_blocks.iter().take(50) {
            let tile = world.tile_and_liquid(TilePos::new(block.position[0], block.position[1])).unwrap().0;
            assert_ne!(tile.foreground_material, EMPTY_MATERIAL_ID, "T1 foreground block at {:?}", block.position);
        }
        let manifest = repository.load_generation_manifest(key).unwrap().unwrap();
        assert_eq!(manifest.central_structure, t1.store(), "stored structure follows the upgrade");
        let spawn = t1.flagged_blocks["playerSpawn"][0];
        assert_eq!(manifest.spawn, [spawn[0] as f32, spawn[1] as f32 + 1.0]);
        assert_eq!(crate::worldgen::WorldStructure::from_store(&t1.store()).unwrap(), t1, "store round-trips");
        world.flush().unwrap();
        drop(world);

        // Restart: Generation.json is replayed on load, but the T0 Objects the
        // upgrade removed must stay removed (story3 state dump: the upgraded
        // ship kept the Tier0 locker, teleporter and lights).
        let sorted = |mut v: Vec<(String, [i32; 2])>| { v.sort(); v };
        let inventories = Arc::new(crate::item::PlayerInventoryService::compile(
            root.assets(), root.items().clone(), directory.join("players")).unwrap());
        let containers = Arc::new(crate::item::ContainerService::new(
            root.items().clone(), root.treasure().clone(), inventories.clone(), directory.join("Containers.json")).unwrap());
        let objects = Arc::new(crate::item::ObjectService::new(
            root.object_database().clone(), root.treasure().clone(), root.gameplay().clone(), root.assets().clone(),
            directory.join("Objects.json")).unwrap());
        let drops = Arc::new(crate::item::ItemDropService::new(
            &assets, root.items().clone(), inventories, directory.join("ItemDrops.json")).unwrap());
        let metadata = repository.load_metadata(key).unwrap();
        let world = RustWorldRuntime::persistent_with_engine(
            metadata, repository.clone(), Some(root.clone()), Some(drops), Some(containers.clone()), Some(objects.clone()),
            crate::config::EngineConfig::default(), 64,
        ).unwrap();
        let reloaded = live(&objects, &containers);
        assert_eq!(sorted(reloaded), sorted(after), "a reload brings back no removed generated Object");
        drop(world);
        let _ = std::fs::remove_dir_all(directory);
    }
}
