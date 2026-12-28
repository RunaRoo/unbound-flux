//! World-owner side of the queued server `world.*` mutations
//! (WorldServer setTileProtection / setDungeonGravity / setDungeonBreathable /
//! setDungeonId / setPlayerStart, Sky::setEpochTime, forceModifyTile).

use super::*;
use crate::gameplay_lua::world_runtime::ScriptTileEffect;

impl RustWorldRuntime {
    /// `modifyTile(position, PlaceLiquid{liquid, quantity}, allowEntityOverlap = true)`.
    pub fn place_liquid(&mut self, position: TilePos, liquid: u8, level: f32) -> Result<()> {
        use crate::world::tile_modification::{ModifyTileList, PositionedTileModification, TileModification};
        self.apply_world_script_effect(ScriptTileEffect::Modify(ModifyTileList {
            modifications: vec![PositionedTileModification { position, modification: TileModification::PlaceLiquid { liquid, level } }],
            allow_entity_overlap: true,
        }))
    }

    /// `WorldServer::setTileProtection` (UpdateTileProtection to everyone).
    pub fn set_tile_protection(&mut self, dungeon_id: u16, protected: bool) -> Result<()> {
        self.apply_world_script_effect(ScriptTileEffect::SetTileProtection { dungeon_id, protected })
    }

    /// Vanilla `Player::aimPosition()` of a client's Player (its decoded aim
    /// elements), else the Player's interest centre.
    pub fn client_aim_position(&self, connection_id: u64) -> Option<Vec2<f32>> {
        let entity_id = self.server_entities.client_player_entity(connection_id)?;
        if let Some([x, y]) = self.entities.player_aim(entity_id) { return Some(Vec2::new(x, y)); }
        self.server_entities.player_positions().get(&entity_id).copied()
    }

    /// CommandProcessor::setDungeonId: the 1x1 rect at the aim tile.
    pub fn admin_set_dungeon_id(&mut self, aim: Vec2<f32>, dungeon_id: u16) -> Result<()> {
        let (x, y) = (aim.x.floor() as i32, aim.y.floor() as i32);
        self.apply_world_script_effect(ScriptTileEffect::SetDungeonId { rect: [x, y, x + 1, y + 1], dungeon_id })
    }

    /// CommandProcessor::setPlayerStart: `setPlayerStart(position)`
    /// (respawnInWorld defaults to false).
    pub fn admin_set_player_start(&mut self, position: [f32; 2]) -> Result<()> {
        self.apply_world_script_effect(ScriptTileEffect::SetPlayerStart { position, respawn_in_world: false })
    }

    /// CommandProcessor::clearStagehand: every Stagehand whose meta bound box
    /// meets the 2x2 rect at the aim, removed with `andDie`.
    pub fn admin_clear_stagehands(&mut self, aim: Vec2<f32>) -> Result<usize> {
        let geometry = self.persistent_storage_mut()?.metadata.geometry;
        let found: Vec<i32> = self.server_entities.entities()
            .filter(|entity| entity.entity_type() == crate::entity::EntityType::Stagehand)
            .filter(|entity| {
                let [x0, y0, x1, y1] = entity.meta_bound_box().unwrap_or([-5.0, -5.0, 5.0, 5.0]);
                let dx = geometry.diff_f32(entity.transform.position.x, aim.x);
                let dy = entity.transform.position.y - aim.y;
                dx + x1 >= -1.0 && dx + x0 <= 1.0 && dy + y1 >= -1.0 && dy + y0 <= 1.0
            })
            .map(|entity| entity.handle.id.0)
            .collect();
        self.pending_entity_removals.extend(&found);
        Ok(found.len())
    }

    /// CommandProcessor::spawnItem: `ItemDrop::createRandomizedDrop` at the aim.
    pub fn admin_spawn_item(&mut self, descriptor: &crate::root::ItemDescriptor, aim: Vec2<f32>) -> Result<()> {
        self.spawn_randomized_item_drop(descriptor, aim).map(|_| ())
    }

    /// CommandProcessor::spawnTreasure: `createTreasure(pool, level, seed)`
    /// as randomized drops at the aim.
    pub fn admin_spawn_treasure(&mut self, pool: &str, level: f32, seed: u64, aim: Vec2<f32>) -> Result<()> {
        let root = self.root.clone().context("treasure requires RustRoot")?;
        for item in root.treasure().create_treasure(pool, level, seed)? {
            self.spawn_randomized_item_drop(&item.descriptor(), aim)?;
        }
        Ok(())
    }

    /// CommandProcessor::spawnMonster: `randomMonster(type, parameters)` at
    /// `level`, positioned at the aim.
    pub fn admin_spawn_monster(&mut self, kind: &str, level: f32, parameters: serde_json::Value, seed: u64, aim: Vec2<f32>) -> Result<()> {
        let step = crate::game::WorldStep(self.world_step());
        self.spawn_scripted_monster(kind, aim, parameters, level, seed, step)?;
        self.refresh_all_entity_interests()
    }

    /// CommandProcessor::spawnNpc: `generateNpcVariant(species, type, level,
    /// seed, overrides)` at the aim.
    pub fn admin_spawn_npc(&mut self, species: &str, kind: &str, level: f32, seed: u64, overrides: serde_json::Value, aim: Vec2<f32>) -> Result<()> {
        let parameters = serde_json::json!({"species": species, "typeName": kind, "level": level, "seed": seed, "parameters": overrides});
        self.spawn_npc_with_parameters(kind, seed, aim, parameters).map(|_| ())
    }

    pub(super) fn apply_world_script_effect(&mut self, effect: ScriptTileEffect) -> Result<()> {
        match effect {
            ScriptTileEffect::SetTileProtection { dungeon_id, protected } => {
                if dungeon_id == u16::MAX { return Ok(()); }
                let changed = {
                    let storage = self.persistent_storage_mut()?;
                    let changed = if protected { storage.metadata.protected_dungeon_ids.insert(dungeon_id) }
                        else { storage.metadata.protected_dungeon_ids.remove(&dungeon_id) };
                    if changed { storage.metadata_dirty = true; }
                    changed
                };
                // Vanilla always broadcasts UpdateTileProtection.
                let _ = changed;
                self.enqueue_packets_to_all(vec![crate::world::tile_protocol::update_tile_protection(dungeon_id, protected)]);
            }
            ScriptTileEffect::SetDungeonGravity { dungeon_id, gravity } => {
                if self.set_dungeon_gravity(dungeon_id, gravity)? {
                    self.enqueue_packets_to_all(vec![rust_world::set_dungeon_gravity(dungeon_id, gravity)?]);
                }
            }
            ScriptTileEffect::SetDungeonBreathable { dungeon_id, breathable } => {
                if self.set_dungeon_breathable(dungeon_id, breathable)? {
                    self.enqueue_packets_to_all(vec![rust_world::set_dungeon_breathable(dungeon_id, breathable)]);
                }
            }
            ScriptTileEffect::SetDungeonId { rect: [x0, y0, x1, y1], dungeon_id } => {
                if x1 <= x0 || y1 <= y0 { return Ok(()); }
                let sectors = self.retag_region(TilePos::new(x0, y0), TilePos::new(x1 - 1, y1 - 1), dungeon_id)?;
                let geometry = self.persistent_storage_mut()?.metadata.geometry;
                let packets = sectors.iter().map(|sector| rust_world::tile_array_update(sector, geometry)).collect::<Result<Vec<_>>>()?;
                self.enqueue_packets_to_all(packets);
            }
            ScriptTileEffect::SetPlayerStart { position, respawn_in_world } => {
                self.set_spawn(Vec2::new(position[0], position[1]), respawn_in_world)?;
                self.enqueue_packets_to_all(vec![rust_world::set_player_start(position, respawn_in_world)]);
            }
            ScriptTileEffect::Terraform(edit) => self.apply_terraform(edit)?,
            ScriptTileEffect::SetPlanetType { planet_type, primary_biome } => self.set_planet_type(&planet_type, &primary_biome)?,
            ScriptTileEffect::SetSkyTime(time) => {
                if time.is_finite() {
                    let storage = self.persistent_storage_mut()?;
                    storage.metadata.epoch_time = time.max(0.0);
                    storage.metadata_dirty = true;
                }
            }
            ScriptTileEffect::ForceDestroyLiquid(position) => {
                use crate::world::tile_modification::{ModifyTileList, PositionedTileModification, TileModification};
                self.modify_tiles_with(ModifyTileList {
                    modifications: vec![PositionedTileModification { position, modification: TileModification::PlaceLiquid { liquid: 0, level: 0.0 } }],
                    allow_entity_overlap: true,
                }, true)?;
            }
            ScriptTileEffect::ItemDropTaken(drop_id) => {
                let service = self.item_drops.clone().context("Rust World has no ItemDrop service")?;
                let (Some(state), Some(handle)) = (service.get(drop_id), self.item_drop_handles.get(&drop_id).copied()) else { return Ok(()) };
                let broadcast = self.entities.apply_server_updates(std::collections::BTreeMap::from([
                    (handle.id.0, crate::item::drop::item_drop_delta(&state)?),
                ]))?;
                self.enqueue_entity_broadcast(broadcast);
                service.flush()?;
            }
            ScriptTileEffect::PlaceObject { id, name, position, direction, parameters } => {
                let root = self.root.clone().context("placeObject requires assets")?;
                let threat = self.world_threat_level;
                self.server_entities.use_reserved_entity_id(id);
                let placed = self.place_dungeon_object(&root, &name, parameters, position, direction, threat);
                self.server_entities.clear_reserved_entity_id();
                if let Err(error) = placed {
                    tracing::debug!(object = %name, %error, "world.placeObject rejected");
                }
            }
            _ => {}
        }
        Ok(())
    }
}
