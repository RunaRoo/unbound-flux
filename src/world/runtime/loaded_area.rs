//! Vanilla's loaded area on the World owner (WorldServer::update's
//! WorldStorage tick, generation queue and client region signals).

use super::*;
use crate::world::loaded_area::{LoadedArea, LoadedAreaConfig, LoadedAreaView};

impl RustWorldRuntime {
    /// The World's loaded area, created on first use with the asset config
    /// and the player start region active (WorldServer::init:
    /// generateRegion(playerStart padded by playerStartInitialGenRadius)).
    /// None when engine.vanilla_loaded_area is off or without storage.
    pub(super) fn ensure_loaded_area(&mut self) -> Option<&mut LoadedArea> {
        if !self.server_entities.engine().vanilla_loaded_area { return None; }
        if self.loaded_area.is_none() {
            let storage = self.storage.as_ref()?;
            let geometry = storage.metadata.geometry;
            let spawn = storage.metadata.spawn;
            let assets = self.root.as_ref().map(|root| root.assets());
            let storage_config = assets.and_then(|assets| assets.read_json("/worldstorage.config").ok());
            let server_config = assets.and_then(|assets| assets.read_json("/worldserver.config").ok());
            let radius = server_config.as_ref()
                .and_then(|config| config.get("playerStartInitialGenRadius")).and_then(Value::as_f64).unwrap_or(70.0) as f32;
            let mut area = LoadedArea::new(LoadedAreaConfig::from_assets(storage_config.as_deref(), server_config.as_deref()), geometry);
            area.activate_region(integral_rect([spawn.x - radius, spawn.y - radius, spawn.x + radius, spawn.y + radius]));
            for region in std::mem::take(&mut self.initial_dungeon_regions) { area.activate_region(region); }
            self.loaded_area = Some(area);
            self.publish_loaded_area();
        }
        self.loaded_area.as_mut()
    }

    /// WorldServer::addClient: generateRegion(spawn padded by
    /// playerStartInitialGenRadius).
    pub(super) fn activate_player_start(&mut self, start: [f32; 2], radius: f32) {
        if let Some(area) = self.ensure_loaded_area() {
            area.activate_region(integral_rect([start[0] - radius, start[1] - radius, start[0] + radius, start[1] + radius]));
            self.publish_loaded_area();
        }
    }

    /// WorldServer::signalRegion(RectI::withSize(position, {1, 1})).
    pub(super) fn signal_tile(&mut self, position: TilePos) {
        if let Some(area) = self.loaded_area.as_mut() {
            area.signal_region([position.x, position.y, position.x + 1, position.y + 1]);
        }
    }

    /// The view entities and scripts use this tick.
    pub(super) fn publish_loaded_area(&mut self) {
        let view = self.loaded_area.as_ref().map(LoadedArea::view);
        self.loaded_area_view = Arc::new(view.clone().unwrap_or_else(LoadedAreaView::everything));
        self.server_entities.set_loaded_area(view);
    }

    /// Client monitoring regions (WorldClientState::monitoringRegions): the
    /// padded window, and a window-sized rect centred on the player.
    fn client_monitoring_regions(&self) -> Vec<[i32; 4]> {
        self.server_entities.client_interests()
            .flat_map(|interest| self.server_entities.monitoring_regions(interest))
            .collect()
    }

    /// After the entity pass: WorldStorage::tick (TTLs, keep-alive,
    /// unload), generateQueue, then the clients' region signals. Loaded
    /// non-persistent entities outside the area unload (Vanilla stores only
    /// persistent ones; Flux keeps those frozen in place).
    pub(super) fn tick_loaded_area(
        &mut self,
        dt: f32,
        mut gameplay_lua: Option<&mut WorldGameplayLuaRuntime>,
        step: WorldStep,
    ) -> Result<()> {
        let signals = gameplay_lua.as_deref_mut().map(|lua| lua.take_region_signals()).unwrap_or_default();
        if self.ensure_loaded_area().is_none() { return Ok(()); }
        let regions = self.client_monitoring_regions();
        let mut keep_alive_positions = self.server_entities.entities()
            .filter(|entity| entity.keep_alive && !entity.awaiting_sector)
            .map(|entity| [entity.transform.position.x, entity.transform.position.y])
            .collect::<Vec<_>>();
        // Player::keepAlive is always true.
        keep_alive_positions.extend(self.server_entities.player_positions().values().map(|p| [p.x, p.y]));
        let area = self.loaded_area.as_mut().expect("loaded area ensured above");
        for region in signals { area.signal_region(region); }
        let keep = keep_alive_positions.iter().filter_map(|p| area.sector_for(*p)).collect::<BTreeSet<_>>();
        let revision = area.revision();
        // At most a second at once: a client's signals come once per tick.
        let lost = std::mem::take(&mut self.lost_ticks) as f32 * dt;
        area.tick(dt, lost.min(1.0), &keep);
        area.run_queue();
        area.signal_client_regions(&regions);
        let newly_loaded = area.take_newly_loaded();
        let active_sectors = area.active_sector_count();
        if let Some(storage) = self.storage.as_mut() { storage.cache.set_active_sectors(active_sectors); }
        if area.revision() != revision { self.publish_loaded_area(); }
        // WorldGenerator::sectorLoadLevelChanged(Loaded): activateLiquidRegion,
        // so dungeon and cave liquids settle wherever a sector loads, not
        // only where a client looks.
        // Their liquids also look one tile into the neighbours.
        let geometry = self.persistent_storage_mut()?.metadata.geometry;
        let (width, height) = (geometry.width() as i32, geometry.height() as i32);
        let mut touched = BTreeSet::new();
        for [x_min, y_min, x_max, y_max] in &newly_loaded {
            for (x, y) in [(*x_min, *y_min), (x_min - 1, *y_min), (*x_max, *y_min), (*x_min, y_min - 1), (*x_min, *y_max)] {
                let tile = self.liquid_unique_location(TilePos::new(x, y));
                if (0..width).contains(&tile.x) && (0..height).contains(&tile.y) {
                    touched.insert(WorldGeometry::tile_to_sector(tile));
                }
            }
        }
        self.preload_sectors(touched.into_iter())?;
        for [x_min, y_min, x_max, y_max] in newly_loaded {
            self.activate_liquid_region(NoProcessingLimitRegion { x_min, y_min, x_max, y_max });
        }

        // WorldStorage::loadSectorToLevel(Entities): stored entities of
        // sectors that became active are re-created (new id, init later).
        let restored = self.restore_stored_entities();

        let area = self.loaded_area.as_ref().expect("loaded area ensured above");
        let mut unload = Vec::new();
        let mut store = Vec::new();
        let ids = self.server_entities.entities().map(|entity| entity.handle.id).collect::<Vec<_>>();
        for id in ids {
            let Some(entity) = self.server_entities.entity_mut(id) else { continue; };
            let active = area.position_active([entity.transform.position.x, entity.transform.position.y]);
            if active {
                entity.loaded = true;
                entity.awaiting_sector = false;
            } else if entity.awaiting_sector {
                // Still stored, as far as Vanilla is concerned.
            } else if entity.keep_alive {
                // A keep-alive entity holds its sector (area.tick above).
            } else if !entity.persistent {
                if entity.loaded { unload.push(id.0); }
            } else if storable(entity) && area.sector_for([entity.transform.position.x, entity.transform.position.y]).is_some() {
                store.push(id.0);
            }
        }
        if !store.is_empty() { self.store_server_entities(store, gameplay_lua.as_deref_mut(), step)?; }
        if restored && unload.is_empty() { self.refresh_all_entity_interests()?; }
        let area = self.loaded_area.as_ref().expect("loaded area ensured above");
        let projectiles = self.projectiles.live_iter()
            .filter(|(_, (_, projectile))| { let p = projectile.position(); !area.position_active([p[0], p[1]]) })
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        if !unload.is_empty() { self.unload_server_entities(unload, gameplay_lua.as_deref_mut(), step)?; }
        if !projectiles.is_empty() { self.unload_projectiles(&projectiles, gameplay_lua, step.0)?; }
        Ok(())
    }

    /// A World comes up with all its persistent entities created (Flux
    /// generates it whole). Vanilla creates an entity with its sector, so the
    /// ones outside the loaded area go to the store before the first tick:
    /// their scripts have not run and start when a player comes near. That
    /// goes for keep-alive entities too: they hold a sector once it is
    /// loaded, they do not load it. What cannot be stored waits in place.
    pub(super) fn stow_entities_before_first_tick(&mut self, step: WorldStep) -> Result<()> {
        if self.ensure_loaded_area().is_none() || std::mem::replace(&mut self.unloaded_entities_stowed, true) { return Ok(()); }
        let area = self.loaded_area.as_ref().expect("loaded area ensured above");
        // Placing every Object's tiles visited them all, and a check signals
        // the sector: that would load the whole World's built places.
        if let Some(agent) = self.falling_blocks.as_mut() {
            agent.retain_visits(|p| area.position_active([p.x as f32, p.y as f32]));
        }
        let (mut outside, mut waiting) = (Vec::new(), Vec::new());
        for entity in self.server_entities.entities().filter(|entity| entity.persistent) {
            let position = [entity.transform.position.x, entity.transform.position.y];
            if !area.sector_for(position).is_some_and(|sector| !area.sector_active(sector)) { continue; }
            if storable(entity) { outside.push(entity.handle.id.0); } else { waiting.push(entity.handle.id); }
        }
        for id in waiting {
            if let Some(entity) = self.server_entities.entity_mut(id) { entity.awaiting_sector = true; }
        }
        if outside.is_empty() { return Ok(()); }
        tracing::debug!(entities = outside.len(), "entities outside the loaded area stored before the first tick");
        // No script contexts exist yet: nothing to uninit.
        self.store_server_entities(outside, None, step)
    }

    /// Re-create the stored entities of sectors that are active now.
    /// Returns whether any was restored.
    fn restore_stored_entities(&mut self) -> bool {
        let Some(area) = self.loaded_area.as_ref() else { return false; };
        let ready = self.stored_entities.keys().filter(|sector| area.sector_active(**sector)).copied().collect::<Vec<_>>();
        if ready.is_empty() { return false; }
        let Some(root) = self.root.clone() else { return false; };
        let geometry = match self.storage.as_ref() { Some(storage) => storage.metadata.geometry, None => return false };
        let level = self.world_threat_level;
        let mut restored = false;
        for sector in ready {
            for record in self.stored_entities.remove(&sector).unwrap_or_default() {
                match super::entity_store::restore_one(&mut self.server_entities, &mut self.entities, root.as_ref(), geometry, level, &record) {
                    Ok(handle) => {
                        if let Some(entity) = self.server_entities.entity_mut(handle.id) { entity.loaded = true; }
                        restored = true;
                    }
                    Err(error) => tracing::warn!(%error, archetype = ?record.get("archetype"), "stored server entity could not be re-created"),
                }
            }
        }
        restored
    }

    /// WorldStorage::unloadSectorToLevel for persistent entities:
    /// removeEntity + destructEntity (uninit, no death), then
    /// storeVersionedEntity into the sector's entity store.
    fn store_server_entities(
        &mut self,
        ids: Vec<i32>,
        mut gameplay_lua: Option<&mut WorldGameplayLuaRuntime>,
        step: WorldStep,
    ) -> Result<()> {
        let snapshot = if gameplay_lua.is_some() { Some(self.gameplay_lua_snapshot(step)?) } else { None };
        for entity_id in ids {
            let id = crate::game::EntityId(entity_id);
            if let (Some(lua), Some(snapshot)) = (gameplay_lua.as_deref_mut(), snapshot.as_ref()) {
                self.uninit_server_entity(lua, id, snapshot)?;
            }
            let Some(entity) = self.server_entities.entity_mut(id) else { continue; };
            let position = [entity.transform.position.x, entity.transform.position.y];
            if let Some(record) = super::entity_store::disk_store(entity) {
                let sector = self.loaded_area.as_ref().and_then(|area| area.sector_for(position));
                if let Some(sector) = sector { self.stored_entities.entry(sector).or_default().push(record); }
            }
            if self.entities.entity_exists(entity_id) {
                let recipients = self.server_entities.clients_knowing(id);
                let broadcast = self.entities.destroy_server_entity_for(recipients, EntityDestroy {
                    entity_id,
                    final_net_state: Vec::new(),
                    death: false,
                })?;
                self.enqueue_entity_broadcast(broadcast);
            }
            let _ = self.server_entities.despawn_id(id);
        }
        if let Some(lua) = gameplay_lua {
            self.apply_script_world_effects(lua)?;
            for (key, value) in lua.take_property_writes() { self.set_property(key, value); }
            let spawns = lua.take_scripted_spawns();
            if !spawns.is_empty() { self.apply_scripted_spawns(spawns, step)?; }
        }
        self.refresh_all_entity_interests()
    }

    /// WorldStorage zombie / sector unload of non-persistent entities:
    /// m_entityMap->removeEntity + destructEntity (uninit, no death).
    fn unload_server_entities(
        &mut self,
        ids: Vec<i32>,
        mut gameplay_lua: Option<&mut WorldGameplayLuaRuntime>,
        step: WorldStep,
    ) -> Result<()> {
        let snapshot = if gameplay_lua.is_some() { Some(self.gameplay_lua_snapshot(step)?) } else { None };
        for entity_id in ids {
            let id = crate::game::EntityId(entity_id);
            if let (Some(lua), Some(snapshot)) = (gameplay_lua.as_deref_mut(), snapshot.as_ref()) {
                self.uninit_server_entity(lua, id, snapshot)?;
            }
            if self.entities.entity_exists(entity_id) {
                let recipients = self.server_entities.clients_knowing(id);
                let broadcast = self.entities.destroy_server_entity_for(recipients, EntityDestroy {
                    entity_id,
                    final_net_state: Vec::new(),
                    death: false,
                })?;
                self.enqueue_entity_broadcast(broadcast);
            }
            let _ = self.server_entities.despawn_id(id);
        }
        if let Some(lua) = gameplay_lua {
            self.apply_script_world_effects(lua)?;
            for (key, value) in lua.take_property_writes() { self.set_property(key, value); }
            let spawns = lua.take_scripted_spawns();
            if !spawns.is_empty() { self.apply_scripted_spawns(spawns, step)?; }
        }
        self.refresh_all_entity_interests()
    }
}

/// Entities WorldStorage stores with their sector (diskStore records Flux
/// can re-create).
fn storable(entity: &crate::entity::ServerEntity) -> bool {
    use crate::entity::ServerEntityClass as Class;
    // Entities with a unique id stay resident: Flux cannot yet load their
    // sector synchronously for loadUniqueEntity / unique-id messages.
    !entity.death_event_emitted && entity.unique_id.is_none()
        && matches!(entity.class, Class::Monster | Class::Critter | Class::Npc | Class::Stagehand)
}

/// RectI::integral of a float rect.
fn integral_rect(rect: [f32; 4]) -> [i32; 4] {
    [rect[0].floor() as i32, rect[1].floor() as i32, rect[2].ceil() as i32, rect[3].ceil() as i32]
}
