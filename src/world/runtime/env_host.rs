//! Environment queries (gravity/breathability) and the read-only host surface around it.

use super::*;

impl RustWorldRuntime {
    pub(super) fn geometry(&self) -> WorldGeometry {
        self.storage.as_ref().map(|storage| storage.metadata.geometry).unwrap_or_default()
    }

    /// Geometry exposed only to the RC2 actor-owned native provider host.
    pub(crate) fn host_geometry(&self) -> WorldGeometry {
        self.geometry()
    }

    pub(crate) fn host_respawn_policy(&self) -> ([f32;2], bool) {
        self.storage.as_ref().map(|s|([s.metadata.spawn.x,s.metadata.spawn.y],s.metadata.respawn_in_world)).unwrap_or(([0.0,0.0],false))
    }

    pub(crate) fn host_topology(&self) -> WorldTopology {
        self.storage.as_ref().map(|storage| storage.metadata.topology).unwrap_or(WorldTopology::Cyclic)
    }

    /// Exact dense tile + sparse liquid state from the authoritative Rust World.
    pub(crate) fn host_tile(&mut self, position: TilePos) -> Result<(DenseTile, Option<LiquidState>)> {
        self.tile_and_liquid(position)
    }

    /// Vanilla TileSectorArray returns a default `WorldTile` above/below the
    /// finite Y range while X remains cyclic.  ProviderWorld is only attached
    /// to cyclic Rust Worlds, so this is the faithful native read boundary.
    pub(crate) fn vanilla_tile(&mut self, position: TilePos) -> Result<(DenseTile, Option<LiquidState>)> {
        let geometry = self.geometry();
        if position.y < 0 || position.y >= i32::try_from(geometry.height())? {
            // Vanilla WorldTile(): Null materials and Null collision.
            let mut tile = DenseTile::default();
            tile.foreground_material = crate::root::gameplay::NULL_MATERIAL_ID;
            tile.background_material = crate::root::gameplay::NULL_MATERIAL_ID;
            tile.collision = 0;
            return Ok((tile, None));
        }
        self.tile_and_liquid(TilePos::new(geometry.xwrap_i32(position.x), position.y))
    }

    pub(crate) fn host_tile_occupied(
        &mut self,
        position: TilePos,
        layer: TileLayer,
        include_ephemeral: bool,
    ) -> Result<bool> {
        let geometry = self.geometry();
        if position.y < 0 || position.y >= i32::try_from(geometry.height())? {
            return Ok(false);
        }
        let position = TilePos::new(geometry.xwrap_i32(position.x), position.y);
        let (tile, _) = self.vanilla_tile(position)?;
        match layer {
            TileLayer::Foreground => Ok(
                tile.foreground_material != EMPTY_MATERIAL_ID
                    || self.entity_occupies_tile_with_ephemeral_except(position, None, include_ephemeral)?,
            ),
            TileLayer::Background => Ok(tile.background_material != EMPTY_MATERIAL_ID),
        }
    }

    pub(crate) fn host_tile_connectable(
        &mut self,
        position: TilePos,
        layer: TileLayer,
        tiles_only: bool,
    ) -> Result<bool> {
        let (tile, _) = self.vanilla_tile(position)?;
        let material = match layer {
            TileLayer::Foreground => tile.foreground_material,
            TileLayer::Background => tile.background_material,
        };
        if is_connectable_material(material) {
            return Ok(true);
        }
        if tiles_only {
            return Ok(false);
        }
        Ok(layer == TileLayer::Foreground && matches!(tile.collision, 2 | 5))
    }

    pub(crate) fn host_point_tile_collision(&mut self, point: Vec2<f32>, collision_mask: u8) -> Result<bool> {
        if !point.x.is_finite() || !point.y.is_finite() {
            bail!("point tile collision requires finite coordinates");
        }
        let x = point.x.floor();
        let y = point.y.floor();
        if x < i32::MIN as f32 || x > i32::MAX as f32 || y < i32::MIN as f32 || y > i32::MAX as f32 {
            bail!("point tile collision coordinate exceeds i32 tile range");
        }
        let (tile, _) = self.vanilla_tile(TilePos::new(x as i32, y as i32))?;
        Ok(tile.collision <= 7 && (collision_mask & (1u8 << tile.collision)) != 0)
    }

    pub(crate) fn host_rect_tile_collision(&mut self, region: [i32; 4], collision_mask: u8) -> Result<bool> {
        let [x_min, y_min, x_max, y_max] = region;
        if x_max <= x_min || y_max <= y_min {
            return Ok(false);
        }
        for y in y_min..y_max {
            for x in x_min..x_max {
                let (tile, _) = self.vanilla_tile(TilePos::new(x, y))?;
                if tile.collision <= 7 && (collision_mask & (1u8 << tile.collision)) != 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Exact `WorldImpl::liquidLevel(RectF)` area-weighted aggregation.
    pub(crate) fn host_liquid_level_region(&mut self, region: [f32; 4]) -> Result<(u8, f32)> {
        let [x_min, y_min, x_max, y_max] = region;
        if ![x_min, y_min, x_max, y_max].into_iter().all(f32::is_finite) {
            bail!("liquid region requires finite coordinates");
        }
        if x_max <= x_min || y_max <= y_min {
            return Ok((EMPTY_LIQUID_ID, 0.0));
        }
        let ix_min = x_min.floor() as i32;
        let iy_min = y_min.floor() as i32;
        let ix_max = x_max.ceil() as i32;
        let iy_max = y_max.ceil() as i32;
        let mut totals = BTreeMap::<u8, f32>::new();
        let mut total_space = 0.0f32;
        for y in iy_min..iy_max {
            for x in ix_min..ix_max {
                let overlap_x = (x_max.min(x as f32 + 1.0) - x_min.max(x as f32)).max(0.0);
                let overlap_y = (y_max.min(y as f32 + 1.0) - y_min.max(y as f32)).max(0.0);
                let overlap = overlap_x * overlap_y;
                if overlap <= 0.0 {
                    continue;
                }
                total_space += overlap;
                if let Some(liquid) = self.vanilla_tile(TilePos::new(x, y))?.1 {
                    if liquid.liquid_id != EMPTY_LIQUID_ID && liquid.level > 0.0 {
                        *totals.entry(liquid.liquid_id).or_default() += liquid.level.min(1.0) * overlap;
                    }
                }
            }
        }
        if total_space <= 0.0 {
            return Ok((EMPTY_LIQUID_ID, 0.0));
        }
        let mut chosen = EMPTY_LIQUID_ID;
        let mut chosen_total = 0.0f32;
        let mut total_liquid = 0.0f32;
        for (liquid, amount) in totals {
            total_liquid += amount;
            if amount > chosen_total {
                chosen_total = amount;
                chosen = liquid;
            }
        }
        Ok((chosen, total_liquid / total_space))
    }

    /// Vanilla WorldServer::setDungeonGravity authority. `None` removes the
    /// region override so the generated World's gravity becomes visible again.
    pub fn set_dungeon_gravity(&mut self, dungeon_id: u16, gravity: Option<f32>) -> Result<bool> {
        if gravity.is_some_and(|value| !value.is_finite()) {
            bail!("dungeon gravity must be finite");
        }
        let storage = self.persistent_storage_mut()?;
        let previous = storage.metadata.dungeon_gravity.get(&dungeon_id).copied();
        if previous == gravity {
            return Ok(false);
        }
        match gravity {
            Some(value) => { storage.metadata.dungeon_gravity.insert(dungeon_id, value); }
            None => { storage.metadata.dungeon_gravity.remove(&dungeon_id); }
        }
        storage.metadata_dirty = true;
        Ok(true)
    }

    pub fn set_dungeon_breathable(&mut self, dungeon_id: u16, breathable: Option<bool>) -> Result<bool> {
        let storage = self.persistent_storage_mut()?;
        let previous = storage.metadata.dungeon_breathable.get(&dungeon_id).copied();
        if previous == breathable {
            return Ok(false);
        }
        match breathable {
            Some(value) => { storage.metadata.dungeon_breathable.insert(dungeon_id, value); }
            None => { storage.metadata.dungeon_breathable.remove(&dungeon_id); }
        }
        storage.metadata_dirty = true;
        Ok(true)
    }

    /// Exact Vanilla lookup shape: gravity samples the rounded tile and falls
    /// back to WorldTemplate gravity when the dungeon has no override.
    pub fn gravity_at(&mut self, position: Vec2<f32>) -> Result<f32> {
        let tile_position = TilePos::new(position.x.round() as i32, position.y.round() as i32);
        let dungeon_id = self.tile_and_liquid(tile_position)?.0.dungeon_id;
        let world_gravity = self.world_gravity;
        let override_gravity = self.persistent_storage_mut()?.metadata.dungeon_gravity
            .get(&dungeon_id).copied();
        Ok(override_gravity.unwrap_or(world_gravity))
    }

    /// Vanilla WorldImpl::breathable: dungeon/world atmosphere, foreground
    /// block collision and local liquid surface all participate.
    pub fn breathable_at(&mut self, position: Vec2<f32>) -> Result<bool> {
        let tile_position = TilePos::new(position.x.floor() as i32, position.y.floor() as i32);
        let remainder = position.y - position.y.floor();
        let (tile, liquid) = self.tile_and_liquid(tile_position)?;
        let world_breathable = self.world_breathable;
        let environment_override = self.persistent_storage_mut()?.metadata.dungeon_breathable
            .get(&tile.dungeon_id).copied();
        let environment_breathable = environment_override.unwrap_or(world_breathable);
        let liquid_breathable = liquid.map_or(true, |liquid| remainder >= liquid.level);
        let foreground_breathable = tile.collision != 5;
        Ok(environment_breathable && foreground_breathable && liquid_breathable)
    }

    /// Read-only World property view for original Vanilla World/Lua bindings.
    pub(crate) fn host_property(&self, key: &str) -> Option<&Value> {
        self.kernel.property(key)
    }

    pub(crate) fn host_gravity(&mut self, position: Vec2<f32>) -> Result<f32> {
        self.gravity_at(position)
    }

    pub(crate) fn host_breathable(&mut self, position: Vec2<f32>) -> Result<bool> {
        self.breathable_at(position)
    }

    pub(crate) fn host_threat_level(&self) -> f32 { self.world_threat_level }

    pub(crate) fn host_is_underground(&self, y: f32) -> bool { self.world_underground_level >= y }

    pub(crate) fn host_epoch_time(&self) -> Result<f64> {
        self.storage.as_ref().map(|storage| storage.metadata.epoch_time)
            .context("native epochTime requires a persistent Rust World")
    }

    pub(crate) fn host_day_length(&self) -> Result<f32> {
        self.world_day_length.context("native dayLength requires a generation manifest day length")
    }

    pub(crate) fn host_client_mirror_ids(&self, connection_id: u64) -> Result<Vec<i32>> {
        Ok(self.entities.client_entity_ids(connection_id)?
            .into_iter()
            .filter(|entity_id| matches!(self.entities.entity_type(*entity_id), Some(EntityType::Player | EntityType::Projectile)))
            .collect())
    }

    /// Original `WorldServer::validTileModifications` semantics: definitely
    /// valid entries are returned immediately, connectivity-unknown entries are
    /// returned only when a sibling success can make them valid in the batch.
    pub(crate) fn host_valid_tile_modifications(
        &mut self,
        modifications: Vec<PositionedTileModification>,
        allow_entity_overlap: bool,
    ) -> Result<Vec<PositionedTileModification>> {
        let root = self.root.clone().context("persistent Rust World has no RustRoot tile modification service")?;
        let (geometry, topology, protected_ids) = {
            let storage = self.persistent_storage_mut()?;
            (storage.metadata.geometry, storage.metadata.topology, storage.metadata.protected_dungeon_ids.clone())
        };
        let mut success = Vec::new();
        let mut unknown = Vec::new();
        for requested in modifications {
            let Ok(position) = normalize_tile_position(geometry, topology, requested.position) else {
                continue;
            };
            if self.tile_is_protected(position, &protected_ids)? {
                continue;
            }
            match self.tile_modification_applicability(
                root.as_ref(),
                position,
                requested.modification,
                allow_entity_overlap,
            )? {
                TileModificationApplicability::Apply => success.push(requested),
                TileModificationApplicability::RetryAfterSibling => unknown.push(requested),
                TileModificationApplicability::Reject => {}
            }
        }
        if !success.is_empty() {
            success.extend(unknown);
        }
        Ok(success)
    }
}
