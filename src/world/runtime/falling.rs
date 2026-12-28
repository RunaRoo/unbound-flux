//! FallingBlocksAgent World facade and tick (sand, gravel).

use super::*;

impl RustWorldRuntime {
    pub(super) fn tick_falling_blocks(&mut self, world_step: u64) -> Result<()> {
        let period = self.falling_blocks_update_period.max(1);
        if world_step.wrapping_add(self.falling_blocks_update_phase) % period != 0 {
            return Ok(());
        }
        if self.falling_blocks.as_ref().is_none_or(FallingBlocksAgent::is_idle) {
            return Ok(());
        }
        let Some(root) = self.root.clone() else { return Ok(()); };
        let Some(mut agent) = self.falling_blocks.take() else { return Ok(()); };
        let protected_ids = self.persistent_storage_mut()?.metadata.protected_dungeon_ids.clone();
        let result = {
            let mut facade = RuntimeFallingBlocks { world: self, root: root.as_ref(), protected_ids: &protected_ids };
            agent.update(&mut facade)
        };
        self.falling_blocks = Some(agent);
        let changed: BTreeSet<TilePos> = result.context("FallingBlocksAgent update failed")?.into_iter().collect();
        if changed.is_empty() { return Ok(()); }

        let mut packets = Vec::with_capacity(changed.len());
        for position in &changed {
            let (tile, liquid) = self.tile_and_liquid(*position)?;
            packets.push((*position, crate::world::tile_protocol::tile_update(*position, tile, liquid)?));
        }
        {
            let storage = self.persistent_storage_mut()?;
            storage.metadata.generation = storage.metadata.generation.saturating_add(1);
            storage.metadata_dirty = true;
        }
        for _ in &changed { self.metrics.record_tile_mutation(); }
        self.enqueue_tile_packets(packets);
        // FallingBlocksWorld::moveBlock -> requestGlobalBreakCheck(). Flux uses
        // the indexed break check for the touched tiles instead.
        self.check_tile_entity_breaks(&changed)
    }

    /// `FallingBlocksWorld::blockType`.
    pub(super) fn falling_block_type(&mut self, root: &RustRoot, position: TilePos) -> Result<FallingBlockType> {
        let (geometry, topology) = {
            let storage = self.persistent_storage_mut()?;
            (storage.metadata.geometry, storage.metadata.topology)
        };
        let Ok(position) = normalize_tile_position(geometry, topology, position) else {
            return Ok(FallingBlockType::Immovable);
        };
        if self.root_source(position)?.is_some() {
            return Ok(FallingBlockType::Immovable);
        }
        let (tile, _) = self.tile_and_liquid(position)?;
        if tile.foreground_material == EMPTY_MATERIAL_ID {
            return Ok(if self.entity_occupies_tile_with_ephemeral_except(position, None, false)? {
                FallingBlockType::Immovable
            } else {
                FallingBlockType::Open
            });
        }
        Ok(match root.gameplay().material(tile.foreground_material) {
            Some(definition) if definition.cascading => FallingBlockType::Cascading,
            Some(definition) if definition.falling => FallingBlockType::Falling,
            _ => FallingBlockType::Immovable,
        })
    }

    /// `FallingBlocksWorld::moveBlock`. Vanilla destroys the block into an
    /// ItemDrop when the destination is protected; Flux leaves it in place.
    pub(super) fn falling_move_block(
        &mut self,
        root: &RustRoot,
        protected_ids: &BTreeSet<u16>,
        from: TilePos,
        to: TilePos,
    ) -> Result<()> {
        let (geometry, topology) = {
            let storage = self.persistent_storage_mut()?;
            (storage.metadata.geometry, storage.metadata.topology)
        };
        let (Ok(from), Ok(to)) = (
            normalize_tile_position(geometry, topology, from),
            normalize_tile_position(geometry, topology, to),
        ) else {
            return Ok(());
        };
        if self.tile_is_protected(to, protected_ids)? {
            return Ok(());
        }
        let (source, _) = self.tile_and_liquid(from)?;
        let collision = root.gameplay().material(source.foreground_material)
            .map(|definition| collision_byte(definition.collision_kind))
            .unwrap_or(source.collision);
        self.falling_write_tile(to, |tile| {
            tile.foreground_material = source.foreground_material;
            tile.foreground_mod = NO_MOD_ID;
            tile.foreground_hue = source.foreground_hue;
            tile.foreground_color = source.foreground_color;
            tile.collision = collision;
        })?;
        self.falling_write_tile(from, |tile| {
            tile.foreground_material = EMPTY_MATERIAL_ID;
            tile.foreground_mod = NO_MOD_ID;
            tile.collision = collision_byte(crate::root::CollisionKind::None);
        })
    }

    pub(super) fn falling_write_tile(&mut self, position: TilePos, update: impl FnOnce(&mut DenseTile)) -> Result<()> {
        let sector_position = WorldGeometry::tile_to_sector(position);
        self.ensure_sector_loaded(sector_position)?;
        let local = WorldGeometry::tile_offset_in_sector(position);
        let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
        let sector = self.persistent_storage_mut()?.cache.get_mut(sector_position)
            .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared during falling block move"))?;
        let mut tile = *sector.tile(index)?;
        update(&mut tile);
        sector.set_tile(index, tile)
    }
}

struct RuntimeFallingBlocks<'a> {
    world: &'a mut RustWorldRuntime,
    root: &'a RustRoot,
    protected_ids: &'a BTreeSet<u16>,
}

// FallingBlocksWorld reads and writes with getServerTile(pos, true) /
// modifyServerTile(pos, true): WorldServer::signalRegion on the tile, which
// renews its sector's time to live. Doors toggled by NPCs visit the agent,
// so an outpost's busy corridors stay loaded without a player nearby.
impl FallingBlocksFacade for RuntimeFallingBlocks<'_> {
    fn block_type(&mut self, position: TilePos) -> Result<FallingBlockType> {
        self.world.signal_tile(position);
        self.world.falling_block_type(self.root, position)
    }

    fn move_block(&mut self, from: TilePos, to: TilePos) -> Result<()> {
        self.world.signal_tile(from);
        self.world.signal_tile(to);
        self.world.falling_move_block(self.root, self.protected_ids, from, to)
    }
}

/// WorldServer::init: FallingBlocksAgent + the Medium fidelity
/// `fallingBlocksUpdate` [period, phase] cadence. Missing configuration
/// disables the agent with a warning rather than refusing to load the World.
pub(super) fn build_falling_blocks_agent(root: Option<&RustRoot>, world_key: &str) -> Result<(Option<FallingBlocksAgent>, u64, u64)> {
    let Some(root) = root else { return Ok((None, 1, 0)); };
    let server = root.assets().read_json("/worldserver.config")?;
    let timing = server
        .pointer("/fidelitySettings/medium/fallingBlocksUpdate")
        .and_then(Value::as_array)
        .and_then(|values| match values.as_slice() {
            [period, phase] => Some((period.as_u64()?, phase.as_u64()?)),
            _ => None,
        })
        .filter(|(period, _)| *period > 0);
    let probability = server
        .get("fallingBlocksImmediateUpwardPropogateProbability")
        .and_then(Value::as_f64);
    let (Some((period, phase)), Some(probability)) = (timing, probability) else {
        tracing::warn!("/worldserver.config lacks fallingBlocksUpdate or fallingBlocksImmediateUpwardPropogateProbability; falling blocks disabled");
        return Ok((None, 1, 0));
    };
    let mut seed = 0xcbf2_9ce4_8422_2325u64;
    for byte in world_key.bytes() {
        seed ^= u64::from(byte);
        seed = seed.wrapping_mul(0x0100_0000_01b3);
    }
    Ok((Some(FallingBlocksAgent::new(probability as f32, seed)), period, phase))
}
