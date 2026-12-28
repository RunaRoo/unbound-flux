//! Spawn target resolution for warps (Vanilla `WorldServer::spawnTargetValid`,
//! `addClient` player start and `findPlayerSpaceStart`).

use super::*;
use crate::entity::EntityWorldGrid;

impl RustWorldRuntime {
    /// SpawnTargetUniqueEntity: the WarpTargetEntity (TeleporterObject) with
    /// that unique id, at `position + footPosition` (teleporterFootPosition).
    pub fn unique_warp_position(&self, unique: &str) -> Option<[f32; 2]> {
        let service = self.objects.as_ref()?;
        let object_id = service.object_for_unique_id(unique)?;
        let state = service.get(object_id)?;
        let config = service.merged_config(object_id).ok()?;
        if config.get("objectType").and_then(serde_json::Value::as_str) != Some("teleporter") { return None; }
        let foot = config.get("teleporterFootPosition").and_then(serde_json::Value::as_array)
            .map(|a| [a.first().and_then(serde_json::Value::as_f64).unwrap_or(0.0) as f32, a.get(1).and_then(serde_json::Value::as_f64).unwrap_or(0.0) as f32])
            .unwrap_or([0.0, 0.0]);
        Some([state.position[0] as f32 + foot[0], state.position[1] as f32 + foot[1]])
    }

    /// `WorldStorage::findUniqueEntity`: Object tile position or server
    /// entity position.
    pub fn unique_entity_position(&self, unique: &str) -> Option<[f32; 2]> {
        if let Some(service) = self.objects.as_ref() {
            if let Some(state) = service.object_for_unique_id(unique).and_then(|id| service.get(id)) {
                return Some([state.position[0] as f32, state.position[1] as f32]);
            }
        }
        let id = self.server_entities.entity_by_unique_id(unique)?;
        self.server_entities.entity(id).map(|e| [e.transform.position.x, e.transform.position.y])
    }

    /// `WorldServer::findPlayerSpaceStart(targetX)`.
    pub fn player_space_start(&mut self, target_x: f32) -> Result<[f32; 2]> {
        let config = self.root.as_ref().context("player space start requires RustRoot")?
            .assets().read_json("/worldserver.config")?;
        let pair = |k: &str| config.get(k).and_then(serde_json::Value::as_array)
            .map(|a| [a.first().and_then(serde_json::Value::as_f64).unwrap_or(0.0) as f32, a.get(1).and_then(serde_json::Value::as_f64).unwrap_or(0.0) as f32]);
        let size = pair("playerSpaceStartRegionSize").context("/worldserver.config playerSpaceStartRegionSize")?;
        let increment = config.get("playerSpaceStartDistanceIncrement").and_then(serde_json::Value::as_f64).unwrap_or(0.0) as f32;
        let tries = config.get("playerSpaceStartMaximumTries").and_then(serde_json::Value::as_i64).unwrap_or(0);
        let base_gravity = self.world_gravity;
        let storage = self.storage.as_mut().context("player space start requires World storage")?;
        let geometry = storage.metadata.geometry;
        let base = [target_x, geometry.height() as f32 * 0.5];
        let mut grid = RuntimeEntityGrid { storage, base_gravity, occupancy: tile_occupancy!(self), edits: None };
        for t in 0..tries {
            let angle = (crate::worldgen::random::process_u64() as f64 / u64::MAX as f64) as f32 * 2.0 * std::f32::consts::PI;
            let d = t as f32 * increment;
            let p = geometry.limit_f32(Vec2::new(base[0] + angle.cos() * d, base[1] + angle.sin() * d));
            // RectI::integral(RectF::withCenter(p, size)); any collision but None.
            let (x0, y0) = ((p.x - size[0] / 2.0).floor() as i32, (p.y - size[1] / 2.0).floor() as i32);
            let (x1, y1) = ((p.x + size[0] / 2.0).ceil() as i32, (p.y + size[1] / 2.0).ceil() as i32);
            let mut blocked = false;
            'scan: for y in y0..y1 {
                for x in x0..x1 {
                    if grid.tile_collision(TilePos::new(geometry.xwrap_i32(x), y))? != 1 { blocked = true; break 'scan; }
                }
            }
            if !blocked { return Ok([p.x, p.y]); }
        }
        Ok(base)
    }
}

impl RustWorldRuntime {
    /// `/inspect`: tile, liquid, dungeon, protection and nearby entities at a
    /// position, plus the World parameters that shape movement at the edges.
    pub fn inspect_position(&mut self, position: [f32; 2], radius: f32) -> Result<serde_json::Value> {
        let root = self.root.clone().context("inspect requires RustRoot")?;
        let world_gravity = self.world_gravity;
        let tile_at = TilePos::new(position[0].floor() as i32, position[1].floor() as i32);
        let (tile, liquid, metadata) = {
            let storage = self.persistent_storage_mut()?;
            let geometry = storage.metadata.geometry;
            let p = TilePos::new(geometry.xwrap_i32(tile_at.x), tile_at.y);
            if p.y < 0 || p.y >= geometry.height() as i32 { bail!("position is outside the World"); }
            let sector_position = WorldGeometry::tile_to_sector(p);
            ensure_storage_sector_loaded(storage, sector_position)?;
            let local = WorldGeometry::tile_offset_in_sector(p);
            let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
            let sector = storage.cache.get(sector_position).context("inspect sector disappeared")?;
            (sector.tiles[index as usize], sector.liquid(index), storage.metadata.clone())
        };
        let material = |id: u16| root.gameplay().material(id).map(|m| m.name.to_string()).unwrap_or_else(|| format!("#{id}"));
        let parameters = self.persistent_storage_mut()?.repository.load_generation_manifest(&metadata.world_key)?
            .map(|m| m.client_world_parameters).unwrap_or(serde_json::Value::Null);
        let geometry = metadata.geometry;
        let entities: Vec<serde_json::Value> = self.server_entities.entities()
            .filter(|e| {
                let w = geometry.width() as f32;
                let mut dx = (e.transform.position.x - position[0]) % w;
                if dx > w / 2.0 { dx -= w; } else if dx < -w / 2.0 { dx += w; }
                let dy = e.transform.position.y - position[1];
                dx * dx + dy * dy <= radius * radius
            })
            .take(24)
            .map(|e| serde_json::json!({"id": e.handle.id.0, "type": e.entity_type().name(), "archetype": e.archetype.as_ref(),
                "position": [e.transform.position.x, e.transform.position.y], "activity": format!("{:?}", e.activity),
                "health": e.status.stats.resource("health"), "scriptFailed": e.script_failed, "uniqueId": e.unique_id}))
            .collect();
        Ok(serde_json::json!({
            "world": metadata.world_key,
            "tile": [tile_at.x, tile_at.y],
            "foreground": material(tile.foreground_material),
            "background": material(tile.background_material),
            "foregroundMod": tile.foreground_mod,
            "collision": tile.collision,
            "dungeonId": tile.dungeon_id,
            "protected": metadata.protected_dungeon_ids.contains(&tile.dungeon_id),
            "blockBiome": tile.block_biome,
            "liquid": liquid.map(|l| serde_json::json!({"liquid": l.liquid_id, "level": l.level, "source": l.source})),
            "gravity": metadata.dungeon_gravity.get(&tile.dungeon_id).copied().unwrap_or(world_gravity),
            "worldSize": [geometry.width(), geometry.height()],
            "topology": format!("{:?}", metadata.topology),
            "worldEdgeForceRegions": parameters.get("worldEdgeForceRegions"),
            "beamUpRule": parameters.get("beamUpRule"),
            "spawn": [metadata.spawn.x, metadata.spawn.y],
            "entitiesWithin": radius,
            "entities": entities,
        }))
    }
}
