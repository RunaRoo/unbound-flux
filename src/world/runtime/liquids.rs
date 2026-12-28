//! CellularLiquid World adapter: wake scheduling, engine cell callbacks and the liquid tick.

use super::*;

impl RustWorldRuntime {
    /// Wake CellularLiquid and the FallingBlocksAgent. Vanilla WorldServer
    /// visits both at exactly the same tile-change sites.
    pub(super) fn activate_liquid_location(&mut self, position: TilePos) {
        let position = self.liquid_unique_location(position);
        if let Some(engine) = self.liquid_engine.as_mut() {
            engine.visit_location(position);
        }
        if let Some(agent) = self.falling_blocks.as_mut() {
            agent.visit_location(position);
        }
    }

    pub(super) fn activate_liquid_region(&mut self, region: NoProcessingLimitRegion) {
        if let Some(engine) = self.liquid_engine.as_mut() {
            engine.visit_region(region);
        }
    }

    pub(super) fn liquid_monitor_regions(&mut self, center: Vec2<f32>, radius: f32) -> Result<Vec<NoProcessingLimitRegion>> {
        let storage = self.persistent_storage_mut()?;
        let geometry = storage.metadata.geometry;
        let topology = storage.metadata.topology;
        if !center.x.is_finite() || !center.y.is_finite() || !radius.is_finite() || radius < 0.0 {
            bail!("liquid monitoring region requires finite center and non-negative radius");
        }
        let width = i32::try_from(geometry.width()).context("World width exceeds i32")?;
        let height = i32::try_from(geometry.height()).context("World height exceeds i32")?;
        let y_min = ((center.y - radius).floor() as i64).clamp(0, i64::from(height)) as i32;
        let y_max = ((center.y + radius).ceil() as i64).clamp(0, i64::from(height)) as i32;
        if y_min >= y_max || width <= 0 {
            return Ok(Vec::new());
        }

        let raw_x_min = (center.x - radius).floor() as i64;
        let raw_x_max = (center.x + radius).ceil() as i64;
        if raw_x_max - raw_x_min >= i64::from(width) {
            return Ok(vec![NoProcessingLimitRegion { x_min: 0, y_min, x_max: width, y_max }]);
        }
        if topology == WorldTopology::Barriered {
            let x_min = raw_x_min.clamp(0, i64::from(width)) as i32;
            let x_max = raw_x_max.clamp(0, i64::from(width)) as i32;
            return Ok((x_min < x_max)
                .then_some(NoProcessingLimitRegion { x_min, y_min, x_max, y_max })
                .into_iter()
                .collect());
        }

        let mut x_min = raw_x_min.rem_euclid(i64::from(width)) as i32;
        let mut x_max = raw_x_max.rem_euclid(i64::from(width)) as i32;
        if raw_x_min >= 0 && raw_x_max <= i64::from(width) {
            x_min = raw_x_min as i32;
            x_max = raw_x_max as i32;
            return Ok(vec![NoProcessingLimitRegion { x_min, y_min, x_max, y_max }]);
        }
        if x_min < x_max {
            Ok(vec![NoProcessingLimitRegion { x_min, y_min, x_max, y_max }])
        } else {
            Ok(vec![
                NoProcessingLimitRegion { x_min, y_min, x_max: width, y_max },
                NoProcessingLimitRegion { x_min: 0, y_min, x_max, y_max },
            ])
        }
    }

    pub(crate) fn liquid_unique_location(&self, location: TilePos) -> TilePos {
        let Some(storage) = self.storage.as_ref() else { return location; };
        if storage.metadata.topology == WorldTopology::Cyclic {
            TilePos::new(storage.metadata.geometry.xwrap_i32(location.x), location.y)
        } else {
            location
        }
    }

    /// `getServerTile` for the engine. None outside the World, where Vanilla
    /// has the default tile: null material, which blocks liquid, takes part
    /// in no interaction and cannot be modified.
    fn liquid_tile_for_engine(&mut self, location: TilePos) -> Result<Option<(DenseTile, Option<LiquidState>)>> {
        let metadata = &self.persistent_storage_mut()?.metadata;
        let (geometry, topology) = (metadata.geometry, metadata.topology);
        if location.y < 0 || location.y >= geometry.height() as i32
            || (topology == WorldTopology::Barriered && (location.x < 0 || location.x >= geometry.width() as i32))
        {
            return Ok(None);
        }
        let position = self.liquid_unique_location(location);
        self.tile_and_liquid(position).map(Some)
    }

    pub(crate) fn liquid_cell_for_engine(&mut self, location: TilePos) -> Result<CellularLiquidCell> {
        let Some((tile, liquid)) = self.liquid_tile_for_engine(location)? else { return Ok(CellularLiquidCell::Collision); };
        let root = self.root.clone().context("CellularLiquid World adapter requires RustRoot")?;
        let blocks = root
            .gameplay()
            .material(tile.foreground_material)
            .map_or(true, |material| material.blocks_liquid_flow);
        if blocks {
            return Ok(CellularLiquidCell::Collision);
        }
        match liquid.filter(|liquid| liquid.liquid_id != EMPTY_LIQUID_ID) {
            Some(liquid) if liquid.source => Ok(CellularLiquidCell::Source(CellularLiquidSourceCell {
                liquid: liquid.liquid_id,
                pressure: liquid.pressure,
            })),
            Some(liquid) => Ok(CellularLiquidCell::Flow(CellularLiquidFlowCell {
                liquid: Some(liquid.liquid_id),
                level: liquid.level,
                pressure: liquid.pressure,
            })),
            None => Ok(CellularLiquidCell::Flow(CellularLiquidFlowCell {
                liquid: None,
                level: 0.0,
                pressure: 0.0,
            })),
        }
    }

    /// The liquid of `liquid_cell_for_engine`, quick for sectors without any.
    pub(crate) fn liquid_id_for_engine(&mut self, location: TilePos, dry_sector: &mut Option<SectorPos>) -> Result<Option<u8>> {
        let sector_position = WorldGeometry::tile_to_sector(self.liquid_unique_location(location));
        if *dry_sector == Some(sector_position) { return Ok(None); }
        Ok(match self.liquid_cell_for_engine(location)? {
            CellularLiquidCell::Collision => {
                self.note_dry_sector(sector_position, dry_sector);
                None
            }
            CellularLiquidCell::Flow(flow) => {
                if flow.liquid.is_none() { self.note_dry_sector(sector_position, dry_sector); }
                flow.liquid
            }
            CellularLiquidCell::Source(source) => Some(source.liquid),
        })
    }

    /// The sectors of a region up to one sector large; None for a larger one.
    fn liquid_region_sectors(&self, region: NoProcessingLimitRegion) -> Option<BTreeSet<SectorPos>> {
        let (width, height) = (region.x_max - region.x_min, region.y_max - region.y_min);
        if !(1..=crate::game::WORLD_SECTOR_SIZE).contains(&width) || !(1..=crate::game::WORLD_SECTOR_SIZE).contains(&height) { return None; }
        let geometry = self.storage.as_ref()?.metadata.geometry;
        let mut sectors = BTreeSet::new();
        for x in [region.x_min, region.x_max - 1] {
            for y in [region.y_min, region.y_max - 1] {
                let tile = self.liquid_unique_location(TilePos::new(x, y));
                if (0..geometry.width() as i32).contains(&tile.x) && (0..geometry.height() as i32).contains(&tile.y) {
                    sectors.insert(WorldGeometry::tile_to_sector(tile));
                }
            }
        }
        Some(sectors)
    }

    pub(crate) fn preload_liquid_regions(&mut self, regions: &[NoProcessingLimitRegion]) -> Result<()> {
        let sectors = regions.iter().filter_map(|region| self.liquid_region_sectors(*region)).flatten().collect::<BTreeSet<_>>();
        self.preload_sectors(sectors.into_iter())
    }

    /// Whether none of the region's sectors holds any liquid.
    pub(crate) fn liquid_region_dry(&mut self, region: NoProcessingLimitRegion) -> Result<bool> {
        let Some(sectors) = self.liquid_region_sectors(region) else { return Ok(false); };
        for position in sectors {
            self.ensure_sector_loaded(position)?;
            let sector = self.storage.as_ref().and_then(|storage| storage.cache.peek(position));
            if !sector.is_some_and(|sector| sector.liquids.is_empty()) { return Ok(false); }
        }
        Ok(true)
    }

    fn note_dry_sector(&self, position: SectorPos, dry_sector: &mut Option<SectorPos>) {
        let sector = self.storage.as_ref().and_then(|storage| storage.cache.peek(position));
        if sector.is_some_and(|sector| sector.liquids.is_empty()) { *dry_sector = Some(position); }
    }

    pub(crate) fn liquid_drain_level_for_engine(&mut self, location: TilePos) -> Result<f32> {
        if location.y as f32 <= self.world_underground_level {
            return Ok(0.0);
        }
        let root = self.root.clone().context("CellularLiquid drain requires RustRoot")?;
        let position = self.liquid_unique_location(location);
        let Some((tile, _)) = self.liquid_tile_for_engine(position)? else { return Ok(0.0); };
        let background_blocks = root
            .gameplay()
            .material(tile.background_material)
            .map_or(true, |material| material.blocks_liquid_flow);
        if background_blocks {
            return Ok(0.0);
        }
        let below = TilePos::new(position.x, position.y.saturating_sub(1));
        let Some((below_tile, below_liquid)) = self.liquid_tile_for_engine(below)? else {
            return Ok(root.gameplay().background_drain());
        };
        let below_background_blocks = root
            .gameplay()
            .material(below_tile.background_material)
            .map_or(true, |material| material.blocks_liquid_flow);
        let below_foreground_blocks = root
            .gameplay()
            .material(below_tile.foreground_material)
            .map_or(true, |material| material.blocks_liquid_flow);
        Ok(if below_background_blocks
            || below_foreground_blocks
            || below_liquid.is_some_and(|liquid| liquid.source)
        {
            root.gameplay().background_drain()
        } else {
            0.0
        })
    }

    pub(super) fn liquid_store_update_for_engine(
        &mut self,
        location: TilePos,
        liquid_id: u8,
        mut level: f32,
        mut pressure: f32,
    ) -> Result<(bool, bool)> {
        let position = self.liquid_unique_location(location);
        let sector_position = WorldGeometry::tile_to_sector(position);
        self.ensure_sector_loaded(sector_position)?;
        let local = WorldGeometry::tile_offset_in_sector(position);
        let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
        let sector = self.persistent_storage_mut()?.cache.get_mut(sector_position)
            .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared during CellularLiquid update"))?;
        let current = sector.liquid(index).unwrap_or(LiquidState {
            liquid_id: EMPTY_LIQUID_ID,
            source: false,
            level: 0.0,
            pressure: 0.0,
        });

        let mut next_liquid = liquid_id;
        if current.source {
            // Exact LiquidStore::update source behavior: a source ignores a
            // different liquid and can only increase its own level/pressure.
            if current.liquid_id != next_liquid {
                return Ok((false, false));
            }
            level = level.max(current.level);
            pressure = pressure.max(current.pressure);
        }
        if next_liquid == EMPTY_LIQUID_ID || level <= 0.0 {
            next_liquid = EMPTY_LIQUID_ID;
            level = 0.0;
            pressure = 0.0;
        }
        let next = LiquidState {
            liquid_id: next_liquid,
            source: current.source,
            level,
            pressure,
        };
        if current == next {
            return Ok((false, false));
        }
        let net_changed = current.liquid_id != next.liquid_id
            || liquid_net_level_byte(current.level) != liquid_net_level_byte(next.level);
        sector.set_liquid(index, (!next.is_empty()).then_some(next))?;
        Ok((true, net_changed))
    }

    pub(super) fn liquid_take_for_engine(&mut self, location: TilePos, amount: f32) -> Result<bool> {
        if !amount.is_finite() || amount <= 0.0 {
            return Ok(false);
        }
        let position = self.liquid_unique_location(location);
        let Some(current) = self.liquid_at(position)? else { return Ok(false); };
        if current.liquid_id == EMPTY_LIQUID_ID || current.source {
            // LiquidStore::take returns liquid from a source without consuming
            // the endless store.
            return Ok(false);
        }
        let level = (current.level - amount.min(current.level)).max(0.0);
        let (_, net_changed) = self.liquid_store_update_for_engine(
            position,
            current.liquid_id,
            level,
            current.pressure,
        )?;
        Ok(net_changed)
    }

    pub(super) fn liquid_set_background_material_for_engine(&mut self, location: TilePos, material: u16) -> Result<bool> {
        let position = self.liquid_unique_location(location);
        let sector_position = WorldGeometry::tile_to_sector(position);
        self.ensure_sector_loaded(sector_position)?;
        let local = WorldGeometry::tile_offset_in_sector(position);
        let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
        let sector = self.persistent_storage_mut()?.cache.get_mut(sector_position)
            .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared during liquid/background interaction"))?;
        let mut tile = *sector.tile(index)?;
        if tile.background_material == material { return Ok(false); }
        tile.background_material = material;
        sector.set_tile(index, tile)?;
        Ok(true)
    }

    pub(super) fn liquid_set_background_mod_for_engine(&mut self, location: TilePos, tile_mod: u16) -> Result<bool> {
        let position = self.liquid_unique_location(location);
        let sector_position = WorldGeometry::tile_to_sector(position);
        self.ensure_sector_loaded(sector_position)?;
        let local = WorldGeometry::tile_offset_in_sector(position);
        let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
        let sector = self.persistent_storage_mut()?.cache.get_mut(sector_position)
            .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared during liquid/background-Mod interaction"))?;
        let mut tile = *sector.tile(index)?;
        if tile.background_mod == tile_mod { return Ok(false); }
        tile.background_mod = tile_mod;
        sector.set_tile(index, tile)?;
        Ok(true)
    }

    pub(super) fn liquid_set_foreground_material_for_engine(&mut self, location: TilePos, material: u16) -> Result<bool> {
        let root = self.root.clone().context("liquid/material interaction requires RustRoot")?;
        let definition = root.gameplay().material(material)
            .with_context(|| format!("liquid interaction references unknown material {material}"))?;
        let position = self.liquid_unique_location(location);
        let sector_position = WorldGeometry::tile_to_sector(position);
        self.ensure_sector_loaded(sector_position)?;
        let local = WorldGeometry::tile_offset_in_sector(position);
        let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
        let sector = self.persistent_storage_mut()?.cache.get_mut(sector_position)
            .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared during liquid/foreground interaction"))?;
        let mut tile = *sector.tile(index)?;
        if tile.foreground_material == material { return Ok(false); }
        tile.foreground_material = material;
        // LiquidWorld::liquidCollision writes ServerTile::foreground directly
        // through modifyServerTile; unlike normal PlaceMaterial it does not call
        // updateCollision here. Stock interaction tables use compatible solid
        // transforms, so preserve that exact distinction.
        if !definition.multi_colored {
            tile.foreground_color = 0;
        }
        sector.set_tile(index, tile)?;
        Ok(true)
    }

    pub(super) fn liquid_set_foreground_mod_for_engine(&mut self, location: TilePos, tile_mod: u16) -> Result<bool> {
        let position = self.liquid_unique_location(location);
        let sector_position = WorldGeometry::tile_to_sector(position);
        self.ensure_sector_loaded(sector_position)?;
        let local = WorldGeometry::tile_offset_in_sector(position);
        let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
        let sector = self.persistent_storage_mut()?.cache.get_mut(sector_position)
            .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared during liquid/foreground-Mod interaction"))?;
        let mut tile = *sector.tile(index)?;
        if tile.foreground_mod == tile_mod { return Ok(false); }
        tile.foreground_mod = tile_mod;
        sector.set_tile(index, tile)?;
        Ok(true)
    }

    pub(crate) fn liquid_set_flow_for_engine(
        &mut self,
        location: TilePos,
        flow: CellularLiquidFlowCell,
        tile_updates: &mut BTreeSet<TilePos>,
        liquid_updates: &mut BTreeSet<TilePos>,
        reactivate: &mut BTreeSet<TilePos>,
    ) -> Result<()> {
        let root = self.root.clone().context("CellularLiquid setFlow requires RustRoot")?;
        let position = self.liquid_unique_location(location);
        let liquid_id = flow.liquid.unwrap_or(EMPTY_LIQUID_ID);
        let (_, net_changed) = self.liquid_store_update_for_engine(
            position,
            liquid_id,
            flow.level,
            flow.pressure,
        )?;
        if net_changed { liquid_updates.insert(position); }

        if liquid_id == EMPTY_LIQUID_ID {
            return Ok(());
        }

        let (tile, liquid) = self.tile_and_liquid(position)?;
        if let Some(interaction) = root.gameplay().liquid_material_interaction(liquid_id, tile.background_material) {
            if !interaction.top_only
                && liquid.is_some_and(|state| state.level >= interaction.consume_liquid)
            {
                let _ = self.liquid_take_for_engine(position, interaction.consume_liquid)?;
                let _ = self.liquid_set_background_material_for_engine(position, interaction.transform_to)?;
                // LiquidWorld uses modifyServerTile here, which always queues a
                // full TileUpdate containing the final direct-take + material
                // state. Any earlier setLiquid net change remains an independent
                // pending TileLiquidUpdate, exactly like Vanilla.
                tile_updates.insert(position);
                reactivate.insert(position);
                tracing::trace!(
                    x = position.x, y = position.y, liquid = liquid_id,
                    consumed = interaction.consume_liquid, material = tile.background_material,
                    transform_to = interaction.transform_to,
                    "CellularLiquid background material interaction"
                );
            }
        }

        // Re-read the live tile and liquid after the material interaction;
        // Vanilla holds a reference to the same ServerTile and therefore sees
        // the consumed level here.
        let (tile, liquid) = self.tile_and_liquid(position)?;
        if let Some(interaction) = root.gameplay().liquid_mod_interaction(liquid_id, tile.background_mod) {
            if !interaction.top_only
                && liquid.is_some_and(|state| state.level >= interaction.consume_liquid)
            {
                let _ = self.liquid_take_for_engine(position, interaction.consume_liquid)?;
                let _ = self.liquid_set_background_mod_for_engine(position, interaction.transform_to)?;
                tile_updates.insert(position);
                reactivate.insert(position);
                tracing::trace!(
                    x = position.x, y = position.y, liquid = liquid_id,
                    consumed = interaction.consume_liquid, tile_mod = tile.background_mod,
                    transform_to = interaction.transform_to,
                    "CellularLiquid background Mod interaction"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn liquid_interaction_for_engine(
        &mut self,
        a: TilePos,
        a_liquid: u8,
        b: TilePos,
        b_liquid: u8,
        liquid_updates: &mut BTreeSet<TilePos>,
        reactivate: &mut BTreeSet<TilePos>,
    ) -> Result<()> {
        let root = self.root.clone().context("CellularLiquid interaction requires RustRoot")?;
        for (target, result) in [
            (a, root.gameplay().liquid_interaction(a_liquid, b_liquid)),
            (b, root.gameplay().liquid_interaction(b_liquid, a_liquid)),
        ] {
            let Some(result) = result else { continue; };
            match result {
                crate::root::LiquidInteractionResult::Material(material) => {
                    let failures = self.modify_tiles(ModifyTileList {
                        modifications: vec![PositionedTileModification {
                            position: target,
                            modification: TileModification::PlaceMaterial {
                                layer: TileLayer::Foreground,
                                material,
                                hue_shift: Some(0),
                            },
                        }],
                        allow_entity_overlap: false,
                    })?;
                    if failures.is_empty() {
                        reactivate.insert(self.liquid_unique_location(target));
                        tracing::trace!(
                            x = target.x, y = target.y, a_liquid, b_liquid,
                            transform_material = material,
                            "CellularLiquid directional liquid interaction produced material"
                        );
                    }
                }
                crate::root::LiquidInteractionResult::Liquid(liquid) => {
                    let position = self.liquid_unique_location(target);
                    let level = self.liquid_at(position)?.map_or(0.0, |state| state.level);
                    let (_, net_changed) = self.liquid_store_update_for_engine(
                        position,
                        liquid,
                        level,
                        level,
                    )?;
                    if net_changed { liquid_updates.insert(position); }
                    tracing::trace!(
                        x = position.x, y = position.y, a_liquid, b_liquid,
                        transform_liquid = liquid, level, net_changed,
                        "CellularLiquid directional liquid interaction transformed liquid"
                    );
                    // LiquidWorld::liquidInteraction does not explicitly wake
                    // a liquid-result target after setLiquid(); preserve that
                    // distinction from the material-result modifyTile path.
                }
            }
        }
        Ok(())
    }

    pub(crate) fn liquid_collision_for_engine(
        &mut self,
        liquid_position: TilePos,
        liquid_id: u8,
        block_position: TilePos,
        tile_updates: &mut BTreeSet<TilePos>,
        _liquid_updates: &mut BTreeSet<TilePos>,
        reactivate: &mut BTreeSet<TilePos>,
    ) -> Result<()> {
        let root = self.root.clone().context("CellularLiquid collision requires RustRoot")?;
        let liquid_position = self.liquid_unique_location(liquid_position);
        let block_position = self.liquid_unique_location(block_position);
        let Some((block_tile, _)) = self.liquid_tile_for_engine(block_position)? else { return Ok(()); };
        if let Some(interaction) = root.gameplay().liquid_material_interaction(liquid_id, block_tile.foreground_material) {
            let enough = self.liquid_at(liquid_position)?
                .is_some_and(|state| state.level >= interaction.consume_liquid);
            if (!interaction.top_only || liquid_position.y > block_position.y) && enough {
                let _ = self.liquid_take_for_engine(liquid_position, interaction.consume_liquid)?;
                let _ = self.liquid_set_foreground_material_for_engine(block_position, interaction.transform_to)?;
                // liquidCollision obtains two modifyServerTile pointers; both
                // locations therefore receive full TileUpdates after the direct
                // LiquidStore::take / foreground transformation.
                tile_updates.insert(liquid_position);
                tile_updates.insert(block_position);
                reactivate.insert(liquid_position);
                tracing::trace!(
                    liquid_x = liquid_position.x, liquid_y = liquid_position.y, liquid = liquid_id,
                    block_x = block_position.x, block_y = block_position.y,
                    material = block_tile.foreground_material, consumed = interaction.consume_liquid,
                    transform_to = interaction.transform_to,
                    "CellularLiquid foreground material collision interaction"
                );
            }
        }

        let (block_tile, _) = self.tile_and_liquid(block_position)?;
        if let Some(interaction) = root.gameplay().liquid_mod_interaction(liquid_id, block_tile.foreground_mod) {
            let enough = self.liquid_at(liquid_position)?
                .is_some_and(|state| state.level >= interaction.consume_liquid);
            if (!interaction.top_only || liquid_position.y > block_position.y) && enough {
                let _ = self.liquid_take_for_engine(liquid_position, interaction.consume_liquid)?;
                let _ = self.liquid_set_foreground_mod_for_engine(block_position, interaction.transform_to)?;
                tile_updates.insert(liquid_position);
                tile_updates.insert(block_position);
                reactivate.insert(liquid_position);
                tracing::trace!(
                    liquid_x = liquid_position.x, liquid_y = liquid_position.y, liquid = liquid_id,
                    block_x = block_position.x, block_y = block_position.y,
                    tile_mod = block_tile.foreground_mod, consumed = interaction.consume_liquid,
                    transform_to = interaction.transform_to,
                    "CellularLiquid foreground Mod collision interaction"
                );
            }
        }
        Ok(())
    }

    pub(super) fn tick_liquids(&mut self, world_step: u64) -> Result<()> {
        let period = self.liquid_update_period.max(1);
        if world_step.wrapping_add(self.liquid_update_phase) % period != 0 {
            return Ok(());
        }
        let Some(mut engine) = self.liquid_engine.take() else { return Ok(()); };
        engine.set_no_processing_limit_regions(
            self.liquid_client_regions.values().flatten().copied().collect(),
        );
        let mut adapter = crate::world::liquid::w2::W2LiquidWorld::new(self);
        engine.update(&mut adapter);
        let (tile_updates, liquid_updates, reactivate, error) = adapter.finish();
        for position in reactivate {
            engine.visit_location(position);
        }
        let active_cells = engine.active_cells();
        self.liquid_engine = Some(engine);
        if let Some(error) = error {
            return Err(error).context("CellularLiquid W2 adapter failed");
        }

        let mut packets = Vec::with_capacity(tile_updates.len().saturating_add(liquid_updates.len()));
        for position in &tile_updates {
            let (tile, liquid) = self.tile_and_liquid(*position)?;
            packets.push((*position, crate::world::tile_protocol::tile_update(*position, tile, liquid)?));
        }
        for position in &liquid_updates {
            let liquid = self.liquid_at(*position)?;
            packets.push((*position, crate::world::tile_protocol::liquid_update(*position, liquid)));
        }
        if !packets.is_empty() {
            let mut mutated = tile_updates.clone();
            mutated.extend(liquid_updates.iter().copied());
            {
                let storage = self.persistent_storage_mut()?;
                storage.metadata.generation = storage.metadata.generation.saturating_add(1);
                storage.metadata_dirty = true;
            }
            for _ in &mutated { self.metrics.record_tile_mutation(); }
            self.enqueue_tile_packets(packets);
            // Liquid/material reactions can invalidate TileEntity anchors.
            // Flux uses its indexed event-driven break path instead of the
            // periodic O(all TileEntities) safety sweep Vanilla also carries.
            if !tile_updates.is_empty() {
                self.check_tile_entity_breaks(&tile_updates)?;
            }
        }
        tracing::trace!(
            world = %self.world_id(),
            world_step,
            active_cells,
            tile_updates = tile_updates.len(),
            liquid_updates = liquid_updates.len(),
            "CellularLiquid authoritative update completed"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vanilla's getServerTile gives the null tile outside the World: liquid
    /// on the lowest row collides with it, and nothing happens to it.
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn liquid_at_the_edges_of_the_world_keeps_the_world_running() {
        let assets_path = std::path::PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let directory = std::env::temp_dir().join(format!("flux-liquid-edge-{}", crate::runtime::process_id()));
        let assets = Arc::new(crate::assets::AssetDatabase::discover(&[assets_path], Default::default()).unwrap());
        let root = Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
        let repository = Arc::new(RustWorldRepository::new(directory.join("worlds")).unwrap());
        let metadata = RustWorldMetadata::new("InstanceWorld:liquid-edge:-:-", WorldGeometry::new(64, 64)).unwrap();
        repository.create_world(&metadata).unwrap();
        let mut world = RustWorldRuntime::persistent_with_engine(
            metadata, repository, Some(root.clone()), None, None, None, crate::config::EngineConfig::default(), 8).unwrap();
        let water = 1;
        for y in [0, 1, 63] { world.place_liquid(TilePos::new(5, y), water, 1.0).unwrap(); }
        for step in 1..=60 { world.tick_liquids(step).unwrap(); }
        for y in [-1, 64] {
            let (mut tiles, mut liquids, mut wake) = Default::default();
            world.liquid_collision_for_engine(TilePos::new(5, 0), water, TilePos::new(5, y), &mut tiles, &mut liquids, &mut wake).unwrap();
            assert!(tiles.is_empty() && wake.is_empty());
        }
        world.world_underground_level = -10.0;
        world.liquid_drain_level_for_engine(TilePos::new(5, 0)).unwrap();
        drop(world);
        let _ = std::fs::remove_dir_all(directory);
    }
}
