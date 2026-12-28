//! TileEntity root ownership, break checks and tile-entity damage routing.

use super::*;

impl RustWorldRuntime {
    /// Event-driven equivalent of `WorldServer::checkEntityBreaks` for the
    /// currently authoritative Object / Plant families. The support index is
    /// distinct from ServerTile::rootSource because Vanilla deliberately omits
    /// ephemeral TileEntity roots while still checking those entities when a
    /// nearby support tile changes.
    pub(super) fn check_tile_entity_breaks(&mut self, changed: &BTreeSet<TilePos>) -> Result<()> {
        if changed.is_empty() { return Ok(()); }

        let plant_ids = changed
            .iter()
            .filter_map(|position| self.plant_by_support.get(position))
            .flat_map(|ids| ids.iter().copied())
            .collect::<BTreeSet<_>>();
        let mut plants_to_break = BTreeMap::<i32, bool>::new();
        for entity_id in plant_ids {
            let Some(state) = self.plants.get(&entity_id) else { continue; };
            let tile_position = state.tile_position;
            let root_spaces = state.authority.roots.clone();
            let occupied_spaces = state.authority.spaces.clone();
            let state_falls = state.authority.falls_when_dead;
            // Plant::checkBroken: missing roots fell a tree (`fallsWhenDead`)
            // and break anything else; an occupied space always breaks.
            let mut unrooted = false;
            for relative in root_spaces.iter().copied() {
                let pos = TilePos::new(tile_position.x.saturating_add(relative.x), tile_position.y.saturating_add(relative.y));
                if !is_connectable_material(self.tile_and_liquid(pos)?.0.foreground_material) {
                    unrooted = true;
                    break;
                }
            }
            if unrooted {
                plants_to_break.insert(entity_id, state_falls);
                continue;
            }
            for relative in occupied_spaces.iter().copied() {
                let pos = TilePos::new(tile_position.x.saturating_add(relative.x), tile_position.y.saturating_add(relative.y));
                if self.tile_and_liquid(pos)?.0.foreground_material != EMPTY_MATERIAL_ID {
                    plants_to_break.insert(entity_id, false);
                    break;
                }
            }
        }
        for (entity_id, falls) in plants_to_break {
            let Some(tile_position) = self.plants.get(&entity_id).map(|state| state.tile_position) else { continue };
            if falls { self.break_plant(entity_id, tile_position, Vec2::new(tile_position.x as f32, tile_position.y as f32))?; }
            else { self.destroy_plant(entity_id)?; }
        }

        // WorldServer::checkEntityBreaks queries nearby TileEntities and calls
        // checkBroken regardless of whether an Object publishes rootSource. The
        // support index gives us the same changed-tile dependency without an
        // O(all Objects) query or a per-tick anchor scan.
        if let Some(service) = self.objects.clone() {
            let object_ids = changed
                .iter()
                .filter_map(|position| self.object_by_support.get(position))
                .flat_map(|ids| ids.iter().copied())
                .collect::<BTreeSet<_>>();
            for object_id in object_ids {
                let Some(state) = service.get(object_id) else { continue; };
                if !state.unbreakable && !self.object_anchors_valid(&state)? {
                    self.break_object(state.id, false)?;
                }
            }
        }
        self.check_container_breaks(changed)?;
        Ok(())
    }

    pub(super) fn root_source(&mut self, position: TilePos) -> Result<Option<TilePos>> {
        let (geometry, topology) = {
            let storage = self.persistent_storage_mut()?;
            (storage.metadata.geometry, storage.metadata.topology)
        };
        let position = normalize_tile_position(geometry, topology, position)?;
        // Vanilla has one live ServerTile::rootSource authority maintained by
        // updateTileEntityTiles(). CompactSector roots are persistence backing,
        // never an independent fallback: trusting an old sparse root here can
        // resurrect ownership for an entity that no longer exists.
        Ok(self.tile_entity_roots.get(&position).copied())
    }

    pub(super) fn set_root_source(&mut self, position: TilePos, root: Option<TilePos>) -> Result<()> {
        let (geometry, topology) = {
            let storage = self.persistent_storage_mut()?;
            (storage.metadata.geometry, storage.metadata.topology)
        };
        let position = normalize_tile_position(geometry, topology, position)?;
        match root {
            Some(root) => { self.tile_entity_roots.insert(position, root); }
            None => { self.tile_entity_roots.remove(&position); }
        }
        let sector_position = WorldGeometry::tile_to_sector(position);
        let loaded = self.persistent_storage_mut()?.cache.contains(sector_position);
        if !loaded { return Ok(()); }
        let local = WorldGeometry::tile_offset_in_sector(position);
        let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
        let sector = self.persistent_storage_mut()?.cache.get_mut(sector_position)
            .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared during rootSource mutation"))?;
        sector.set_root(index, root.map(|root| TileRoot { x: root.x, y: root.y }))?;
        Ok(())
    }

    /// Rebuild transient TileEntity lookup and persistent ServerTile rootSource
    /// from authoritative Plants / Objects. Mirrors
    /// `WorldServer::updateTileEntityTiles`: material spaces are registered
    /// first, and ephemeral TileEntities do not publish roots.
    pub(super) fn rebuild_tile_entity_roots(&mut self) -> Result<()> {
        self.plant_by_root.clear();
        self.plant_by_space.clear();
        self.plant_by_support.clear();
        self.plant_ephemeral.clear();
        self.object_by_root.clear();
        self.object_by_space.clear();
        self.object_by_support.clear();
        self.container_by_space.clear();
        self.tile_entity_roots.clear();
        self.gameplay_object_spatial.clear();
        self.gameplay_object_environment.clear();
        self.gameplay_object_revision = self.gameplay_object_revision.wrapping_add(1);

        let plants = self.plants.iter().map(|(entity_id, state)| (
            *entity_id,
            state.tile_position,
            state.authority.roots.clone(),
            state.authority.spaces.clone(),
            state.authority.ephemeral,
        )).collect::<Vec<_>>();
        for (entity_id, tile_position, roots, spaces, ephemeral) in plants {
            self.register_plant_roots(entity_id, tile_position, roots, spaces, ephemeral)?;
        }

        let objects = self.objects.as_ref().map(|service| service.list()).unwrap_or_default();
        for state in objects {
            let root = TilePos::new(state.position[0], state.position[1]);
            self.object_by_root.insert(root, state.id);
            self.register_object_gameplay(&state)?;
            for position in state.occupied_tiles() { self.object_by_space.insert(position, state.id); }
            for (position, _anchor) in state.anchor_tiles() {
                self.object_by_support.entry(position).or_default().insert(state.id);
            }
            self.install_tile_entity_tiles(&state)?;
        }
        self.container_roots.clear();
        self.container_by_support.clear();
        self.container_tile_entities.clear();
        let containers = self.containers.as_ref().map(|service| service.list()).unwrap_or_default();
        for state in containers {
            self.register_container_tile_entity(state.id, state.position)?;
        }
        // Rebuilding stored tiles is not a change clients must be told about:
        // sectors they request already carry these tiles.
        if self.attached_clients.is_empty() { self.pending_tile_updates.clear(); }
        Ok(())
    }

    pub(super) fn damage_tile_entities(
        &mut self,
        positions: &BTreeSet<TilePos>,
        source_position: Vec2<f32>,
        damage: crate::world::tile_protocol::TileDamage,
        protected_ids: &BTreeSet<u16>,
    ) -> Result<BTreeSet<TilePos>> {
        let mut intercepted = BTreeSet::new();
        let mut plant_hits = BTreeMap::<i32, (crate::world::tile_protocol::TileDamage, Option<TilePos>)>::new();
        let mut object_hits = BTreeMap::<u64, crate::world::tile_protocol::TileDamage>::new();
        let mut container_hits = BTreeMap::<u64, crate::world::tile_protocol::TileDamage>::new();
        for position in positions.iter().copied() {
            let mut effective_damage = damage;
            if protected_ids.contains(&self.tile_and_liquid(position)?.0.dungeon_id) {
                effective_damage.damage_type = TileDamageType::Protected;
            }
            if let Some(root_position) = self.root_source(position)? {
                if let Some(entity_id) = self.plant_by_root.get(&root_position).copied() {
                    plant_hits.entry(entity_id).or_insert((effective_damage, Some(root_position)));
                    intercepted.insert(position);
                    continue;
                }
                if let Some(object_id) = self.object_by_root.get(&root_position).copied() {
                    object_hits.entry(object_id).or_insert(effective_damage);
                    intercepted.insert(position);
                    continue;
                }
            } else {
                let plant_ids = self.plant_by_space.get(&position).cloned().unwrap_or_default();
                if !plant_ids.is_empty() {
                    for entity_id in plant_ids {
                        plant_hits.entry(entity_id).or_insert((effective_damage, None));
                    }
                    intercepted.insert(position);
                    continue;
                }
                if let Some(object_id) = self.object_by_space.get(&position).copied() {
                    object_hits.entry(object_id).or_insert(effective_damage);
                    intercepted.insert(position);
                } else if let Some(container_id) = self.container_by_space.get(&position).copied() {
                    container_hits.entry(container_id).or_insert(effective_damage);
                    intercepted.insert(position);
                }
            }
        }

        let mut destroyed = Vec::new();
        let mut struck = Vec::new();
        let geometry = self.geometry();
        for (entity_id, (damage, root_position)) in plant_hits {
            let Some(state) = self.plants.get_mut(&entity_id) else { continue; };
            // WorldServer::damageTiles hands the Plant its own spaces among the
            // damaged positions (plus the rootSource tile);
            // Plant::baseDamagePosition then prefers a structural space.
            let tile = state.tile_position;
            let world = |space: &TilePos| TilePos::new(geometry.xwrap_i32(tile.x.saturating_add(space.x)), tile.y.saturating_add(space.y));
            let struck_at = |position: &TilePos| positions.contains(position) || root_position == Some(*position);
            let mut base = state.authority.spaces.iter().map(world).filter(struck_at).min().unwrap_or(tile);
            for piece in state.authority.pieces.iter().filter(|piece| piece.structural) {
                for position in piece.spaces.iter().map(world).filter(struck_at) {
                    if (base.y < position.y) == state.authority.ceiling { base = position; }
                }
            }
            state.damage_x = geometry.diff_f32(base.x as f32, tile.x as f32);
            state.damage_y = (base.y - tile.y) as f32;
            state.damage_events = state.damage_events.wrapping_add(1);
            // Plant::damageTiles does not consult Plant::damagable(). The
            // `destructable` drop-config flag is queried by higher-level damage
            // callers, but WorldServer::damageTiles invokes TileEntity damage
            // directly. Gating here leaves rootSource occupied forever.
            let factor = state.authority.damage_factors.get(&(damage.damage_type as u8)).copied().unwrap_or(0.0);
            let health = state.authority.damage_total_health;
            // Direct EntityTileDamageStatus semantics: zero totalHealth is not
            // rejected and therefore follows IEEE floating-point division.
            let delta = factor * damage.amount / health;
            state.damage_percentage = (state.damage_percentage + delta).min(1.0);
            state.harvested = damage.harvest_level >= state.authority.damage_required_harvest_level;
            state.damage_type = damage.damage_type;
            if delta > 0.0 {
                state.damage_effect_time = state.authority.damage_maximum_effect_time;
            }
            let dead = state.damage_percentage >= 1.0 && state.damage_type != TileDamageType::Protected;
            tracing::trace!(
                entity_type = "Plant",
                entity_id,
                tile_position = ?state.tile_position,
                ephemeral = state.authority.ephemeral,
                spaces = ?state.authority.spaces,
                roots = ?state.authority.roots,
                damage_type = ?damage.damage_type,
                damage_amount = damage.amount,
                damage_delta = delta,
                damage_after = state.damage_percentage,
                harvested = state.harvested,
                broken = dead,
                "DamageTileGroup: TileEntity damage result"
            );
            if dead {
                if state.authority.falls_when_dead {
                    // EntityTileDamageStatus::reset, then breakAtPosition.
                    state.damage_percentage = 0.0;
                    state.damage_effect_time = 0.0;
                    state.harvested = false;
                }
                destroyed.push((entity_id, base, state.authority.falls_when_dead));
            } else {
                struck.push(entity_id);
                if state.damage_percentage > 0.0 { self.damaged_plants.insert(entity_id); }
            }
        }
        self.publish_plant_states(&struck, false, true)?;
        for (entity_id, position, falls) in destroyed {
            self.damaged_plants.remove(&entity_id);
            if falls { self.break_plant(entity_id, position, source_position)?; }
            else { self.destroy_plant(entity_id)?; }
        }

        if let Some(service) = self.objects.clone() {
            let mut broken = Vec::new();
            for (object_id, damage) in object_hits {
                let before = service.get(object_id);
                // StarFarmableObject::damageTiles harvests first for the
                // Manipulator-style Plantish/Blockish/Beamish modes. Only if
                // harvest is unavailable does base Object tile damage run.
                if before.as_ref().is_some_and(|state| state.kind == crate::item::ObjectAuthorityKind::Farmable)
                    && matches!(damage.damage_type, TileDamageType::Plantish | TileDamageType::Blockish | TileDamageType::Beamish)
                {
                    if let Some(entity_id) = before.as_ref().and_then(|state| state.entity_id) {
                        if self.harvest_object(entity_id)? {
                            tracing::trace!(
                                entity_type = "FarmableObject", object_id, entity_id,
                                damage_type = ?damage.damage_type,
                                "DamageTileGroup: FarmableObject harvested before base Object damage"
                            );
                            continue;
                        }
                    }
                }
                let before_spaces = before
                    .as_ref()
                    .map(|state| state.occupied_tiles().collect::<Vec<_>>());
                let before_roots = before
                    .as_ref()
                    .map(|state| state.root_tiles().collect::<Vec<_>>());
                let result = service.damage_tiles(object_id, damage)?;
                let after = service.get(object_id);
                tracing::trace!(
                    entity_type = "Object",
                    object_id,
                    object_name = before.as_ref().map(|state| state.object_name.as_ref()).unwrap_or("<missing>"),
                    tile_position = ?before.as_ref().map(|state| state.position),
                    spaces = ?before_spaces,
                    roots = ?before_roots,
                    damage_type = ?damage.damage_type,
                    damage_amount = damage.amount,
                    damage_before = ?before.as_ref().map(|state| state.tile_damage_state.damage_percentage),
                    damage_after = ?after.as_ref().map(|state| state.tile_damage_state.damage_percentage),
                    changed = result.changed,
                    broken = result.broken,
                    "DamageTileGroup: TileEntity damage result"
                );
                if result.broken {
                    broken.push(object_id);
                } else if result.changed {
                    self.damaged_objects.insert(object_id);
                }
            }
            for object_id in broken { self.break_object(object_id, false)?; }
        }
        self.damage_container_tile_entities(container_hits)?;
        Ok(intercepted)
    }
}
