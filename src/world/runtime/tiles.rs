//! Authoritative tile access: sectors, protection, modification, damage and liquid collection.

use super::*;

impl RustWorldRuntime {
    pub fn sector(&mut self, position: SectorPos) -> Result<CompactSector> {
        self.ensure_sector_loaded(position)?;
        self.persistent_storage_mut()?
            .cache
            .get(position)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared from actor-owned cache"))
    }

    pub fn sector_tile_updates(&mut self, positions: &[SectorPos]) -> Result<Vec<PacketGroup>> {
        // Each sector is read right after it is loaded: a client window larger
        // than the sector cache would otherwise evict the first sectors before
        // their updates are built.
        self.preload_sectors(positions.iter().copied())?;
        let mut updates = Vec::with_capacity(positions.len());
        for position in positions {
            self.ensure_sector_loaded(*position)?;
            let geometry = self.persistent_storage_mut()?.metadata.geometry;
            // Vanilla's WorldStorage signals generated/loaded regions to the liquid
            // engine. Sector subscription is the corresponding W2 activation edge:
            // existing cave pools and sources become live when a client reaches them.
            let (origin, size) = geometry.sector_region(*position)?;
            self.activate_liquid_region(NoProcessingLimitRegion {
                x_min: origin.x,
                y_min: origin.y,
                x_max: origin.x.saturating_add(i32::try_from(size.x).context("sector liquid width exceeds i32")?),
                y_max: origin.y.saturating_add(i32::try_from(size.y).context("sector liquid height exceeds i32")?),
            });
            let storage = self.persistent_storage_mut()?;
            let sector = storage.cache.get(*position)
                .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared from actor-owned cache"))?;
            updates.push(rust_world::tile_array_update(sector, geometry)?);
        }
        Ok(updates)
    }

    pub fn set_tile(
        &mut self,
        sector_position: SectorPos,
        tile_index: u16,
        tile: DenseTile,
    ) -> Result<()> {
        self.ensure_sector_loaded(sector_position)?;
        let started = Instant::now();
        {
            let storage = self.persistent_storage_mut()?;
            storage
                .cache
                .get_mut(sector_position)
                .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared from actor-owned cache"))?
                .set_tile(tile_index, tile)?;
            storage.metadata.generation = storage.metadata.generation.saturating_add(1);
            storage.metadata_dirty = true;
        }
        self.metrics.record_tile_mutation();
        self.metrics.record_phase("tile_mutation", started.elapsed());
        Ok(())
    }

    pub fn set_dungeon_protected(
        &mut self,
        dungeon_id: u16,
        protected: bool,
    ) -> Result<ProtectionMutationResult> {
        if dungeon_id == u16::MAX {
            bail!("NoDungeonId 65535 cannot be protected");
        }
        let storage = self.persistent_storage_mut()?;
        let changed = if protected {
            storage.metadata.protected_dungeon_ids.insert(dungeon_id)
        } else {
            storage.metadata.protected_dungeon_ids.remove(&dungeon_id)
        };
        if changed {
            storage.metadata.generation = storage.metadata.generation.saturating_add(1);
            storage.metadata_dirty = true;
            persist_metadata(storage)?;
        }
        Ok(ProtectionMutationResult {
            world: storage.metadata.world_key.clone(),
            dungeon_id,
            protected,
            affected_tiles: 0,
            affected_sectors: 0,
        })
    }

    pub fn protect_region(
        &mut self,
        first: TilePos,
        second: TilePos,
        dungeon_id: u16,
    ) -> Result<(ProtectionMutationResult, Vec<CompactSector>)> {
        self.tag_region(first, second, dungeon_id, true)
    }

    /// WorldServer::setDungeonId over an inclusive tile region.
    pub(super) fn retag_region(&mut self, first: TilePos, second: TilePos, dungeon_id: u16) -> Result<Vec<CompactSector>> {
        Ok(self.tag_region(first, second, dungeon_id, false)?.1)
    }

    fn tag_region(
        &mut self,
        first: TilePos,
        second: TilePos,
        dungeon_id: u16,
        protect: bool,
    ) -> Result<(ProtectionMutationResult, Vec<CompactSector>)> {
        if protect && dungeon_id == u16::MAX {
            bail!("NoDungeonId 65535 cannot identify a protected region");
        }
        let (geometry, topology, world_key) = {
            let storage = self.persistent_storage_mut()?;
            (storage.metadata.geometry, storage.metadata.topology, storage.metadata.world_key.clone())
        };
        let positions = normalized_region_positions(geometry, topology, first, second)?;
        let mut by_sector = BTreeMap::<SectorPos, Vec<u16>>::new();
        for position in positions {
            let sector = WorldGeometry::tile_to_sector(position);
            let local = WorldGeometry::tile_offset_in_sector(position);
            let index = CompactSector::local_index(Vec2::new(i32::from(local.x), i32::from(local.y)))?;
            by_sector.entry(sector).or_default().push(index);
        }

        // Resolve every sector before mutating any tile. This keeps a load or
        // checksum failure from leaving a half-tagged protection region in the
        // actor-owned cache.
        for sector_position in by_sector.keys().copied().collect::<Vec<_>>() {
            self.ensure_sector_loaded(sector_position)?;
        }

        let mut affected_tiles = 0usize;
        let mut affected_sectors = Vec::new();
        for (sector_position, entries) in by_sector {
            let storage = self.persistent_storage_mut()?;
            let sector = storage.cache.get_mut(sector_position)
                .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared from actor-owned cache"))?;
            let mut changed = false;
            for index in entries {
                let mut tile = *sector.tile(index)?;
                if tile.dungeon_id != dungeon_id {
                    tile.dungeon_id = dungeon_id;
                    sector.set_tile(index, tile)?;
                    affected_tiles = affected_tiles.saturating_add(1);
                    changed = true;
                }
            }
            if changed {
                affected_sectors.push(sector.clone());
            }
        }
        let protected = {
            let storage = self.persistent_storage_mut()?;
            let protection_changed = protect && storage.metadata.protected_dungeon_ids.insert(dungeon_id);
            if affected_tiles > 0 || protection_changed {
                storage.metadata.generation = storage.metadata.generation.saturating_add(1);
                storage.metadata_dirty = true;
            }
            protect
        };
        Ok((ProtectionMutationResult {
            world: world_key,
            dungeon_id,
            protected,
            affected_tiles,
            affected_sectors: affected_sectors.len(),
        }, affected_sectors))
    }

    pub fn protection_at(&mut self, position: TilePos) -> Result<TileProtectionInfo> {
        let (position, world, protected_ids) = {
            let storage = self.persistent_storage_mut()?;
            let normalized = normalize_tile_position(storage.metadata.geometry, storage.metadata.topology, position)?;
            (normalized, storage.metadata.world_key.clone(), storage.metadata.protected_dungeon_ids.clone())
        };
        let sector_position = WorldGeometry::tile_to_sector(position);
        let local = WorldGeometry::tile_offset_in_sector(position);
        let index = CompactSector::local_index(Vec2::new(i32::from(local.x), i32::from(local.y)))?;
        self.ensure_sector_loaded(sector_position)?;
        let dungeon_id = self.persistent_storage_mut()?.cache.get(sector_position)
            .and_then(|sector| sector.tile(index).ok())
            .map(|tile| tile.dungeon_id)
            .context("Rust tile disappeared from actor-owned cache")?;
        Ok(TileProtectionInfo {
            world,
            position: [position.x, position.y],
            dungeon_id,
            protected: protected_ids.contains(&dungeon_id),
        })
    }

    /// Apply one protocol-747 `ModifyTileListPacket` with Vanilla's
    /// batch retry rule: placements that are valid except for connectivity are
    /// retried after any sibling placement succeeds, then returned in the
    /// `TileModificationFailurePacket` list if the batch makes no progress.
    pub fn modify_tiles(&mut self, request: ModifyTileList) -> Result<Vec<PositionedTileModification>> {
        self.modify_tiles_with(request, false)
    }

    /// `ignore_protection` = WorldServer::forceModifyTile.
    pub fn modify_tiles_with(
        &mut self,
        request: ModifyTileList,
        ignore_protection: bool,
    ) -> Result<Vec<PositionedTileModification>> {
        let root = self
            .root
            .clone()
            .context("persistent Rust World has no RustRoot tile modification service")?;
        let (geometry, topology, protected_ids) = {
            let storage = self.persistent_storage_mut()?;
            (
                storage.metadata.geometry,
                storage.metadata.topology,
                storage.metadata.protected_dungeon_ids.clone(),
            )
        };

        let mut failures = Vec::new();
        let mut pending = Vec::new();
        for requested in request.modifications {
            match normalize_tile_position(geometry, topology, requested.position) {
                Ok(position) => pending.push((requested, position)),
                Err(_) => failures.push(requested),
            }
        }

        let mut packets = Vec::new();
        let mut changed_positions = BTreeSet::new();
        let mut applied = 0usize;
        while !pending.is_empty() {
            let mut progress = false;
            let mut retry = Vec::new();
            for (requested, position) in pending {
                if !ignore_protection && self.tile_is_protected(position, &protected_ids)? {
                    failures.push(requested);
                    continue;
                }
                match self.tile_modification_applicability(
                    root.as_ref(),
                    position,
                    requested.modification,
                    request.allow_entity_overlap,
                )? {
                    TileModificationApplicability::Apply => {
                        let modification = requested.modification;
                        let (tile, liquid) = self.apply_tile_modification(
                            root.as_ref(),
                            position,
                            modification,
                        )?;
                        if matches!(modification, TileModification::PlaceLiquid { .. }) {
                            // doApplyTileModifications -> modifyLiquid -> setLiquid only
                            // queues TileLiquidUpdate; it does not queue a full TileUpdate.
                            packets.push(crate::world::tile_protocol::liquid_update(position, liquid));
                        } else {
                            packets.push(crate::world::tile_protocol::tile_update(position, tile, liquid)?);
                        }
                        changed_positions.insert(position);
                        // WorldServer::doApplyTileModifications wakes CellularLiquid
                        // after material, mod and liquid changes (but not paint).
                        if matches!(
                            modification,
                            TileModification::PlaceMaterial { .. }
                                | TileModification::PlaceMod { .. }
                                | TileModification::PlaceLiquid { .. }
                        ) {
                            self.activate_liquid_location(position);
                        }
                        applied = applied.saturating_add(1);
                        progress = true;
                    }
                    TileModificationApplicability::RetryAfterSibling => {
                        retry.push((requested, position));
                    }
                    TileModificationApplicability::Reject => failures.push(requested),
                }
            }
            if retry.is_empty() {
                break;
            }
            if !progress {
                failures.extend(retry.into_iter().map(|(requested, _)| requested));
                break;
            }
            pending = retry;
        }

        if applied > 0 {
            let storage = self.persistent_storage_mut()?;
            storage.metadata.generation = storage.metadata.generation.saturating_add(1);
            storage.metadata_dirty = true;
            for _ in 0..applied {
                self.metrics.record_tile_mutation();
            }
            self.enqueue_packets_to_all(packets);
            self.check_tile_entity_breaks(&changed_positions)?;
        }
        Ok(failures)
    }

    /// Drain liquid exactly like Vanilla `WorldServer::collectLiquid`: partial
    /// tiles are only committed after a complete bucket unit is accumulated.
    pub fn collect_liquid(&mut self, request: CollectLiquid) -> Result<ItemDescriptor> {
        let root = self
            .root
            .clone()
            .context("persistent Rust World has no RustRoot liquid collection service")?;
        if request.liquid_id == EMPTY_LIQUID_ID || root.gameplay().liquid(request.liquid_id).is_none() {
            return Ok(ItemDescriptor::empty());
        }
        let bucket_size = root
            .assets()
            .read_json("/items/defaultParameters.config")?
            .pointer("/liquidItems/bucketSize")
            .and_then(serde_json::Value::as_f64)
            .map(|value| value as f32)
            .context("/items/defaultParameters.config:liquidItems.bucketSize must be numeric")?;
        if !bucket_size.is_finite() || bucket_size <= 0.0 {
            bail!("liquid bucket size must be finite and positive");
        }

        let (geometry, topology, protected_ids) = {
            let storage = self.persistent_storage_mut()?;
            (
                storage.metadata.geometry,
                storage.metadata.topology,
                storage.metadata.protected_dungeon_ids.clone(),
            )
        };
        let mut drained_units = 0u64;
        let mut next_unit = bucket_size;
        // Vanilla stores ServerTile pointers here and drains each tile's *live*
        // remaining level only after a complete bucket has been assembled. Keep
        // positions rather than captured amounts so duplicate/source requests
        // retain the same semantics.
        let mut maybe_drain = Vec::<TilePos>::new();
        let mut changed = BTreeSet::new();
        let mut liquid_updates = BTreeSet::new();

        for raw_position in request.positions {
            let Ok(position) = normalize_tile_position(geometry, topology, raw_position) else {
                continue;
            };
            if self.tile_is_protected(position, &protected_ids)? {
                continue;
            }
            let Some(liquid) = self.liquid_at(position)? else {
                continue;
            };
            if liquid.liquid_id != request.liquid_id {
                continue;
            }

            // WorldServer::collectLiquid always corrects prediction and wakes
            // every matching tile, even if no complete bucket is produced.
            liquid_updates.insert(position);
            self.activate_liquid_location(position);

            if liquid.level >= next_unit {
                let amount = next_unit;
                self.take_liquid(position, amount)?;
                if !liquid.source && amount > 0.0 { changed.insert(position); }
                next_unit = bucket_size;
                drained_units = drained_units.saturating_add(1);

                for previous in maybe_drain.drain(..) {
                    if let Some(previous_liquid) = self.liquid_at(previous)? {
                        let amount = previous_liquid.level.max(0.0);
                        self.take_liquid(previous, amount)?;
                        if !previous_liquid.source && amount > 0.0 { changed.insert(previous); }
                    }
                }
            }

            // Re-read after take(). Endless source cells remain full here, which
            // is a subtle but observable Vanilla behavior.
            if let Some(current) = self.liquid_at(position)? {
                if current.level > 0.0 {
                    next_unit -= current.level;
                    maybe_drain.push(position);
                }
            }
        }

        if !liquid_updates.is_empty() {
            let mut packets = Vec::with_capacity(liquid_updates.len());
            for position in liquid_updates {
                let liquid = self.liquid_at(position)?;
                packets.push((position, crate::world::tile_protocol::liquid_update(position, liquid)));
            }
            self.enqueue_tile_packets(packets);
        }
        if !changed.is_empty() {
            let storage = self.persistent_storage_mut()?;
            storage.metadata.generation = storage.metadata.generation.saturating_add(1);
            storage.metadata_dirty = true;
            for _ in &changed { self.metrics.record_tile_mutation(); }
        }
        if drained_units == 0 {
            return Ok(ItemDescriptor::empty());
        }

        let definition = root
            .gameplay()
            .liquid(request.liquid_id)
            .context("validated liquid definition disappeared")?;
        if definition.item_drop.name().is_empty() || definition.item_drop.count == 0 {
            return Ok(ItemDescriptor::empty());
        }
        let mut descriptor = definition.item_drop.clone();
        descriptor.count = descriptor.count.saturating_mul(drained_units);
        tracing::debug!(
            liquid = request.liquid_id,
            drained_units,
            item = %descriptor.name(),
            count = descriptor.count,
            "WorldServer-style liquid collection produced item descriptor"
        );
        Ok(descriptor)
    }

    pub fn damage_tiles(&mut self, request: DamageTileGroup) -> Result<Vec<TileDamageResult>> {
        let root = self.root.clone().context("persistent Rust World has no RustRoot damage service")?;
        let (geometry, topology, protected_ids) = {
            let storage = self.persistent_storage_mut()?;
            (storage.metadata.geometry, storage.metadata.topology, storage.metadata.protected_dungeon_ids.clone())
        };
        let mut positions = BTreeSet::new();
        for position in request.positions {
            if let Ok(position) = normalize_tile_position(geometry, topology, position) {
                positions.insert(position);
            }
        }
        // Snapshot rootSource before entity damage. Vanilla keeps the live
        // ServerTile root until the broken TileEntity is reaped after this
        // request, so even penetrating damage does not hit a rooted foreground
        // material through the entity in the same call.
        let mut rooted_at_entry = BTreeSet::new();
        let mut intercepted = BTreeSet::new();
        if request.layer == TileLayer::Foreground {
            for position in positions.iter().copied() {
                if self.root_source(position)?.is_some() { rooted_at_entry.insert(position); }
            }
            intercepted = self.damage_tile_entities(
                &positions,
                request.source_position,
                request.damage,
                &protected_ids,
            )?;
            if request.damage.damage_type != TileDamageType::Explosive {
                positions.retain(|position| !intercepted.contains(position));
            }
        }
        let sector_positions = positions.iter().copied()
            .map(WorldGeometry::tile_to_sector)
            .collect::<BTreeSet<_>>();
        for sector_position in sector_positions { self.ensure_sector_loaded(sector_position)?; }

        let mut outcomes = Vec::new();
        let mut mutated = false;
        let mut newly_active = BTreeSet::new();
        for position in positions {
            let sector_position = WorldGeometry::tile_to_sector(position);
            let local = WorldGeometry::tile_offset_in_sector(position);
            let index = CompactSector::local_index(Vec2::new(i32::from(local.x), i32::from(local.y)))?;
            let preview_tile = self.tile_and_liquid(position)?.0;
            let material = tile_damage_runtime::layer_material(preview_tile, request.layer);
            if material == crate::root::EMPTY_MATERIAL_ID { continue; }
            // WorldServer::damageTiles: a real foreground material with a live
            // rootSource is never damaged directly. Penetrating merely permits
            // reaching the block phase; the rootSource guard still applies.
            if request.layer == TileLayer::Foreground && rooted_at_entry.contains(&position) {
                let root_source = self.tile_entity_roots.get(&position).copied();
                let plant_entity = root_source.and_then(|root_position| self.plant_by_root.get(&root_position).copied());
                let object_entity = root_source.and_then(|root_position| self.object_by_root.get(&root_position).copied());
                let plant_ephemeral = plant_entity.is_some_and(|entity_id| self.plant_ephemeral.contains(&entity_id));
                tracing::trace!(
                    x = position.x,
                    y = position.y,
                    foreground_material = preview_tile.foreground_material,
                    foreground_mod = preview_tile.foreground_mod,
                    root_source = ?root_source,
                    plant_entity = ?plant_entity,
                    plant_ephemeral,
                    object_entity = ?object_entity,
                    intercepted = intercepted.contains(&position),
                    damage_type = ?request.damage.damage_type,
                    damage_amount = request.damage.amount,
                    "DamageTileGroup: rooted foreground was routed to TileEntity; ordinary block damage suppressed"
                );
                continue;
            }
            let trace_root_source = self.tile_entity_roots.get(&position).copied();
            let storage = self.persistent_storage_mut()?;
            let sector = storage.cache.get_mut(sector_position)
                .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared from actor-owned cache"))?;
            let tile = *sector.tile(index)?;

            let protected = protected_ids.contains(&tile.dungeon_id)
                || material >= FIRST_META_MATERIAL_ID
                || request.damage.damage_type == TileDamageType::Protected;
            let mut status = match request.layer {
                TileLayer::Foreground => sector.foreground_damage(index),
                TileLayer::Background => sector.background_damage(index),
            }.unwrap_or_else(TileDamageState::healthy);
            let damage_type = if protected { TileDamageType::Protected } else { request.damage.damage_type };
            let Some(profile) = tile_damage_runtime::damage_profile(&root, tile, request.layer, damage_type)? else {
                continue;
            };
            let mut damage = request.damage;
            damage.damage_type = damage_type;
            let previous = status;
            status.apply_damage(profile, request.source_position, damage);
            let layer_mod = tile_damage_runtime::layer_mod(tile, request.layer);
            let mod_definition = root.mod_definition(layer_mod);
            tracing::trace!(
                x = position.x,
                y = position.y,
                layer = ?request.layer,
                foreground_material = tile.foreground_material,
                foreground_mod = tile.foreground_mod,
                selected_material = material,
                selected_mod = layer_mod,
                mod_breaks_with_tile = mod_definition.map(|definition| definition.breaks_with_tile),
                mod_total_health = mod_definition.map(|definition| definition.damage.total_health()),
                profile_total_health = profile.total_health(),
                profile_damage_factor = profile.damage_factor(damage_type),
                root_source = ?trace_root_source,
                entity_intercepted = intercepted.contains(&position),
                protected,
                damage_type = ?damage_type,
                damage_amount = damage.amount,
                damage_before = previous.damage_percentage,
                damage_after = status.damage_percentage,
                dead_after = status.is_dead(),
                "DamageTileGroup: material damage result"
            );
            match request.layer {
                TileLayer::Foreground => sector.set_foreground_damage(index, (!status.is_healthy()).then_some(status))?,
                TileLayer::Background => sector.set_background_damage(index, (!status.is_healthy()).then_some(status))?,
            }
            if status.is_damaged() { newly_active.insert(position); }
            mutated |= status != previous;
            outcomes.push(TileDamageResult {
                position,
                layer: request.layer,
                status,
                tile,
                liquid: sector.liquid(index),
                protected,
                // Vanilla destroys dead blocks in updateDamagedBlocks, not in
                // the request handler. The cracking state is therefore sent
                // now and the TileUpdate follows from the World tick.
                broken: false,
            });
        }
        if mutated || !newly_active.is_empty() {
            {
                let storage = self.persistent_storage_mut()?;
                storage.metadata.active_damaged_blocks.extend(newly_active);
                storage.metadata.generation = storage.metadata.generation.saturating_add(1);
                storage.metadata_dirty = true;
            }
            for _ in 0..outcomes.len() { self.metrics.record_tile_mutation(); }
        }
        Ok(outcomes)
    }

    pub(super) fn update_damaged_blocks(&mut self, dt: f32) -> Result<()> {
        if !dt.is_finite() || dt <= 0.0 { return Ok(()); }
        let positions = self.persistent_storage_mut()?.metadata.active_damaged_blocks
            .iter().copied().collect::<Vec<_>>();
        if positions.is_empty() { return Ok(()); }
        let root = self.root.clone().context("persistent Rust World has no RustRoot damage service")?;

        let mut packets = Vec::new();
        let mut generated_drops = Vec::<(crate::root::ItemDescriptor, Vec2<f32>)>::new();
        let mut completed = BTreeSet::new();
        let mut support_changed = BTreeSet::new();
        let mut liquid_wake_positions = BTreeSet::new();
        let mut any_mutation = false;

        for position in positions {
            let sector_position = WorldGeometry::tile_to_sector(position);
            self.ensure_sector_loaded(sector_position)?;
            let local = WorldGeometry::tile_offset_in_sector(position);
            let index = CompactSector::local_index(Vec2::new(i32::from(local.x), i32::from(local.y)))?;
            let mut position_active = false;
            let mut layer_results = Vec::new();
            {
                let storage = self.persistent_storage_mut()?;
                let sector = storage.cache.get_mut(sector_position)
                    .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared during damage recovery"))?;
                let mut tile = *sector.tile(index)?;
                let liquid = sector.liquid(index);

                for layer in [TileLayer::Foreground, TileLayer::Background] {
                    let mut status = match layer {
                        TileLayer::Foreground => sector.foreground_damage(index),
                        TileLayer::Background => sector.background_damage(index),
                    }.unwrap_or_else(TileDamageState::healthy);
                    if status.is_dead() {
                        let damage_type = TileDamageType::from_u8(status.damage_type)?;
                        let destroyed = tile_damage_runtime::destroy_layer(
                            &root,
                            &mut tile,
                            layer,
                            status.harvested,
                            damage_type != TileDamageType::Explosive,
                        )?;
                        for descriptor in destroyed.drops {
                            generated_drops.push((
                                descriptor,
                                Vec2::new(position.x as f32 + 0.5, position.y as f32 + 0.5),
                            ));
                        }
                        status = TileDamageState::healthy();
                        match layer {
                            TileLayer::Foreground => sector.set_foreground_damage(index, None)?,
                            TileLayer::Background => sector.set_background_damage(index, None)?,
                        }
                        sector.set_tile(index, tile)?;
                        liquid_wake_positions.insert(position);
                        if layer == TileLayer::Foreground { support_changed.insert(position); }
                        layer_results.push(TileDamageResult {
                            position,
                            layer,
                            status,
                            tile,
                            liquid,
                            protected: false,
                            broken: true,
                        });
                        any_mutation = true;
                    } else if status.is_damaged() {
                        let damage_type = TileDamageType::from_u8(status.damage_type)?;
                        if let Some(profile) = tile_damage_runtime::damage_profile(&root, tile, layer, damage_type)? {
                            status.recover(profile, dt);
                        } else {
                            status = TileDamageState::healthy();
                        }
                        match layer {
                            TileLayer::Foreground => sector.set_foreground_damage(index, (!status.is_healthy()).then_some(status))?,
                            TileLayer::Background => sector.set_background_damage(index, (!status.is_healthy()).then_some(status))?,
                        }
                        position_active |= status.is_damaged();
                        layer_results.push(TileDamageResult {
                            position,
                            layer,
                            status,
                            tile,
                            liquid,
                            protected: false,
                            broken: false,
                        });
                        any_mutation = true;
                    }
                }
            }
            if !position_active { completed.insert(position); }
            for result in layer_results { packets.extend(result.packets()?); }
        }

        let mut drops_changed=false;
        for (descriptor,position) in generated_drops {
            match self.spawn_randomized_item_drop_inner(&descriptor,position,false) {
                Ok(id)=>drops_changed |= id.is_some(),
                Err(error)=>{if drops_changed {self.refresh_all_entity_interests()?;}return Err(error);},
            }
        }
        if drops_changed {self.refresh_all_entity_interests()?;}
        if !completed.is_empty() || any_mutation {
            let storage = self.persistent_storage_mut()?;
            for position in completed { storage.metadata.active_damaged_blocks.remove(&position); }
            storage.metadata.generation = storage.metadata.generation.saturating_add(1);
            storage.metadata_dirty = true;
        }
        self.enqueue_packets_to_all(packets);
        if !support_changed.is_empty() { self.check_tile_entity_breaks(&support_changed)?; }
        // WorldServer::destroyBlock() wakes CellularLiquid for every destroyed
        // foreground/background block. This is what lets an adjacent pool flow
        // into a freshly mined cavity without polling surrounding terrain.
        for position in liquid_wake_positions {
            self.activate_liquid_location(position);
        }
        Ok(())
    }

    pub(super) fn tile_modification_applicability(
        &mut self,
        root: &RustRoot,
        position: TilePos,
        modification: TileModification,
        allow_entity_overlap: bool,
    ) -> Result<TileModificationApplicability> {
        let tile = self.tile_and_liquid(position)?.0;
        let world = std::cell::RefCell::new(self);
        crate::world::tile_rules::applicability(root.gameplay(), position, &tile, modification,
            || {
                let mut world = world.borrow_mut();
                Ok(crate::world::tile_rules::TileOccupants {
                    tile_entity: world.entity_occupies_tile(position)?,
                    creature: !allow_entity_overlap && world.creature_occupies_tile(position),
                })
            },
            |neighbor| Ok(world.borrow_mut().tile_and_liquid(neighbor).ok().map(|(tile, _)| tile)))
    }

    /// `EntityMap::spaceIsOccupied` for the creatures this World is master
    /// of. A Player's client checks its own body before it sends an edit, and
    /// knows its pose better than the server.
    fn creature_occupies_tile(&self, position: TilePos) -> bool {
        let Some(geometry) = self.storage.as_ref().map(|storage| storage.metadata.geometry) else { return false };
        self.server_entities.entities().filter(|entity| entity.creature.is_some()).any(|entity| {
            let [x0, y0, x1, y1] = entity.movement.collision_bounds;
            let at = entity.transform.position;
            let x = geometry.diff_f32(at.x, position.x as f32);
            let y = at.y - position.y as f32;
            x + x0 < 1.0 && x + x1 > 0.0 && y + y0 < 1.0 && y + y1 > 0.0
        })
    }

    pub(super) fn entity_occupies_tile(&mut self, position: TilePos) -> Result<bool> {
        self.entity_occupies_tile_except(position, None)
    }

    pub(super) fn entity_occupies_tile_except(
        &mut self,
        position: TilePos,
        excluded_object: Option<u64>,
    ) -> Result<bool> {
        self.entity_occupies_tile_with_ephemeral_except(position, excluded_object, false)
    }

    pub(super) fn entity_occupies_tile_with_ephemeral_except(
        &mut self,
        position: TilePos,
        excluded_object: Option<u64>,
        include_ephemeral: bool,
    ) -> Result<bool> {
        let (geometry, topology) = {
            let storage = self.persistent_storage_mut()?;
            (storage.metadata.geometry, storage.metadata.topology)
        };
        let position = normalize_tile_position(geometry, topology, position)?;
        if self.plant_by_space.get(&position).is_some_and(|entity_ids| {
            entity_ids.iter().any(|entity_id| include_ephemeral || !self.plant_ephemeral.contains(entity_id))
        }) {
            return Ok(true);
        }
        if self.object_by_space.get(&position).is_some_and(|object_id| Some(*object_id) != excluded_object) {
            return Ok(true);
        }
        if self.container_by_space.contains_key(&position) { return Ok(true); }
        Ok(false)
    }

    pub(super) fn apply_tile_modification(
        &mut self,
        root: &RustRoot,
        position: TilePos,
        modification: TileModification,
    ) -> Result<(DenseTile, Option<LiquidState>)> {
        let sector_position = WorldGeometry::tile_to_sector(position);
        self.ensure_sector_loaded(sector_position)?;
        let local = WorldGeometry::tile_offset_in_sector(position);
        let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
        let storage = self.persistent_storage_mut()?;
        let sector = storage.cache.get_mut(sector_position)
            .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared during tile modification"))?;
        let mut tile = *sector.tile(index)?;
        let mut liquid = sector.liquid(index);
        crate::world::tile_rules::apply(root.gameplay(), &mut tile, &mut liquid, modification)?;
        sector.set_tile(index, tile)?;
        sector.set_liquid(index, liquid)?;
        Ok((*sector.tile(index)?, sector.liquid(index)))
    }

    pub(super) fn tile_is_protected(&mut self, position: TilePos, protected_ids: &BTreeSet<u16>) -> Result<bool> {
        Ok(protected_ids.contains(&self.tile_and_liquid(position)?.0.dungeon_id))
    }

    pub(super) fn tile_and_liquid(&mut self, position: TilePos) -> Result<(DenseTile, Option<LiquidState>)> {
        let (geometry, topology) = {
            let storage = self.persistent_storage_mut()?;
            (storage.metadata.geometry, storage.metadata.topology)
        };
        let position = normalize_tile_position(geometry, topology, position)?;
        let sector_position = WorldGeometry::tile_to_sector(position);
        self.ensure_sector_loaded(sector_position)?;
        let local = WorldGeometry::tile_offset_in_sector(position);
        let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
        let sector = self.persistent_storage_mut()?.cache.get(sector_position)
            .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared during tile lookup"))?;
        Ok((*sector.tile(index)?, sector.liquid(index)))
    }

    pub(super) fn liquid_at(&mut self, position: TilePos) -> Result<Option<LiquidState>> {
        Ok(self.tile_and_liquid(position)?.1)
    }

    pub(super) fn take_liquid(&mut self, position: TilePos, amount: f32) -> Result<()> {
        if amount <= 0.0 {
            return Ok(());
        }
        let sector_position = WorldGeometry::tile_to_sector(position);
        self.ensure_sector_loaded(sector_position)?;
        let local = WorldGeometry::tile_offset_in_sector(position);
        let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
        let sector = self.persistent_storage_mut()?.cache.get_mut(sector_position)
            .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared during liquid collection"))?;
        let Some(mut liquid) = sector.liquid(index) else {
            return Ok(());
        };
        if liquid.source {
            return Ok(());
        }
        liquid.level = (liquid.level - amount).max(0.0);
        if liquid.level <= 0.0 {
            liquid.liquid_id = EMPTY_LIQUID_ID;
            liquid.pressure = 0.0;
        }
        sector.set_liquid(index, (!liquid.is_empty()).then_some(liquid))
    }
}
