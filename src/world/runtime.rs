use crate::{
    config::{EngineConfig, WorldLoadingPolicy},
    entity::{
        actor_movement_delta, build_plant_wire_entity, build_server_wire_entity, ClientEntityInterest, EntityArena,
        EntityArenaStats, EntityBroadcast, EntityCreate, EntityDamageResult, EntityDestroy,
        EntityHandle, EntityRuntimeStats, EntityType, EntityUpdateSet, EntityWorldEvent,
        EntityWorldGrid, PendingFarmableTree, PlantAuthority, ServerEntityRuntime,
    },
    game::{EntityId, SectorPos, TilePos, Vec2, WorldGeometry, WorldId, WorldStep},
    gameplay_lua::{GameplayEntitySnapshot, GameplayWorldSnapshot, WorldGameplayLuaRuntime},
    item::{ContainerService, FarmableTreeTransition, ItemDropService, ItemDropState, ObjectAnchor, ObjectPlacementOrientation, ObjectService, ObjectState, ObjectWireUpdate},
    network::{protocol::PacketGroup, rust_world},
    root::{ItemDescriptor, RustRoot},
    world::{
        falling_blocks::{FallingBlockType, FallingBlocksAgent, FallingBlocksFacade},
        kernel::{TimerId, WorldEvent, WorldKernel, WorldSnapshot},
        liquid::{
            CellularLiquidCell, CellularLiquidFlowCell, CellularLiquidSourceCell, LiquidCellEngine,
            NoProcessingLimitRegion,
        },
        metrics::WorldRuntimeMetrics,
        w2::{
            cache::{SectorCache, SectorCacheConfig, SectorCacheStats},
            repository::{RustWorldMetadata, RustWorldRepository},
            sector::{CompactSector, DenseTile, LiquidState, TileDamageState, TileRoot},
            types::{
                ProtectionMutationResult, TileProtectionInfo, WorldBackend, WorldInfo,
                WorldMutationResult, WorldPerformanceStats, WorldSectorInfo, WorldStorageStats,
                WorldTopology,
            },
        },
        tile_damage_runtime,
        tile_modification::{CollectLiquid, ModifyTileList, PositionedTileModification, TileModification},
        tile_protocol::{DamageTileGroup, TileDamageResult, TileDamageType, TileLayer},
    },
    worldgen::random,
};
use anyhow::{bail, Context, Result};
use crate::world::tile_rules::{collision_byte, is_connectable_material, TileModificationApplicability};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const FIRST_META_MATERIAL_ID: u16 = 65_000;
const FIRST_META_MOD_ID: u16 = 65_520;
mod drops;
mod entities;
pub(crate) use projectiles::tile_area_brush as projectiles_tile_area_brush;
pub(crate) use projectiles::tile_area_brush;
pub mod entity_store;
mod env_host;
mod falling;
mod liquids;
mod loaded_area;
mod loaded_objects;
mod combat;
mod client_combat;
mod objects;
mod plants;
mod plant_drops;
mod projectiles;
mod script_world;
mod scripted_objects;
mod wiring;
mod tile_entities;
mod container_tiles;
mod tiles;
mod warps;
mod dungeons;
mod queued_placement;
mod ship_structure;
mod terraform;
#[cfg(all(test, feature = "rustlua"))]
mod death_tests;
#[cfg(test)]
mod client_spawn_tests;
#[cfg(all(test, feature = "rustlua"))]
mod pet_tether_tests;
#[cfg(all(test, feature = "rustlua"))]
mod container_break_tests;
#[cfg(feature = "debug")]
pub mod selftest;

const EMPTY_MATERIAL_ID: u16 = 65_535;
const NO_MOD_ID: u16 = 65_535;
const EMPTY_LIQUID_ID: u8 = 0;
const CONSTRUCTION_DUNGEON_ID: u16 = 65_532;
// Vanilla WorldServer never caps a client's outgoing packets; this is a
// Flux safety limit. One TileUpdatePacket per changed tile (as Vanilla
// queueUpdatePackets sends them) means a ship upgrade (setCentralStructure)
// queues thousands at once and a scripted placeDungeon every tile in view, so
// the count limit covers a wide window and the byte limit does the real guarding.
const MAX_PENDING_ENTITY_PACKETS_PER_CLIENT: usize = 262_144;
const MAX_PENDING_ENTITY_BYTES_PER_CLIENT: usize = 16 * 1024 * 1024;

/// How a Plant created on a live World (grown sapling, runtime dungeon
/// brush) is rebuilt after a reload. Vanilla stores the Plant entity itself
/// in the world file; Flux stores the recipe that reproduces it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum LivePlantRecord {
    FarmableTree { position: [i32; 2], stem_name: String, stem_hue_shift: f32, foliage_name: String, foliage_hue_shift: f32, seed: u64 },
    /// An item of `Generation.json:plantDistributions[distributionIndex]`.
    Generated { position: [i32; 2], distribution_index: u32, selection_position: [i32; 2], force_first_tree: bool, seed: u64 },
    /// A Plant read from a Vanilla World (`Plant::diskStore`).
    Stored { position: [i32; 2], store: Value },
}

/// Write the Plants.json of a World that is not loaded (a World read from
/// Vanilla): `Plant::diskStore` records, planted when it loads.
pub(crate) fn write_stored_plants(repository: &crate::world::w2::repository::RustWorldRepository, world_key: &str, stores: Vec<Value>) -> Result<()> {
    let records = stores.into_iter().filter_map(|store| {
        let position = store.get("tilePosition")?.as_array()?;
        let position = [position.first()?.as_i64()? as i32, position.get(1)?.as_i64()? as i32];
        Some(LivePlantRecord::Stored { position, store })
    }).collect::<Vec<_>>();
    let path = repository.runtime_directory(world_key).join("Plants.json");
    crate::world::writeback::save_json(repository.writeback().map(Arc::as_ref), &path,
        plant_store_text(&BTreeSet::new(), &records.iter().collect::<Vec<_>>(), &BTreeMap::new())?)
}

#[derive(Debug, Clone)]
struct RuntimePlantState {
    /// Generation-manifest key. Dynamically grown trees are not part of the
    /// immutable generation manifest and therefore have no destroyed-key.
    key: Option<Arc<str>>,
    handle: EntityHandle,
    tile_position: TilePos,
    authority: PlantAuthority,
    damage_percentage: f32,
    damage_effect_time: f32,
    damage_type: TileDamageType,
    harvested: bool,
    /// `m_tileDamageX`, `m_tileDamageY` and the damage event counter.
    damage_x: f32,
    damage_y: f32,
    damage_events: u64,
}

#[derive(Default)]
struct PendingEntityPackets {
    packets: VecDeque<Arc<PacketGroup>>,
    bytes: usize,
    overflowed: bool,
}

struct PersistentWorldState {
    metadata: RustWorldMetadata,
    metadata_dirty: bool,
    /// Kernel property revision last written to Properties.json.
    saved_properties_revision: u64,
    cache: SectorCache,
    repository: Arc<RustWorldRepository>,
}

struct RuntimeEntityGrid<'a> {
    storage: &'a mut PersistentWorldState,
    base_gravity: f32,
    occupancy: TileOccupancy<'a>,
    /// What scripts running on this view changed. The World applies their
    /// edits once the view is given back; until then reads answer from here.
    edits: Option<Box<ScriptEdits>>,
}

#[derive(Default)]
struct ScriptEdits {
    tiles: std::collections::HashMap<TilePos, (DenseTile, Option<LiquidState>)>,
    /// `world.setDungeonId` areas, [x0, y0, x1, y1), oldest first.
    dungeon_ids: Vec<([i32; 4], u16)>,
    gravity: std::collections::HashMap<u16, Option<f32>>,
    breathable: std::collections::HashMap<u16, Option<bool>>,
    protected: std::collections::HashMap<u16, bool>,
}

/// The World's TileEntity space indexes, lent to the script tile view
/// (Vanilla: EntityMap::tileIsOccupied).
#[derive(Clone, Copy)]
struct TileOccupancy<'a> {
    objects: &'a BTreeMap<TilePos, u64>,
    containers: &'a BTreeMap<TilePos, u64>,
    plants: &'a BTreeMap<TilePos, BTreeSet<i32>>,
    ephemeral: &'a BTreeSet<i32>,
    object_handles: &'a BTreeMap<u64, EntityHandle>,
    container_handles: &'a BTreeMap<u64, EntityHandle>,
    object_service: Option<&'a ObjectService>,
}

macro_rules! tile_occupancy {
    ($runtime:expr) => {
        TileOccupancy {
            objects: &$runtime.object_by_space,
            containers: &$runtime.container_by_space,
            plants: &$runtime.plant_by_space,
            ephemeral: &$runtime.plant_ephemeral,
            object_handles: &$runtime.object_handles,
            container_handles: &$runtime.container_handles,
            object_service: $runtime.objects.as_deref(),
        }
    };
}
pub(self) use tile_occupancy;

impl RuntimeEntityGrid<'_> {
    /// The loaded sector of a tile and the tile's index in it. None outside
    /// the World.
    fn sector_at(&mut self, position: TilePos) -> Result<Option<(&CompactSector, u16)>> {
        let geometry = self.storage.metadata.geometry;
        if position.y < 0 || position.y >= geometry.height() as i32 {
            return Ok(None);
        }
        let x = match self.storage.metadata.topology {
            WorldTopology::Cyclic => geometry.xwrap_i32(position.x),
            WorldTopology::Barriered => {
                if position.x < 0 || position.x >= geometry.width() as i32 { return Ok(None); }
                position.x
            }
        };
        let position = TilePos::new(x, position.y);
        let sector_position = WorldGeometry::tile_to_sector(position);
        let local = WorldGeometry::tile_offset_in_sector(position);
        let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
        ensure_storage_sector_loaded(self.storage, sector_position)?;
        let sector = self.storage.cache.peek(sector_position)
            .ok_or_else(|| anyhow::anyhow!("entity query sector {sector_position:?} disappeared from cache"))?;
        Ok(Some((sector, index)))
    }
    fn tile(&mut self, position: TilePos) -> Result<Option<DenseTile>> {
        if self.edits.is_some() { return Ok(self.tile_liquid(position)?.map(|(tile, _)| tile)); }
        self.sector_at(position)?.map(|(sector, index)| sector.tile(index).copied()).transpose()
    }
    fn tile_liquid(&mut self, position: TilePos) -> Result<Option<(DenseTile, Option<LiquidState>)>> {
        let stored = self.sector_at(position)?.map(|(sector, index)| Ok((*sector.tile(index)?, sector.liquid(index)))).transpose();
        let Some(edits) = self.edits.as_deref() else { return stored };
        let position = self.normalized(position);
        if let Some(edited) = edits.tiles.get(&position) { return Ok(Some(*edited)); }
        Ok(stored?.map(|(mut tile, liquid)| {
            if let Some((_, id)) = edits.dungeon_ids.iter().rev().find(|(rect, _)| self.rect_has(rect, position)) { tile.dungeon_id = *id; }
            (tile, liquid)
        }))
    }
    fn normalized(&self, position: TilePos) -> TilePos {
        match self.storage.metadata.topology {
            WorldTopology::Cyclic => TilePos::new(self.storage.metadata.geometry.xwrap_i32(position.x), position.y),
            WorldTopology::Barriered => position,
        }
    }
    fn rect_has(&self, rect: &[i32; 4], position: TilePos) -> bool {
        let width = self.storage.metadata.geometry.width() as i32;
        let x = match self.storage.metadata.topology {
            WorldTopology::Cyclic => rect[0] + (position.x - rect[0]).rem_euclid(width),
            WorldTopology::Barriered => position.x,
        };
        x >= rect[0] && x < rect[2] && position.y >= rect[1] && position.y < rect[3]
    }
    fn edits_mut(&mut self) -> &mut ScriptEdits { self.edits.get_or_insert_default() }
}

impl crate::entity::cell_spawn::SpawnGrid for RuntimeEntityGrid<'_> {
    fn collision(&mut self, position: TilePos) -> Result<u8> {
        // SpawnerWorld::collision deliberately queries the tile one row above.
        Ok(self.tile(TilePos::new(position.x, position.y + 1))?.map_or(0, |tile| tile.collision))
    }
    fn tile(&mut self, position: TilePos) -> Result<crate::entity::cell_spawn::SpawnTile> {
        let Some((tile, liquid)) = self.tile_liquid(position)? else {
            return Ok(crate::entity::cell_spawn::SpawnTile { protected: true, ..Default::default() });
        };
        Ok(crate::entity::cell_spawn::SpawnTile {
            collision: tile.collision,
            biome: if tile.dungeon_id == u16::MAX { tile.block_biome } else { 0 },
            background_empty: tile.background_material == u16::MAX,
            liquid_level: liquid.map_or(0.0, |liquid| liquid.level),
            protected: tile.collision == 0 || tile.dungeon_id != u16::MAX,
        })
    }
}

impl crate::entity::ai::NavigationGrid for RuntimeEntityGrid<'_> {
    fn solid(&mut self, position: TilePos) -> Result<bool> {
        Ok(self.tile(position)?.map_or(true, |tile| matches!(tile.collision, 0 | 3 | 4 | 5)))
    }

    fn platform(&mut self, position: TilePos) -> Result<bool> {
        Ok(self.tile(position)?.is_some_and(|tile| tile.collision == 2))
    }
}

impl crate::entity::ai::VisibilityGrid for RuntimeEntityGrid<'_> {
    fn blocks_vision(&mut self, position: TilePos) -> Result<bool> {
        Ok(self.tile(position)?.map_or(true, |tile| matches!(tile.collision, 0 | 3 | 4 | 5)))
    }
}

impl crate::gameplay_lua::GameplayTileView for RuntimeEntityGrid<'_> {
    fn view_tile(&mut self, position: TilePos) -> Result<Option<(DenseTile, Option<LiquidState>)>> {
        self.tile_liquid(position)
    }
    fn dungeon_gravity(&self, dungeon_id: u16) -> Option<f32> {
        if let Some(edited) = self.edits.as_deref().and_then(|edits| edits.gravity.get(&dungeon_id)) { return *edited; }
        self.storage.metadata.dungeon_gravity.get(&dungeon_id).copied()
    }
    fn dungeon_breathable(&self, dungeon_id: u16) -> Option<bool> {
        if let Some(edited) = self.edits.as_deref().and_then(|edits| edits.breathable.get(&dungeon_id)) { return *edited; }
        self.storage.metadata.dungeon_breathable.get(&dungeon_id).copied()
    }
    fn dungeon_protected(&self, dungeon_id: u16) -> bool {
        if let Some(edited) = self.edits.as_deref().and_then(|edits| edits.protected.get(&dungeon_id)) { return *edited; }
        self.storage.metadata.protected_dungeon_ids.contains(&dungeon_id)
    }
    fn set_dungeon(&mut self, dungeon_id: u16, change: crate::gameplay_lua::DungeonChange) {
        use crate::gameplay_lua::DungeonChange::*;
        let edits = self.edits_mut();
        match change {
            Gravity(value) => { edits.gravity.insert(dungeon_id, value); }
            Breathable(value) => { edits.breathable.insert(dungeon_id, value); }
            Protected(value) => { if dungeon_id != u16::MAX { edits.protected.insert(dungeon_id, value); } }
            Tiles(rect) => {
                let inside = edits.tiles.keys().copied().collect::<Vec<_>>();
                let inside = inside.into_iter().filter(|position| self.rect_has(&rect, *position)).collect::<Vec<_>>();
                let edits = self.edits_mut();
                for position in inside {
                    if let Some((tile, _)) = edits.tiles.get_mut(&position) { tile.dungeon_id = dungeon_id; }
                }
                edits.dungeon_ids.push((rect, dungeon_id));
            }
        }
    }
    fn modify_tile(
        &mut self,
        gameplay: &crate::root::GameplayDatabases,
        position: TilePos,
        modification: TileModification,
        creature: bool,
        force: bool,
    ) -> Result<bool> {
        use crate::gameplay_lua::GameplayTileView as View;
        use crate::world::tile_rules;
        let position = self.normalized(position);
        let Some((mut tile, mut liquid)) = self.tile_liquid(position)? else { return Ok(false) };
        if !force && View::dungeon_protected(self, tile.dungeon_id) { return Ok(false); }
        let tile_entity = View::tile_entity_occupied(self, position, false);
        let answer = tile_rules::applicability(gameplay, position, &tile, modification,
            || Ok(tile_rules::TileOccupants { tile_entity, creature }), |neighbor| self.tile(neighbor))?;
        if answer != TileModificationApplicability::Apply { return Ok(false); }
        tile_rules::apply(gameplay, &mut tile, &mut liquid, modification)?;
        self.edits_mut().tiles.insert(position, (tile, liquid));
        Ok(true)
    }
    fn tile_entity_occupied(&mut self, position: TilePos, include_ephemeral: bool) -> bool {
        let geometry = self.storage.metadata.geometry;
        let position = match self.storage.metadata.topology {
            WorldTopology::Cyclic => TilePos::new(geometry.xwrap_i32(position.x), position.y),
            WorldTopology::Barriered => position,
        };
        let occupancy = self.occupancy;
        occupancy.plants.get(&position).is_some_and(|ids| ids.iter().any(|id| include_ephemeral || !occupancy.ephemeral.contains(id)))
            || occupancy.objects.contains_key(&position)
            || occupancy.containers.contains_key(&position)
    }
    fn tile_object_entity(&mut self, position: TilePos) -> Option<Option<i32>> {
        let geometry = self.storage.metadata.geometry;
        let position = match self.storage.metadata.topology {
            WorldTopology::Cyclic => TilePos::new(geometry.xwrap_i32(position.x), position.y),
            WorldTopology::Barriered => position,
        };
        let occupancy = self.occupancy;
        Some(occupancy.objects.get(&position).and_then(|id| occupancy.object_handles.get(id))
            .or_else(|| occupancy.containers.get(&position).and_then(|id| occupancy.container_handles.get(id)))
            .map(|handle| handle.id.0))
    }
    fn light_sources(&mut self, region: [i32; 4]) -> Vec<crate::gameplay_lua::types::TileLightSource> {
        // Vanilla queries every entity overlapping the region; server-side
        // light state exists for Objects (see REMAINING_100.md section E).
        let occupancy = self.occupancy;
        let Some(service) = occupancy.object_service else { return Vec::new() };
        let geometry = self.storage.metadata.geometry;
        let cyclic = self.storage.metadata.topology == WorldTopology::Cyclic;
        let mut ids = BTreeSet::new();
        for x in region[0]..region[2] {
            let column = if cyclic { geometry.xwrap_i32(x) } else { x };
            ids.extend(occupancy.objects.range(TilePos::new(column, region[1])..TilePos::new(column, region[3])).map(|(_, id)| *id));
        }
        ids.into_iter().filter_map(|id| service.light_source(id)).map(|mut light| {
            // WorldGeometry::nearestTo(region.min, light.position).
            if cyclic { light.position[0] = geometry.nearest_to_f32(region[0] as f32, light.position[0]); }
            light
        }).collect()
    }
}

impl EntityWorldGrid for RuntimeEntityGrid<'_> {
    fn geometry(&self) -> WorldGeometry { self.storage.metadata.geometry }

    fn gameplay_tile_view(&mut self) -> Option<&mut dyn crate::gameplay_lua::GameplayTileView> { Some(self) }

    /// Exact per-tile collision kind; unloaded / outside tiles are Null.
    fn tile_collision(&mut self, position: TilePos) -> Result<u8> {
        Ok(self.tile(position)?.map_or(0, |tile| tile.collision))
    }

    /// `WorldImpl::liquidLevel(region)`: every liquid counts towards the
    /// level, only the most common one is reported.
    fn liquid_level(&mut self, region: [f32; 4]) -> Result<(u8, f32)> {
        let [x_min, y_min, x_max, y_max] = region;
        if x_max <= x_min || y_max <= y_min { return Ok((EMPTY_LIQUID_ID, 0.0)); }
        let mut total_space = 0.0f32;
        let mut totals: BTreeMap<u8, f32> = BTreeMap::new();
        for x in x_min.floor() as i32..x_max.ceil() as i32 {
            for y in y_min.floor() as i32..y_max.ceil() as i32 {
                let (cx, cy) = (x as f32, y as f32);
                let incidence = ((cx + 1.0).min(x_max) - cx.max(x_min)) * ((cy + 1.0).min(y_max) - cy.max(y_min));
                total_space += incidence;
                if let Some((_, Some(liquid))) = self.tile_liquid(TilePos::new(x, y))? {
                    if liquid.liquid_id != EMPTY_LIQUID_ID {
                        *totals.entry(liquid.liquid_id).or_default() += liquid.level.min(1.0) * incidence;
                    }
                }
            }
        }
        let mut total = 0.0f32;
        let mut maximum = 0.0f32;
        let mut maximum_id = EMPTY_LIQUID_ID;
        for (id, level) in totals {
            total += level;
            if level > maximum { maximum = level; maximum_id = id; }
        }
        Ok((maximum_id, total / total_space))
    }

    fn gravity_at(&mut self, position: Vec2<f32>) -> Result<f32> {
        let tile = self.tile(TilePos::new(position.x.round() as i32, position.y.round() as i32))?;
        Ok(tile.and_then(|tile| self.storage.metadata.dungeon_gravity.get(&tile.dungeon_id).copied())
            .unwrap_or(self.base_gravity))
    }

    fn liquid_percentage(&mut self, position: Vec2<f32>, bounds: [f32; 4]) -> Result<f32> {
        let min_x = position.x + bounds[0];
        let min_y = position.y + bounds[1];
        let max_x = position.x + bounds[2];
        let max_y = position.y + bounds[3];
        let total_width = (max_x - min_x).max(0.0);
        let total_height = (max_y - min_y).max(0.0);
        let total_space = total_width * total_height;
        if total_space <= 0.0 { return Ok(0.0); }
        let mut liquid_space = 0.0f32;
        for raw_x in min_x.floor() as i32..max_x.ceil() as i32 {
            for y in min_y.floor() as i32..max_y.ceil() as i32 {
                let cell_min_x = raw_x as f32;
                let cell_min_y = y as f32;
                let overlap_x = (max_x.min(cell_min_x + 1.0) - min_x.max(cell_min_x)).max(0.0);
                let overlap_y = (max_y.min(cell_min_y + 1.0) - min_y.max(cell_min_y)).max(0.0);
                let overlap = overlap_x * overlap_y;
                if overlap <= 0.0 { continue; }
                if let Some((_, Some(liquid))) = self.tile_liquid(TilePos::new(raw_x, y))? {
                    if liquid.liquid_id != EMPTY_LIQUID_ID {
                        liquid_space += liquid.level.min(1.0).max(0.0) * overlap;
                    }
                }
            }
        }
        Ok((liquid_space / total_space).clamp(0.0, 1.0))
    }
}

/// See `RustWorldRuntime::static_entity_table`; each with the revisions it
/// was made for.
#[derive(Default)]
struct StaticEntityTables {
    placed: Option<((u64, u64), BTreeMap<i32, GameplayEntitySnapshot>)>,
    whole: Option<(u64, Arc<BTreeMap<i32, GameplayEntitySnapshot>>)>,
}

/// An entity of which only the id and type are known yet.
fn unplaced_entity(entity_id: i32, entity_type: crate::entity::EntityType) -> GameplayEntitySnapshot {
    GameplayEntitySnapshot {
        id: EntityId(entity_id), entity_type: entity_type.name(), archetype: None, position: None, velocity: None,
        collision_bounds: None, meta_bound_box: None, persistent: true, damage_team: None, aggressive: false,
        name: None, species: None, gender: None, description: None, extra: None,
    }
}

/// Complete state owned by one Rust World actor.
///
/// W1 deterministic state and W2 storage are intentionally colocated here.
/// No caller can obtain a mutable reference to metadata, sectors, timers or
/// properties; every mutation is serialized through `WorldActor`.
pub struct RustWorldRuntime {
    kernel: WorldKernel,
    storage: Option<PersistentWorldState>,
    metrics: WorldRuntimeMetrics,
    attached_clients: BTreeSet<u64>,
    /// ClientInfo::activeSectors: the sectors each client keeps up to date.
    /// Unknown until its first WorldClientState.
    client_sectors: BTreeMap<u64, BTreeSet<SectorPos>>,
    entities: EntityArena,
    server_entities: ServerEntityRuntime,
    pending_entity_packets: BTreeMap<u64, PendingEntityPackets>,
    root: Option<Arc<RustRoot>>,
    item_drops: Option<Arc<ItemDropService>>,
    item_drop_handles: BTreeMap<u64, EntityHandle>,
    item_drop_by_entity: Arc<BTreeMap<i32, u64>>,
    /// WorldServer::queueTileUpdates: tiles changed outside the packet-driven
    /// paths (TileEntity material spaces) sent on the next tick.
    pending_tile_updates: BTreeSet<TilePos>,
    containers: Option<Arc<ContainerService>>,
    container_handles: BTreeMap<u64, EntityHandle>,
    objects: Option<Arc<ObjectService>>,
    object_handles: BTreeMap<u64, EntityHandle>,
    /// Objects with scripts or an animator (see `runtime/scripted_objects.rs`).
    scripted_objects: BTreeMap<u64, scripted_objects::ScriptedObject>,
    scripted_entities: BTreeMap<i32, u64>,
    /// Scripted Objects with wire nodes: what the WireProcessor visits.
    wired_objects: BTreeSet<u64>,
    /// See `runtime/loaded_objects.rs`; made on first use.
    placed_objects: Option<loaded_objects::SectorIndex>,
    placed_plants: Option<loaded_objects::SectorIndex>,
    /// The `loaded_objects` that `discover_scripted_objects` went over last.
    discovered_objects: Option<Arc<[u64]>>,
    /// Objects and containers already looked at for a script or animator.
    scripted_checked: BTreeSet<u64>,
    /// Scripted Objects whose image keys changed outside their script.
    scripted_dirty: BTreeSet<i32>,
    /// `fidelitySettings.medium.wiringUpdate`, read on first use.
    wiring_cadence: Option<(u64, u64)>,
    retired_scripted_objects: Vec<scripted_objects::ScriptedObject>,
    object_by_root: BTreeMap<TilePos, u64>,
    object_by_space: BTreeMap<TilePos, u64>,
    /// Support dependency index for Object::checkBroken. Unlike rootSource,
    /// every configured anchor participates regardless of ObjectConfig::rooting.
    /// This mirrors WorldServer::checkEntityBreaks querying TileEntities near a
    /// changed tile without restoring per-tick Object anchor polling.
    object_by_support: BTreeMap<TilePos, BTreeSet<u64>>,
    container_by_space: BTreeMap<TilePos, u64>,
    /// Container root tiles (Object::tilePosition).
    container_roots: BTreeMap<u64, TilePos>,
    /// Anchor tiles -> containers, for `Object::checkBroken`.
    container_by_support: BTreeMap<TilePos, BTreeSet<u64>>,
    /// Container Object TileEntity authority (see `runtime/container_tiles.rs`).
    container_tile_entities: BTreeMap<u64, crate::item::ObjectState>,
    damaged_containers: BTreeSet<u64>,
    plants: BTreeMap<i32, RuntimePlantState>,
    plant_by_root: BTreeMap<TilePos, i32>,
    /// Exact `entitiesAtTile` acceleration for Plant spaces. Multiple
    /// ephemeral grasses/bushes may overlap a tile, so retain every entity.
    plant_by_space: BTreeMap<TilePos, BTreeSet<i32>>,
    /// Support dependency index for `checkEntityBreaks`. Unlike rootSource,
    /// this deliberately includes ephemeral Plants: Vanilla skips ephemeral
    /// roots in `updateTileEntityTiles` but still checks them when support
    /// terrain changes.
    plant_by_support: BTreeMap<TilePos, BTreeSet<i32>>,
    plant_ephemeral: BTreeSet<i32>,
    /// Only damaged Plants need per-tick TileDamageStatus recovery. This keeps
    /// idle worlds O(damaged plants) rather than O(all ~1500 generated Plants).
    damaged_plants: BTreeSet<i32>,
    /// Same event-driven recovery set for generic Objects. Vanilla recovers
    /// `EntityTileDamageStatus` every update, but healthy Objects need no work.
    damaged_objects: BTreeSet<u64>,
    tile_entity_roots: BTreeMap<TilePos, TilePos>,
    destroyed_plants: BTreeSet<Arc<str>>,
    /// Plants created after generation, by entity id (`Plants.json:live`).
    live_plants: BTreeMap<i32, LivePlantRecord>,
    /// Plants that broke and kept a stump: persistence key -> first removed
    /// segment (`Plants.json:cut`).
    cut_plants: BTreeMap<Arc<str>, i32>,
    /// Falling tree parts (Vanilla PlantDrop), by entity id. Not persisted.
    plant_drops: BTreeMap<i32, plant_drops::RuntimePlantDrop>,
    plant_store_path: Option<PathBuf>,
    /// Vanilla FarmableObject schedules a valid tree Plant for insertion two
    /// World ticks after breaking the sapling.  Pending entries are actor-local
    /// just like WorldServer timers; no half-registered EntityId is published.
    pending_farmable_trees: Vec<PendingFarmableTree>,
    /// Direct port of Vanilla WorldServer::m_liquidEngine. The engine itself
    /// is temporarily moved out while W2 is lent through W2LiquidWorld, which
    /// keeps RustWorldRuntime free of self-referential pointers.
    liquid_engine: Option<LiquidCellEngine>,
    liquid_update_period: u64,
    liquid_update_phase: u64,
    liquid_client_regions: BTreeMap<u64, Vec<NoProcessingLimitRegion>>,
    /// Direct port of Vanilla WorldServer::m_fallingBlocksAgent (sand, gravel).
    /// Moved out during its update like `liquid_engine`.
    falling_blocks: Option<FallingBlocksAgent>,
    /// Cached gameplay Lua entity-type table keyed by EntityArena membership
    /// revision (interior mutability: the snapshot builder takes `&self`).
    gameplay_static_entities: std::sync::Mutex<StaticEntityTables>,
    /// Object id -> (position, meta bound box, object name) for script queries.
    gameplay_object_spatial: BTreeMap<u64, (Vec2<f32>, [f32; 4], Arc<str>)>,
    /// `Object::metaBoundBox` of every indexed ContainerObject.
    container_bounds: BTreeMap<u64, [f32; 4]>,
    /// Object id -> lounge anchors / status effect area (only Objects that
    /// have either).
    gameplay_object_environment: BTreeMap<u64, Arc<crate::entity::environment::ObjectEnvironment>>,
    /// Server-master Projectiles (src/world/runtime/projectiles.rs).
    projectiles: projectiles::ProjectileRuntime,
    gameplay_object_revision: u64,
    falling_blocks_update_period: u64,
    falling_blocks_update_phase: u64,
    world_underground_level: f32,
    world_threat_level: f32,
    /// world.enqueuePlacement requests (queued_placement.rs).
    queued_placements: Vec<queued_placement::QueuedPlacement>,
    last_placement_step: Option<u64>,
    /// WorldTemplate seed (seedFor / dungeon placement from scripts).
    world_seed: u64,
    world_gravity: f32,
    world_breathable: bool,
    /// Vanilla Sky day length from the immutable generation manifest.
    /// `None` means this runtime has no faithful persistent Sky clock source.
    world_day_length: Option<f32>,
    weather: Option<crate::world::weather::WeatherAuthority>,
    /// Ship Sky flight state (Vanilla `Sky` startFlying / stopFlyingAt).
    pub(crate) flight_sky: Option<crate::world::sky::FlightSky>,
    live_spawner: Option<crate::entity::cell_spawn::LiveSpawner>,
    /// WorldServer::setSpawningEnabled (instance worlds' spawningEnabled).
    pub(crate) spawning_enabled: bool,
    /// `WorldServer::removeEntity(id, andDie = true)` requests from admin
    /// commands; the next entity pass removes them like a death.
    pending_entity_removals: Vec<i32>,
    /// Vanilla's loaded area (engine.vanilla_loaded_area) and its view for
    /// this tick.
    loaded_area: Option<crate::world::loaded_area::LoadedArea>,
    /// Ticks the overloaded World skipped since the last loaded-area tick.
    lost_ticks: u64,
    /// Regions the World's template dungeons were placed in, when it loads
    /// for the first time after generation; activated with the loaded area.
    initial_dungeon_regions: Vec<[i32; 4]>,
    /// Persistent server entities of unloaded sectors (WorldStorage entity
    /// sectors): diskStore records by sector, re-created when it loads.
    stored_entities: BTreeMap<crate::world::loaded_area::Sector, Vec<serde_json::Value>>,
    /// The entities outside the loaded area were stored before the first tick.
    unloaded_entities_stowed: bool,
    loaded_area_view: Arc<crate::world::loaded_area::LoadedAreaView>,
    /// Instance `useUniverseClock`; `None`: decided by the World kind.
    pub(crate) universe_clock_override: Option<bool>,
    /// `Sky::m_clockTrackingTime`.
    universe_clock_tracking: Option<f64>,
    /// `ageItemsEvery` / `itemAgeMultiplier` by container object name.
    container_age_config: BTreeMap<String, (f64, f64)>,
    spawn_day_transition: f32,
    native_requests: Vec<crate::world::provider::NativeRequest>,
    /// Vanilla WorldServer `m_damageManager` (server-authoritative hits).
    damage_manager: crate::combat::DamageManager,
    /// WorldServer::setupForceRegions (worldEdgeForceRegions).
    edge_force_regions: Vec<crate::entity::physics::force_regions::ForceRegionEntry>,
    template_info: Arc<crate::gameplay_lua::types::WorldTemplateInfo>,
    /// The terrestrial layout while it is being terraformed (built on first use).
    terraform_layout: Option<Box<crate::worldgen::TerraformLayout>>,
    client_combat: client_combat::ClientCombatRuntime,
    native_parameters: Value,
    /// WorldParameters `environmentStatusEffects`.
    world_environment_status_effects: Arc<[String]>,
    native_bounds: BTreeMap<(String, u64, String), [f32; 4]>,
}

impl RustWorldRuntime {
    pub fn ephemeral(world_id: WorldId) -> Self {
        Self {
            kernel: WorldKernel::new(world_id),
            storage: None,
            metrics: WorldRuntimeMetrics::new(),
            attached_clients: BTreeSet::new(),
            client_sectors: BTreeMap::new(),
            entities: EntityArena::default(),
            server_entities: ServerEntityRuntime::default(),
            pending_entity_packets: BTreeMap::new(),
            root: None,
            item_drops: None,
            item_drop_handles: BTreeMap::new(),
            item_drop_by_entity: Arc::new(BTreeMap::new()),
            pending_tile_updates: BTreeSet::new(),
            containers: None,
            container_handles: BTreeMap::new(),
            objects: None,
            object_handles: BTreeMap::new(),
            scripted_objects: BTreeMap::new(),
            scripted_entities: BTreeMap::new(),
            wired_objects: BTreeSet::new(),
            placed_objects: None,
            placed_plants: None,
            discovered_objects: None,
            scripted_checked: BTreeSet::new(),
            scripted_dirty: BTreeSet::new(),
            wiring_cadence: None,
            retired_scripted_objects: Vec::new(),
            object_by_root: BTreeMap::new(),
            object_by_space: BTreeMap::new(),
            object_by_support: BTreeMap::new(),
            container_by_space: BTreeMap::new(),
            container_roots: BTreeMap::new(),
            container_by_support: BTreeMap::new(),
            container_tile_entities: BTreeMap::new(),
            damaged_containers: BTreeSet::new(),
            plants: BTreeMap::new(),
            plant_by_root: BTreeMap::new(),
            plant_by_space: BTreeMap::new(),
            plant_by_support: BTreeMap::new(),
            plant_ephemeral: BTreeSet::new(),
            damaged_plants: BTreeSet::new(),
            damaged_objects: BTreeSet::new(),
            tile_entity_roots: BTreeMap::new(),
            destroyed_plants: BTreeSet::new(),
            live_plants: BTreeMap::new(),
            cut_plants: BTreeMap::new(),
            plant_drops: BTreeMap::new(),
            plant_store_path: None,
            pending_farmable_trees: Vec::new(),
            liquid_engine: None,
            liquid_update_period: 1,
            liquid_update_phase: 0,
            liquid_client_regions: BTreeMap::new(),
            falling_blocks: None,
            gameplay_static_entities: Default::default(),
            gameplay_object_spatial: BTreeMap::new(),
            container_bounds: BTreeMap::new(),
            gameplay_object_environment: BTreeMap::new(),
            projectiles: Default::default(),
            gameplay_object_revision: 0,
            falling_blocks_update_period: 1,
            falling_blocks_update_phase: 0,
            world_underground_level: 0.0,
            world_threat_level: 1.0,
            queued_placements: Vec::new(),
            last_placement_step: None,
            world_seed: 0,
            world_gravity: 80.0,
            world_breathable: true,
            world_day_length: None,
            weather: None,
            live_spawner: None,
            spawning_enabled: true,
            pending_entity_removals: Vec::new(),
            loaded_area: None,
            lost_ticks: 0,
            initial_dungeon_regions: Vec::new(),
            stored_entities: BTreeMap::new(),
            unloaded_entities_stowed: false,
            loaded_area_view: Arc::new(crate::world::loaded_area::LoadedAreaView::everything()),
            universe_clock_override: None,
            flight_sky: None,
            universe_clock_tracking: None,
            container_age_config: BTreeMap::new(),
            native_bounds: BTreeMap::new(),
            native_parameters: Value::Null,
            world_environment_status_effects: Arc::from(Vec::new()),
            spawn_day_transition: 0.0,
            native_requests: Vec::new(),
            damage_manager: crate::combat::DamageManager::new(),
            edge_force_regions: Vec::new(),
            terraform_layout: None,
            template_info: Default::default(),
            client_combat: Default::default(),
        }
    }

    pub fn persistent(
        metadata: RustWorldMetadata,
        repository: Arc<RustWorldRepository>,
        root: Option<Arc<RustRoot>>,
        maximum_cached_sectors: usize,
    ) -> Result<Self> {
        Self::persistent_with_engine(
            metadata,
            repository,
            root,
            None,
            None,
            None,
            EngineConfig::default(),
            maximum_cached_sectors,
        )
    }

    pub fn persistent_with_engine(
        mut metadata: RustWorldMetadata,
        repository: Arc<RustWorldRepository>,
        root: Option<Arc<RustRoot>>,
        item_drops: Option<Arc<ItemDropService>>,
        containers: Option<Arc<ContainerService>>,
        objects: Option<Arc<ObjectService>>,
        engine: EngineConfig,
        maximum_cached_sectors: usize,
    ) -> Result<Self> {
        metadata.validate()?;
        let world_id = WorldId::parse(&metadata.world_key)
            .with_context(|| format!("parse Rust World id '{}'", metadata.world_key))?;
        let geometry = metadata.geometry;
        let mut server_entities =
            ServerEntityRuntime::new_with_config(geometry, engine.clone())?;
        let mut entities = EntityArena::default();
        let plant_store_path = repository.runtime_directory(&metadata.world_key).join("Plants.json");
        let (destroyed_plants, live_plant_records, cut_plants) = load_destroyed_plants(&plant_store_path, repository.writeback().map(Arc::as_ref))?;
        let generation_manifest = repository.load_generation_manifest(&metadata.world_key)?;
        let mut live_spawner = None;
        let mut spawn_day_transition = 0.0;
        // `/sky.config:dayTransitionTime` for Sky::dayCycle.
        let sky_transition = root.as_ref().and_then(|root| root.assets().read_json("/sky.config").ok())
            .and_then(|sky| sky.get("dayTransitionTime").and_then(Value::as_f64)).unwrap_or(0.0) as f32;
        if let (Some(root), Some(manifest)) = (root.as_ref(), generation_manifest.as_ref()) {
            if let Some(biomes) = manifest.region_data.get("biomes").filter(|value| value.is_array()) {
                let policy = crate::entity::cell_spawn::SpawnPolicy::compile(root.assets().read_json("/spawning.config")?.as_ref())?;
                live_spawner = Some(crate::entity::cell_spawn::LiveSpawner::new(policy, biomes, manifest.seeds.root)?);
                spawn_day_transition = root.assets().read_json("/sky.config")?
                    .get("dayTransitionTime").and_then(Value::as_f64).context("sky.config.dayTransitionTime missing")? as f32;
                if !spawn_day_transition.is_finite() || spawn_day_transition < 0.0 {
                    bail!("invalid sky.config.dayTransitionTime");
                }
            }
        }
        let mut plants = BTreeMap::new();
        // ServerEntities.json: persistent Monsters/NPCs; when present the
        // Generation.json dungeon actors were already created once.
        let stored_entities = match entity_store::read_store(repository.as_ref(), &metadata.world_key) {
            Ok(stored) => stored,
            Err(error) => { tracing::error!(world = %metadata.world_key, %error, "server entity store unreadable; dungeon actors respawn"); None }
        };
        if let Some(root_ref) = root.as_ref() {
            spawn_generation_entities(
                &mut server_entities,
                &mut entities,
                root_ref,
                repository.as_ref(),
                &metadata,
                &destroyed_plants,
                &cut_plants,
                &mut plants,
                containers.as_deref(),
                objects.as_deref(),
                live_spawner.is_none() && !engine.native_monsters,
                stored_entities.as_ref().is_some_and(|stored| stored.generation_actors_spawned),
            )?;
            if let Some(stored) = stored_entities.as_ref() {
                let level = generation_manifest.as_ref().map(|m| m.threat_level).filter(|l| l.is_finite() && *l >= 0.0).unwrap_or(1.0);
                let restored = entity_store::restore_entities(&mut server_entities, &mut entities, root_ref, metadata.geometry, level, stored);
                tracing::info!(world = %metadata.world_key, restored, stored = stored.entities.len(), "persistent server entities restored");
            }
        }
        let mut item_drop_handles = BTreeMap::new();
        let mut item_drop_by_entity = BTreeMap::new();
        if let Some(service) = item_drops.as_ref() {
            register_persisted_item_drops(
                service,
                &mut server_entities,
                &mut entities,
                &mut item_drop_handles,
                &mut item_drop_by_entity,
            )?;
        }

        let mut container_handles = BTreeMap::new();
        if let Some(service) = containers.as_ref() {
            register_persisted_containers(
                service,
                &mut server_entities,
                &mut entities,
                &mut container_handles,
            )?;
        }

        let mut object_handles = BTreeMap::new();
        if let Some(service) = objects.as_ref() {
            register_persisted_objects(
                service,
                &mut server_entities,
                &mut entities,
                &mut object_handles,
            )?;
        }

        let preload_positions = if engine.world_loading == WorldLoadingPolicy::All {
            repository.list_sectors(&metadata.world_key)?
        } else {
            Vec::new()
        };
        let cache_capacity = maximum_cached_sectors.max(preload_positions.len()).max(1);
        let mut cache = SectorCache::new(SectorCacheConfig {
            maximum_sectors: cache_capacity,
        })?;
        let active_damage_before_preload = metadata.active_damaged_blocks.len();
        for position in &preload_positions {
            let sector = repository.load_sector(&metadata.world_key, *position)?;
            metadata.active_damaged_blocks.extend(sector_damage_positions(&sector, geometry));
            let evicted = cache.insert(sector)?;
            if !evicted.is_empty() {
                bail!("engine.world_loading=all unexpectedly evicted a preloaded sector");
            }
        }
        if !preload_positions.is_empty() {
            tracing::info!(
                world = %metadata.world_key,
                sectors = preload_positions.len(),
                "eagerly loaded complete Rust World"
            );
        }

        let metadata_dirty = metadata.active_damaged_blocks.len() != active_damage_before_preload;
        let world_threat_level = generation_manifest.as_ref()
            .map(|manifest| manifest.threat_level)
            .filter(|level| level.is_finite() && *level >= 0.0)
            .unwrap_or(1.0);
        let world_gravity = generation_manifest.as_ref()
            .map(|manifest| manifest.gravity)
            .filter(|gravity| gravity.is_finite() && *gravity >= 0.0)
            .unwrap_or(80.0);
        let world_breathable = generation_manifest.as_ref()
            .and_then(|manifest| manifest.client_world_parameters.get("airless"))
            .and_then(Value::as_bool)
            .map(|airless| !airless)
            .unwrap_or(true);
        let world_underground_level = generation_manifest.as_ref()
            .and_then(|manifest| manifest.layers.iter().find(|layer| layer.name == "surface")
                .map(|layer| layer.minimum_height as f32)
                // WorldTemplate::undergroundLevel of floating dungeon worlds.
                .or_else(|| manifest.client_world_parameters.get("dungeonUndergroundLevel").and_then(Value::as_f64).map(|v| v as f32)))
            .unwrap_or(0.0);
        let world_day_length = generation_manifest.as_ref()
            // Sky::dayLength is the sky parameters' own; a terrestrial World's
            // come from its celestial parameters.
            .map(|manifest| manifest.sky_parameters.get("dayLength").and_then(Value::as_f64)
                .map_or(manifest.day_length, |length| length as f32))
            .filter(|day_length| day_length.is_finite() && *day_length > 0.0);
        let (liquid_engine, liquid_update_period, liquid_update_phase) =
            build_liquid_engine(root.as_deref())?;
        let (falling_blocks, falling_blocks_update_period, falling_blocks_update_phase) =
            falling::build_falling_blocks_agent(root.as_deref(), &format!("{world_id}"))?;
        let weather = root.as_ref()
            .map(|root| crate::world::weather::WeatherAuthority::from_generation(
                root.as_ref(), generation_manifest.as_ref(), world_underground_level,
            ))
            .transpose()?;

        let mut runtime = Self {
            client_combat: Default::default(),
            kernel: WorldKernel::new(world_id),
            storage: Some(PersistentWorldState {
                metadata,
                metadata_dirty,
                saved_properties_revision: 0,
                cache,
                repository,
            }),
            metrics: WorldRuntimeMetrics::new(),
            attached_clients: BTreeSet::new(),
            client_sectors: BTreeMap::new(),
            entities,
            server_entities,
            pending_entity_packets: BTreeMap::new(),
            root,
            item_drops,
            item_drop_handles,
            item_drop_by_entity: Arc::new(item_drop_by_entity),
            pending_tile_updates: BTreeSet::new(),
            containers,
            container_handles,
            objects,
            object_handles,
            scripted_objects: BTreeMap::new(),
            scripted_entities: BTreeMap::new(),
            wired_objects: BTreeSet::new(),
            placed_objects: None,
            placed_plants: None,
            discovered_objects: None,
            scripted_checked: BTreeSet::new(),
            scripted_dirty: BTreeSet::new(),
            wiring_cadence: None,
            retired_scripted_objects: Vec::new(),
            object_by_root: BTreeMap::new(),
            object_by_space: BTreeMap::new(),
            object_by_support: BTreeMap::new(),
            container_by_space: BTreeMap::new(),
            container_roots: BTreeMap::new(),
            container_by_support: BTreeMap::new(),
            container_tile_entities: BTreeMap::new(),
            damaged_containers: BTreeSet::new(),
            plants,
            plant_by_root: BTreeMap::new(),
            plant_by_space: BTreeMap::new(),
            plant_by_support: BTreeMap::new(),
            plant_ephemeral: BTreeSet::new(),
            damaged_plants: BTreeSet::new(),
            damaged_objects: BTreeSet::new(),
            tile_entity_roots: BTreeMap::new(),
            destroyed_plants,
            live_plants: BTreeMap::new(),
            cut_plants,
            plant_drops: BTreeMap::new(),
            plant_store_path: Some(plant_store_path),
            pending_farmable_trees: Vec::new(),
            liquid_engine,
            liquid_update_period,
            liquid_update_phase,
            liquid_client_regions: BTreeMap::new(),
            falling_blocks,
            gameplay_static_entities: Default::default(),
            gameplay_object_spatial: BTreeMap::new(),
            container_bounds: BTreeMap::new(),
            gameplay_object_environment: BTreeMap::new(),
            projectiles: Default::default(),
            gameplay_object_revision: 0,
            falling_blocks_update_period,
            falling_blocks_update_phase,
            world_underground_level,
            world_threat_level,
            queued_placements: Vec::new(),
            last_placement_step: None,
            world_seed: generation_manifest.as_ref().map_or(0, |m| m.seeds.root),
            world_gravity,
            world_breathable,
            world_day_length,
            weather,
            live_spawner,
            spawning_enabled: true,
            pending_entity_removals: Vec::new(),
            loaded_area: None,
            lost_ticks: 0,
            initial_dungeon_regions: Vec::new(),
            stored_entities: BTreeMap::new(),
            unloaded_entities_stowed: false,
            loaded_area_view: Arc::new(crate::world::loaded_area::LoadedAreaView::everything()),
            universe_clock_override: None,
            flight_sky: None,
            universe_clock_tracking: None,
            container_age_config: BTreeMap::new(),
            native_bounds: BTreeMap::new(),
            native_parameters: generation_manifest.as_ref().map(|m| m.client_world_parameters.clone()).unwrap_or(Value::Null),
            world_environment_status_effects: generation_manifest.as_ref()
                .and_then(|m| m.client_world_parameters.get("environmentStatusEffects"))
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect::<Vec<_>>())
                .unwrap_or_default().into(),
            spawn_day_transition,
            native_requests: Vec::new(),
            damage_manager: crate::combat::DamageManager::new(),
            edge_force_regions: Vec::new(),
            terraform_layout: None,
            template_info: Arc::new(generation_manifest.as_ref().map(|m| {
                let mut info = crate::gameplay_lua::types::WorldTemplateInfo::from_manifest(
                    &m.client_world_parameters, m.layers.iter().find(|l| l.name == "surface").map(|l| l.base_height), &m.region_data);
                info.sky_light = crate::world::cellular_light::SkyLight::from_sky_parameters(&m.sky_parameters, sky_transition);
                info
            }).unwrap_or_default()),
        };
        // WorldServer::readMetadata: persisted worldProperties.
        {
            let storage = runtime.storage.as_ref().context("persistent World storage")?;
            let properties = storage.repository.load_world_properties(&storage.metadata.world_key)?;
            runtime.kernel.restore_properties(properties);
        }
        let world = runtime.world_id().to_string();
        let timed = |step: &str, started: std::time::Instant| {
            tracing::info!(world = %world, step, elapsed_ms = started.elapsed().as_millis() as u64,
                live_heap_mb = crate::diagnostics::heap::live_megabytes(), "World load step finished");
        };
        let started = std::time::Instant::now();
        runtime.init_world_server_defaults()?;
        timed("world server defaults", started);
        let started = std::time::Instant::now();
        runtime.restore_live_plants(live_plant_records)?;
        timed("restore plants", started);
        let started = std::time::Instant::now();
        runtime.rebuild_tile_entity_roots()?;
        timed("tile entity index", started);
        let started = std::time::Instant::now();
        runtime.connect_generation_wire_groups()?;
        timed("wire groups", started);
        Ok(runtime)
    }

    pub fn world_id(&self) -> &WorldId {
        self.kernel.world_id()
    }

    pub fn world_step(&self) -> u64 {
        self.kernel.clock().step().0
    }

    /// One World property (Vanilla `World::getProperty`), e.g. the combat
    /// switches `invinciblePlayers`, `flux.pvp`, `flux.invincibleEntities`.
    pub(crate) fn kernel_property(&self, key: &str) -> Option<Value> {
        self.kernel.properties_snapshot().get(key).cloned()
    }

    // Uninit scripts can still release NPC toys and contact other live entities.
    // Detach only the retiring entity while Lua has access to its peers.
    fn uninit_server_entity(
        &mut self,
        lua: &mut WorldGameplayLuaRuntime,
        id: crate::game::EntityId,
        snapshot: &Arc<GameplayWorldSnapshot>,
    ) -> Result<()> {
        let mut lender = scripted_objects::ScriptedObjectLender {
            objects: &mut self.scripted_objects,
            entities: &self.scripted_entities,
            dirty: &mut self.scripted_dirty,
        };
        let _lent = lua.lend_objects(&mut lender)?;
        self.server_entities.with_detached_entity(id, |entity, peers| {
            lua.remove_entity_with_peers(entity, snapshot.clone(), peers)
        }).transpose()?;
        Ok(())
    }

    /// Bound box of the Player standing poly: `humanoid.config`
    /// movementParameters merged with `/player.config` movementParameters.
    /// Read once per process; assets do not change at runtime.
    fn player_collision_bounds(&self) -> Option<[f32; 4]> {
        static BOUNDS: std::sync::OnceLock<Option<[f32; 4]>> = std::sync::OnceLock::new();
        *BOUNDS.get_or_init(|| {
            let root = self.root.as_ref()?;
            let poly_of = |path: &str| root.assets().read_json(path).ok()
                .and_then(|c| c.get("movementParameters").and_then(|m| m.get("standingPoly").or_else(|| m.get("collisionPoly"))).cloned());
            let poly = poly_of("/player.config").or_else(|| poly_of("/humanoid.config"))?;
            let points = poly.as_array()?;
            let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
            for p in points {
                let (x, y) = (p.get(0)?.as_f64()? as f32, p.get(1)?.as_f64()? as f32);
                b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
            }
            (!points.is_empty()).then_some(b)
        })
    }

    pub(crate) fn gameplay_lua_snapshot(&self, step: WorldStep) -> Result<Arc<GameplayWorldSnapshot>> {
        let storage = self.storage.as_ref().context("gameplay Lua requires persistent World storage")?;
        let area = self.loaded_area_view.clone();
        let near_objects = self.objects_within(&area);
        let static_entities = self.static_entity_table(&area, &near_objects)?;
        let mut entities = BTreeMap::new();
        if let Some(drops) = self.item_drops.as_ref() {
            for (drop_id, position, bounds, name) in drops.spatial() {
                if !area.position_active(position) { continue; }
                let Some(handle) = self.item_drop_handles.get(&drop_id) else { continue; };
                entities.insert(handle.id.0, GameplayEntitySnapshot {
                    id: handle.id,
                    entity_type: "itemDrop",
                    archetype: Some(name),
                    position: Some(Vec2::new(position[0], position[1])),
                    velocity: None,
                    collision_bounds: Some(bounds),
                    meta_bound_box: None,
                    persistent: false,
                    damage_team: Some(crate::combat::EntityDamageTeam::default()),
                    aggressive: false,
                    name: None,
                    species: None,
                    gender: None,
                    description: None,
                    extra: None,
                });
            }
        }
        // Entities outside the loaded area are left out (see the retain
        // below); checked first so their entries are never built.
        for entity in self.server_entities.entities() {
            if !area.position_active([entity.transform.position.x, entity.transform.position.y]) { continue; }
            entities.insert(entity.handle.id.0, GameplayEntitySnapshot::of_server_entity(entity)?);
        }
        for (entity_id, (handle, projectile)) in self.projectiles.live_iter() {
            let p = projectile.position();
            if !area.position_active([p[0], p[1]]) { continue; }
            entities.insert(*entity_id, GameplayEntitySnapshot {
                id: handle.id,
                entity_type: "projectile",
                archetype: Some(Arc::from(projectile.type_name())),
                position: Some(Vec2::new(p[0], p[1])),
                velocity: Some(Vec2::new(projectile.mc.velocity[0], projectile.mc.velocity[1])),
                collision_bounds: Some(projectile.bound_box()),
                meta_bound_box: None,
                persistent: false,
                damage_team: Some(projectile.team),
                aggressive: false,
                name: None,
                species: None,
                gender: None,
                description: None,
                extra: None,
            });
        }
        entities.retain(|_, entry| entry.position.is_none_or(|p| area.position_active([p.x, p.y])));
        // Client-mastered vehicles (Vehicle::name is the type name).
        for (entity_id, name, position) in self.client_combat.vehicles() {
            if !area.position_active([position.x, position.y]) { continue; }
            let mut entry = static_entities.get(&entity_id).cloned().unwrap_or_else(|| GameplayEntitySnapshot {
                id: EntityId(entity_id), entity_type: "vehicle", archetype: None, position: None, velocity: None,
                collision_bounds: None, meta_bound_box: None, persistent: false, damage_team: None, aggressive: false,
                name: None, species: None, gender: None, description: None, extra: None,
            });
            entry.archetype = Some(Arc::from(name));
            entry.position = Some(position);
            entities.insert(entity_id, entry);
        }
        let player_bounds = self.player_collision_bounds();
        for (entity_id, position) in self.server_entities.player_positions() {
            if let Some(known) = static_entities.get(&entity_id) { entities.entry(entity_id).or_insert_with(|| known.clone()); }
            crate::gameplay_lua::types::record_player_position(&mut entities, entity_id, position);
            if let Some(entry) = entities.get_mut(&entity_id) {
                // Player::collisionArea: the movement collision poly's bound
                // box. world.entityQuery (boundMode CollisionArea) tests it,
                // not the bare position (bossdoor playerQueryArea).
                if let Some(player) = self.client_combat.player(entity_id) {
                    entry.velocity = Some(player.movement.velocity);
                    entry.collision_bounds = player.movement.poly.bound_box();
                    entry.meta_bound_box = Some(player.meta_bound_box());
                    let mut extra = player.gameplay_extra();
                    extra.player = entry.extra.as_ref().and_then(|extra| extra.player.clone());
                    entry.extra = Some(Arc::new(extra));
                }
                if entry.collision_bounds.is_none() { entry.collision_bounds = player_bounds; }
                if entry.damage_team.is_none() { entry.damage_team = self.entities.player_damage_team(entity_id); }
                // world.entityName / entitySpecies / entityGender of a Player
                // (its HumanoidIdentity), e.g. dialog <entityname> tags.
                if let Some(identity) = self.entities.player_identity(entity_id) {
                    entry.name = Some(Arc::from(identity.name.as_str()));
                    entry.species = Some(Arc::from(identity.species.as_str()));
                    entry.gender = Some(Arc::from(if identity.gender == 0 { "male" } else { "female" }));
                }
            }
        }
        Ok(Arc::new(GameplayWorldSnapshot {
            world_id: self.world_id().to_string(),
            step,
            geometry: storage.metadata.geometry,
            world_gravity: self.world_gravity,
            world_breathable: self.world_breathable,
            epoch_time: storage.metadata.epoch_time,
            day_length: self.world_day_length,
            underground_level: self.world_underground_level,
            world_seed: self.world_seed,
            threat_level: self.world_threat_level,
            properties: self.kernel.properties_snapshot(),
            static_entities,
            entities,
            environment: Arc::new(self.world_environment(&near_objects)),
            template: self.template_info.clone(),
            flying_type: self.flight_sky.as_ref().map_or("none", |sky| sky.flying_type_name()),
            warp_phase: self.flight_sky.as_ref().map_or("maintain", |sky| sky.warp_phase_name()),
            loaded_area: area,
        }))
    }

    /// The part of the scripts' entity table that changes only when entities
    /// come or go. Objects and Plants of loaded sectors are kept apart: they
    /// change rarely, while a projectile or an item drop comes every moment.
    /// Entities outside the loaded area do not exist for scripts (Vanilla:
    /// not in the EntityMap).
    fn static_entity_table(&self, area: &crate::world::loaded_area::LoadedAreaView, near_objects: &[u64])
        -> Result<Arc<BTreeMap<i32, GameplayEntitySnapshot>>> {
        let mut cache = self.gameplay_static_entities.lock()
            .map_err(|_| anyhow::anyhow!("gameplay entity cache poisoned"))?;
        let placed = (self.gameplay_object_revision, self.loaded_area.as_ref().map_or(0, |area| area.revision()));
        let members = self.entities.membership_revision();
        if cache.placed.as_ref().is_none_or(|(revision, _)| *revision != placed) {
            cache.placed = Some((placed, self.placed_entity_table(area, near_objects)));
            cache.whole = None;
        }
        if let Some((revision, table)) = cache.whole.as_ref() {
            if *revision == members { return Ok(table.clone()); }
        }
        let mut table = cache.placed.as_ref().map(|(_, table)| table.clone()).unwrap_or_default();
        for (entity_id, entity_type) in self.entities.moving_entity_types() {
            // These have a live entry, or none outside the loaded area.
            if entity_type != crate::entity::EntityType::Player && (self.projectiles.contains_live(entity_id)
                || self.server_entities.entity(EntityId(entity_id)).is_some()) { continue; }
            let mut entry = unplaced_entity(entity_id, entity_type);
            // Vanilla getTeam: Player from its replicated team, ItemDrop
            // keeps the default team. Others are unknown until their entity
            // authority exists.
            entry.damage_team = match entity_type {
                crate::entity::EntityType::Player => self.entities.player_damage_team(entity_id),
                crate::entity::EntityType::ItemDrop => Some(crate::combat::EntityDamageTeam::default()),
                _ => None,
            };
            if let Some(identity) = self.entities.player_identity(entity_id) {
                // Player::description (netStore m_description).
                entry.description = Some(Arc::from(identity.description.as_str()));
                entry.extra = Some(Arc::new(crate::gameplay_lua::GameplayEntityExtra {
                    player: Some((Arc::from(identity.unique_id.as_str()), identity.humanoid.clone())),
                    ..Default::default()
                }));
            }
            table.insert(entity_id, entry);
        }
        let table = Arc::new(table);
        cache.whole = Some((members, table.clone()));
        Ok(table)
    }

    /// Objects never move: their position, meta bound box and name belong in
    /// the shared table.
    fn placed_entity_table(&self, area: &crate::world::loaded_area::LoadedAreaView, near_objects: &[u64])
        -> BTreeMap<i32, GameplayEntitySnapshot> {
        let mut table = BTreeMap::new();
        for key in near_objects {
            let container_id = key & !scripted_objects::CONTAINER_SCRIPT_KEY;
            if container_id == *key {
                let Some(handle) = self.object_handles.get(key) else { continue; };
                let mut entry = unplaced_entity(handle.id.0, crate::entity::EntityType::Object);
                if let Some((position, bounds, name)) = self.gameplay_object_spatial.get(key) {
                    entry.position = Some(*position);
                    entry.collision_bounds = Some(*bounds);
                    entry.archetype = Some(name.clone());
                }
                table.insert(handle.id.0, entry);
                continue;
            }
            // ContainerObjects are Objects: Object::position is the tile
            // position (scripts locate pet tethers this way).
            let Some(handle) = self.container_handles.get(&container_id) else { continue; };
            let mut entry = unplaced_entity(handle.id.0, crate::entity::EntityType::Object);
            if let Some(position) = self.container_roots.get(&container_id) {
                entry.position = Some(Vec2::new(position.x as f32, position.y as f32));
                entry.collision_bounds = Some(self.container_bounds.get(&container_id).copied().unwrap_or([-1.0, -1.0, 1.0, 1.0]));
                // world.entityTypeName is Object::name for every
                // ContainerObject, scripted or not.
                entry.archetype = self.containers.as_ref().and_then(|service| service.object_name(container_id))
                    .or_else(|| self.scripted_objects.get(key).map(|s| s.trace_name.clone()));
            }
            table.insert(handle.id.0, entry);
        }
        // Plant::position is the tile position; Plant::metaBoundBox is the
        // bound box of its spaces grown by -1 / +2 (Plant::calcBoundBox).
        for entity_id in self.plants_within(area) {
            let Some(plant) = self.plants.get(&entity_id) else { continue; };
            let spaces = &plant.authority.spaces;
            let mut entry = unplaced_entity(entity_id, crate::entity::EntityType::Plant);
            entry.damage_team = Some(crate::combat::EntityDamageTeam::default());
            entry.position = Some(Vec2::new(plant.tile_position.x as f32, plant.tile_position.y as f32));
            entry.collision_bounds = Some(match (
                spaces.iter().map(|s| s.x).min(), spaces.iter().map(|s| s.y).min(),
                spaces.iter().map(|s| s.x).max(), spaces.iter().map(|s| s.y).max(),
            ) {
                (Some(x0), Some(y0), Some(x1), Some(y1)) =>
                    [x0 as f32 - 1.0, y0 as f32 - 1.0, x1 as f32 + 2.0, y1 as f32 + 2.0],
                _ => [-1.0, -1.0, 2.0, 2.0],
            });
            table.insert(entity_id, entry);
        }
        table
    }

    /// Per-tick environment view (lounge anchors, Object status areas,
    /// environment and weather status effects, lounging actors).
    fn world_environment(&self, near_objects: &[u64]) -> crate::entity::environment::WorldEnvironment {
        let mut environment = crate::entity::environment::WorldEnvironment {
            environment_status_effects: self.world_environment_status_effects.clone(),
            ..Default::default()
        };
        if let Some(weather) = self.weather.as_ref() {
            environment.weather_status_effects = weather.active_status_effects().into();
            environment.weather_wind = weather.wind();
            (environment.weather_ray_distance, environment.weather_ray_wind_influence) = weather.ray_check();
        }
        for object_id in near_objects {
            if let (Some(value), Some(handle)) = (self.gameplay_object_environment.get(object_id), self.object_handles.get(object_id)) {
                environment.objects.insert(handle.id.0, value.clone());
            }
        }
        environment.client_windows = self.server_entities.client_windows();
        for entity in self.server_entities.entities() {
            if let Some(vehicle) = entity.vehicle.as_ref() {
                environment.vehicle_anchors.insert(entity.handle.id.0, vehicle.lounge_anchors().into());
            }
            if let Some((anchorable, index)) = entity.movement_runtime.actor.as_ref().and_then(|a| a.anchor_state) {
                environment.lounging.entry(anchorable).or_default().push((entity.handle.id.0, index));
            }
        }
        for (vehicle, anchors) in self.client_combat.vehicle_anchors() {
            environment.vehicle_anchors.insert(vehicle, anchors.into());
        }
        // Client-master players sitting in vehicles and loungeable Objects.
        for (player, anchorable, index) in self.client_combat.player_anchors() {
            environment.lounging.entry(anchorable).or_default().push((player, index));
        }
        environment
    }

    /// WorldServer::setProperty: store and, when the value changed, send
    /// `UpdateWorldProperties` to every attached client.
    pub fn world_property(&self, key: &str) -> Option<&Value> { self.kernel.property(key) }

    pub fn set_property(&mut self, key: String, value: Value) -> WorldEvent {
        let changed = self.kernel.property(&key) != Some(&value);
        let packet = changed.then(|| world_properties_packet([(key.as_str(), &value)]));
        let event = self.kernel.set_property(key, value);
        if let Some(packet) = packet { self.enqueue_packets_to_all(vec![packet]); }
        event
    }

    /// Flux extension (Vanilla has no removal): clients receive `null`.
    pub fn remove_property(&mut self, key: &str) -> Option<WorldEvent> {
        let event = self.kernel.remove_property(key)?;
        self.enqueue_packets_to_all(vec![world_properties_packet([(key, &Value::Null)])]);
        Some(event)
    }


    pub fn schedule_timer(
        &mut self,
        label: String,
        after_steps: u64,
        repeat_every_steps: Option<u64>,
    ) -> Result<(TimerId, WorldEvent)> {
        self.kernel
            .schedule_timer(label, after_steps, repeat_every_steps)
    }

    pub fn cancel_timer(&mut self, timer_id: TimerId) -> Option<WorldEvent> {
        self.kernel.cancel_timer(timer_id)
    }

    pub fn advance(&mut self, steps: u64) -> Result<Vec<WorldEvent>> {
        self.advance_with_gameplay_lua(steps, None)
    }

    pub fn advance_with_gameplay_lua(
        &mut self,
        steps: u64,
        mut gameplay_lua: Option<&mut WorldGameplayLuaRuntime>,
    ) -> Result<Vec<WorldEvent>> {
        let started = Instant::now();
        self.metrics.begin_tick();

        let phase_started = Instant::now();
        let events = self.kernel.advance(steps);
        self.metrics.record_tick_phase("timers", phase_started.elapsed());
        let events = events?;

        if let Some(lua) = gameplay_lua.as_deref_mut() {
            lua.bind_world_services(self.objects.clone(), self.containers.clone());
            lua.bind_item_drops(self.item_drops.clone(), self.item_drop_by_entity.clone());
        }
        if steps > 0 && self.storage.is_some() {
            for offset in 0..steps {
                let step = crate::game::WorldStep(self.world_step().saturating_sub(steps - offset - 1));
                let world_timestep = 1.0 / 60.0;
                let clock_scale = self.storage.as_ref()
                    .map(|storage| f64::from(storage.metadata.clock_scale))
                    .unwrap_or(1.0);

                let phase_started = Instant::now();
                let result = self.advance_epoch_time(world_timestep);
                self.metrics.record_tick_phase("epoch", phase_started.elapsed());
                result?;
                if let Some(sky) = self.flight_sky.as_mut() { sky.update(world_timestep as f32); }

                let phase_started = Instant::now();
                self.stow_entities_before_first_tick(step)?;
                let result = self.tick_live_spawner(step, gameplay_lua.as_deref_mut());
                self.metrics.record_tick_phase("spawner", phase_started.elapsed());
                result?;

                let phase_started = Instant::now();
                let result = self.process_pending_farmable_trees(step.0);
                self.metrics.record_tick_phase("farmable_trees", phase_started.elapsed());
                result?;

                let phase_started = Instant::now();
                let result = self.update_damaged_blocks(1.0 / 60.0);
                self.metrics.record_tick_phase("damaged_blocks", phase_started.elapsed());
                result?;

                let phase_started = Instant::now();
self.publish_force_regions();
                                let result = self.tick_item_drops(1.0 / 60.0);
                self.metrics.record_tick_phase("item_drops", phase_started.elapsed());
                result?;

                let phase_started = Instant::now();
                let result = self.tick_containers(1.0 / 60.0);
                self.metrics.record_tick_phase("containers", phase_started.elapsed());
                result?;

                let phase_started = Instant::now();
                let result = self.tick_objects(1.0 / 60.0, step.0);
                self.metrics.record_tick_phase("objects", phase_started.elapsed());
                result?;

                if let Some(lua) = gameplay_lua.as_deref_mut() {
                    let phase_started = Instant::now();
                    let result = self.tick_scripted_objects(lua, step);
                    self.metrics.record_tick_phase("object_scripts", phase_started.elapsed());
                    result?;
                }

                let phase_started = Instant::now();
                let result = self.tick_wiring(gameplay_lua.as_deref_mut(), step);
                self.metrics.record_tick_phase("wiring", phase_started.elapsed());
                result?;

                let phase_started = Instant::now();
                let result = self.tick_object_damage(1.0 / 60.0)
                    .and_then(|_| self.tick_container_damage(1.0 / 60.0));
                self.metrics.record_tick_phase("object_damage", phase_started.elapsed());
                result?;

                let phase_started = Instant::now();
                let result = self.tick_plants(1.0 / 60.0).and_then(|()| self.tick_plant_drops(1.0 / 60.0));
                self.metrics.record_tick_phase("plants", phase_started.elapsed());
                result?;

                let phase_started = Instant::now();
                let weather_result: Result<()> = (|| {
                    if let Some(root) = self.root.clone() {
                        if let Some(weather) = self.weather.as_mut() {
                            weather.update(root.as_ref(), world_timestep * clock_scale, step.0)?;
                        }
                    }
                    Ok(())
                })();
                self.metrics.record_tick_phase("weather", phase_started.elapsed());
                weather_result?;

                self.flush_pending_tile_updates()?;

                let phase_started = Instant::now();
                let result = self.tick_liquids(step.0);
                self.metrics.record_tick_phase("liquids", phase_started.elapsed());
                result?;

                let phase_started = Instant::now();
                let result = self.tick_falling_blocks(step.0);
                self.metrics.record_tick_phase("falling_blocks", phase_started.elapsed());
                result?;

                // Projectiles are entities too (WorldServer updates them in the
                // same entity pass, before the DamageManager).
                let phase_started = Instant::now();
                let result = self.tick_projectiles(step.0, 1.0 / 60.0, gameplay_lua.as_deref_mut());
                self.metrics.record_tick_phase("projectiles", phase_started.elapsed());
                result?;
                let phase_started = Instant::now();
                // Native entities are static handles here and tick in the external
                // provider. Do not rebuild a whole-world Lua snapshot when
                // the Rust dynamic entity registry is empty.
                if self.server_entities.entities().next().is_some() {
                let world_gravity = self.world_gravity;
                let sub = Instant::now();
                let gameplay_snapshot = self.gameplay_lua_snapshot(step)?;
                self.metrics.record_tick_subphase("entity_simulation.snapshot", sub.elapsed());
                let sub = Instant::now();
                let report = {
                    let storage = self.storage.as_mut()
                        .ok_or_else(|| anyhow::anyhow!("persistent World storage disappeared during entity tick"))?;
                    let mut grid = RuntimeEntityGrid { storage, base_gravity: world_gravity, occupancy: tile_occupancy!(self), edits: None };
                    // Vanilla: callScriptedEntity reaches Object scripts too.
                    let mut lender = scripted_objects::ScriptedObjectLender {
                        objects: &mut self.scripted_objects, entities: &self.scripted_entities, dirty: &mut self.scripted_dirty,
                    };
                    let _lent = match gameplay_lua.as_deref() {
                        Some(lua) => Some(lua.lend_objects(&mut lender)?),
                        None => None,
                    };
                    self.server_entities.tick(
                        &mut grid,
                        step,
                        1.0 / 60.0,
                        gameplay_lua.as_deref_mut(),
                        gameplay_snapshot.clone(),
                    )
                };
                self.metrics.record_tick_subphase("entity_simulation.entities", sub.elapsed());
                if let Ok(report) = report.as_ref() {
                    let t = report.timings;
                    for (name, nanos) in [("entity_simulation.entities.lua", t.lua), ("entity_simulation.entities.should_die", t.should_die),
                        ("entity_simulation.entities.ai_physics", t.ai_physics), ("entity_simulation.entities.npc_tools", t.npc_tools),
                        ("entity_simulation.entities.status", t.status), ("entity_simulation.entities.init", t.init),
                        ("entity_simulation.entities.prepare", t.prepare)] {
                        if nanos > 0 { self.metrics.record_tick_subphase(name, std::time::Duration::from_nanos(nanos)); }
                    }
                    for (kind, archetype, nanos) in &report.hot { self.metrics.record_hot(kind, archetype, *nanos); }
                }
                // world.setProperty writes made by scripts during this tick.
                if let Some(lua) = gameplay_lua.as_deref_mut() {
                    // Before committing script side effects, so handler
                    // writes and spawns land in the same tick.
                    let sub = Instant::now();
                    self.deliver_deferred_entity_messages(lua, gameplay_snapshot, step)?;
                    self.metrics.record_tick_subphase("entity_simulation.deferred_messages", sub.elapsed());
                    let sub = Instant::now();
                    self.apply_script_world_effects(lua)?;
                    self.metrics.record_tick_subphase("entity_simulation.script_effects", sub.elapsed());
                    for (key, value) in lua.take_property_writes() {
                        self.set_property(key, value);
                    }
                    let spawns = lua.take_scripted_spawns();
                    if !spawns.is_empty() {
                        self.apply_scripted_spawns(spawns, step)?;
                    }
                }
                self.metrics.record_tick_phase("entity_simulation", phase_started.elapsed());
                let report = report?;
                // Script storage snapshot for persistence (every 5 s).
                if step.0 % 300 == 0 {
                    if let Some(lua) = gameplay_lua.as_deref_mut() { self.sync_entity_script_storage(lua); }
                }
                // WorldServer::update: m_damageManager->update() after entities.
                let phase_started = Instant::now();
                let result = self.tick_damage_manager(gameplay_lua.as_deref_mut(), step);
                self.metrics.record_tick_phase("damage_manager", phase_started.elapsed());
                result?;

                let phase_started = Instant::now();
                let mut movement_deltas = BTreeMap::new();
                let mut dead_entities = Vec::new();
                for event in report.events {
                    match event {
                        EntityWorldEvent::Moved { entity_id, .. } => {
                            let entity = self.server_entities
                                .entity(crate::game::EntityId(entity_id))
                                .with_context(|| format!("moved server entity {entity_id} disappeared before replication"))?;
                            if entity.creature.is_some() { continue; }
                            movement_deltas.insert(
                                entity_id,
                                actor_movement_delta(
                                    entity.entity_type(),
                                    entity.transform.position,
                                    entity.transform.velocity,
                                    entity.transform.facing,
                                )?,
                            );
                        }
                        EntityWorldEvent::Died { entity_id } => dead_entities.push(entity_id),
                        _ => {}
                    }
                }
                for entity_id in std::mem::take(&mut self.pending_entity_removals) {
                    if !dead_entities.contains(&entity_id) { dead_entities.push(entity_id); }
                }
                let mut creature_changed=false;
                let (mut creature_ids, mut stagehand_ids, mut vehicle_ids) = (Vec::new(), Vec::new(), Vec::new());
                for e in self.server_entities.entities().filter(|e| e.dirty || e.activity != crate::entity::EntityActivity::Dormant) {
                    if e.creature.is_some() { creature_ids.push(e.handle.id); }
                    if e.stagehand.is_some() { stagehand_ids.push(e.handle.id); }
                    if e.vehicle.is_some() { vehicle_ids.push(e.handle.id); }
                }
                for id in creature_ids {
                    let entity=self.server_entities.entity_mut(id).context("creature disappeared before replication")?;
                    if let Some(root)=self.root.as_ref() {
                        entity.creature.as_mut().unwrap().refresh_effect_animators(&entity.status,root)?;
                    }
                    let next=crate::entity::creature::state(entity)?;
                    let previous=entity.creature.as_ref().unwrap().last_wire.as_ref();
                    let delta=previous.and_then(|previous| next.top_delta(previous));
                    let changed=previous.is_none() || delta.is_some();
                    // An unchanged frame clears transient deltas so a later
                    // activity-only update cannot replay sound/animation events.
                    if changed {
                        self.entities.set_server_replication(id.0,next.full(),delta)?;
                        entity.mark_dirty(); creature_changed=true;
                        entity.creature.as_mut().unwrap().last_wire=Some(std::sync::Arc::new(next));
                    } else { self.entities.clear_server_delta(id.0)?; }
                }
                // Stagehand NetElementTopGroup (position, uniqueId).
                for id in stagehand_ids {
                    let entity=self.server_entities.entity_mut(id).context("stagehand disappeared before replication")?;
                    let next=crate::entity::stagehand::state(entity);
                    let stagehand=entity.stagehand.as_mut().unwrap();
                    let delta=stagehand.last_wire.as_ref().and_then(|previous| next.top_delta(previous));
                    if stagehand.last_wire.is_none() || delta.is_some() {
                        self.entities.set_server_replication(id.0,next.full(),delta)?;
                        stagehand.last_wire=Some(std::sync::Arc::new(next));
                        creature_changed=true;
                    } else { self.entities.clear_server_delta(id.0)?; }
                }
                // Vehicle m_netGroup.
                for id in vehicle_ids {
                    let entity=self.server_entities.entity_mut(id).context("vehicle disappeared before replication")?;
                    let vehicle=entity.vehicle.as_mut().unwrap();
                    let next=vehicle.net_state()?;
                    let delta=vehicle.last_wire.as_ref().and_then(|previous| next.top_delta(previous));
                    if vehicle.last_wire.is_none() || delta.is_some() {
                        self.entities.set_server_replication(id.0,next.full(),delta)?;
                        vehicle.last_wire=Some(std::sync::Arc::new(next));
                        creature_changed=true;
                    } else { self.entities.clear_server_delta(id.0)?; }
                }
                if !movement_deltas.is_empty() {
                    let broadcast = self.entities.apply_server_updates(movement_deltas)?;
                    self.enqueue_entity_broadcast(broadcast);
                    creature_changed=true;
                }
                if creature_changed { self.refresh_all_entity_interests()?; }
                let removal_snapshot = if !dead_entities.is_empty() && gameplay_lua.is_some() {
                    Some(self.gameplay_lua_snapshot(step)?)
                } else {
                    None
                };
                for entity_id in dead_entities {
                    // Vanilla Monster::destroy: invoke "die", then the drop pool.
                    self.destroy_creature(entity_id, gameplay_lua.as_deref_mut(), removal_snapshot.as_ref())?;
                    if let (Some(lua), Some(snapshot)) = (gameplay_lua.as_deref_mut(), removal_snapshot.as_ref()) {
                        self.uninit_server_entity(lua, crate::game::EntityId(entity_id), snapshot)?;
                    }
                    if self.entities.entity_exists(entity_id) {
                        // WorldServer::removeEntity: only clients that know it.
                        let recipients = self.server_entities.clients_knowing(crate::game::EntityId(entity_id));
                        let broadcast = self.entities.destroy_server_entity_for(recipients, EntityDestroy {
                            entity_id,
                            final_net_state: Vec::new(),
                            death: true,
                        })?;
                        self.enqueue_entity_broadcast(broadcast);
                    }
                    let _ = self.server_entities.despawn_id(crate::game::EntityId(entity_id));
                }
                // Monster::destroy and script uninit can create entities and
                // modify the world too. Commit these after removal even when
                // the last creature died: the next tick may have no entity
                // pass to drain their queued effects.
                if let Some(lua) = gameplay_lua.as_deref_mut() {
                    self.apply_script_world_effects(lua)?;
                    for (key, value) in lua.take_property_writes() {
                        self.set_property(key, value);
                    }
                    let spawns = lua.take_scripted_spawns();
                    if !spawns.is_empty() {
                        self.apply_scripted_spawns(spawns, step)?;
                    }
                }
                self.server_entities.clear_dirty_flags();
                self.metrics.record_tick_phase("entity_replication", phase_started.elapsed());
                } else if let Some(lua) = gameplay_lua.as_deref_mut() {
                    // No dynamic entity to simulate, but Object and ContainerObject
                    // scripts ran this tick: commit their messages, world
                    // effects, properties and spawns now (a pet tether on an
                    // otherwise empty ship releases its pet this tick).
                    if lua.has_deferred_messages() {
                        let snapshot = self.gameplay_lua_snapshot(step)?;
                        self.deliver_deferred_entity_messages(lua, snapshot, step)?;
                    }
                    self.apply_script_world_effects(lua)?;
                    for (key, value) in lua.take_property_writes() {
                        self.set_property(key, value);
                    }
                    let spawns = lua.take_scripted_spawns();
                    if !spawns.is_empty() {
                        self.apply_scripted_spawns(spawns, step)?;
                    }
                }
                if let Some(lua) = gameplay_lua.as_deref_mut() {
                    let phase_started = Instant::now();
                    lua.collect_garbage_slice();
                    self.metrics.record_tick_phase("script_garbage", phase_started.elapsed());
                }

                let phase_started = Instant::now();
                let result = self.tick_loaded_area(1.0 / 60.0, gameplay_lua.as_deref_mut(), step);
                self.metrics.record_tick_phase("loaded_area", phase_started.elapsed());
                result?;
            }
        }
        let elapsed = started.elapsed();
        self.metrics.record_tick(steps, elapsed);
        if steps > 0 { self.metrics.finish_trace(self.world_step(), elapsed); }
        Ok(events)
    }

    /// Vanilla `Sky::update`: a World with a reference clock (celestial and
    /// ship Worlds, instances with `useUniverseClock`) shows the universe
    /// time at scale 1.0 and integrates the clock's delta at other scales;
    /// without one it integrates its own timestep.
    fn advance_epoch_time(&mut self, dt: f64) -> Result<()> {
        if !dt.is_finite() || dt < 0.0 { bail!("World epoch delta must be finite and non-negative"); }
        let reference = self.universe_clock_override;
        let tracking = self.universe_clock_tracking;
        let storage = self.persistent_storage_mut()?;
        let follows = reference.unwrap_or_else(|| {
            let key = storage.metadata.world_key.as_str();
            key.starts_with("CelestialWorld:") || key.starts_with("ClientShipWorld:")
        });
        let scale = f64::from(storage.metadata.clock_scale);
        let reference_time = if follows { crate::universe::settings::UniverseSettings::global_time() } else { None };
        let next = match reference_time {
            Some(time) if scale == 1.0 => time,
            Some(time) => storage.metadata.epoch_time + tracking.map_or(0.0, |last| time - last) * scale,
            None => storage.metadata.epoch_time + dt * scale,
        };
        if !next.is_finite() { bail!("World epoch time overflowed finite f64"); }
        storage.metadata.epoch_time = next;
        storage.metadata_dirty = true;
        self.universe_clock_tracking = reference_time;
        Ok(())
    }

    pub fn weather_snapshot(&self) -> Result<crate::world::weather::WeatherSnapshot> {
        self.weather.as_ref().map(|weather| weather.snapshot())
            .context("World has no terrestrial WeatherAuthority")
    }

    pub fn set_weather_override(&mut self, weather: &str, duration_ticks: Option<u64>) -> Result<crate::world::weather::WeatherSnapshot> {
        let root = self.root.clone().context("weather override requires RustRoot")?;
        let authority = self.weather.as_mut().context("World has no terrestrial WeatherAuthority")?;
        authority.set_override(root.as_ref(), weather, duration_ticks)?;
        Ok(authority.snapshot())
    }

    /// The ship flight Sky, created from the stored orbital SkyParameters.
    pub fn flight_sky_mut(&mut self) -> Result<&mut crate::world::sky::FlightSky> {
        if self.flight_sky.is_none() {
            let root = self.root.clone().context("flight Sky requires RustRoot")?;
            let settings = root.assets().read_json("/sky.config")?;
            let storage = self.persistent_storage_mut()?;
            let parameters = storage.repository.load_generation_manifest(&storage.metadata.world_key)?
                .map(|m| m.sky_parameters).unwrap_or(Value::Null);
            self.flight_sky = Some(crate::world::sky::FlightSky::orbital(settings, parameters));
        }
        Ok(self.flight_sky.as_mut().expect("flight Sky just created"))
    }

    /// Full Sky net state of a flight Sky (revision, bytes) at the World's
    /// epoch time; None for Worlds whose Sky never flew.
    pub fn sky_net_state(&self) -> Result<Option<(u64, Vec<u8>)>> {
        let Some(sky) = self.flight_sky.as_ref() else { return Ok(None); };
        let time = self.storage.as_ref().map_or(0.0, |s| s.metadata.epoch_time);
        Ok(Some((sky.revision, sky.full_net_state(time)?)))
    }

    pub fn weather_net_state(&self) -> Result<(u64, Vec<u8>)> {
        let authority = self.weather.as_ref().context("World has no terrestrial WeatherAuthority")?;
        let snapshot = authority.snapshot();
        Ok((snapshot.network_revision, authority.full_net_state()))
    }

    pub fn snapshot(&self) -> Result<WorldSnapshot> {
        self.kernel.snapshot()
    }

    pub fn set_clock_scale(&mut self, scale: f32) -> Result<WorldMutationResult> {
        validate_clock_scale(scale)?;
        let started = Instant::now();
        let generation: Result<u64> = (|| {
            let storage = self.persistent_storage_mut()?;
            let previous = storage.metadata.clone();
            let previous_dirty = storage.metadata_dirty;
            storage.metadata.clock_scale = scale;
            storage.metadata.generation = storage.metadata.generation.saturating_add(1);
            storage.metadata_dirty = true;
            if let Err(error) = persist_metadata(storage) {
                storage.metadata = previous;
                storage.metadata_dirty = previous_dirty;
                return Err(error);
            }
            Ok(storage.metadata.generation)
        })();
        self.metrics.record_phase("persistence", started.elapsed());
        if generation.is_ok() {
            self.metrics.record_flush(0);
        }
        let generation = generation?;
        let info = self.world_info()?;
        Ok(WorldMutationResult {
            info,
            backend: WorldBackend::Rust,
            generation,
        })
    }

    pub fn set_spawn(
        &mut self,
        position: Vec2<f32>,
        respawn_in_world: bool,
    ) -> Result<WorldMutationResult> {
        validate_position(position)?;
        let started = Instant::now();
        let generation: Result<u64> = (|| {
            let storage = self.persistent_storage_mut()?;
            let previous = storage.metadata.clone();
            let previous_dirty = storage.metadata_dirty;
            storage.metadata.spawn = storage.metadata.geometry.limit_f32(position);
            storage.metadata.respawn_in_world = respawn_in_world;
            storage.metadata.generation = storage.metadata.generation.saturating_add(1);
            storage.metadata_dirty = true;
            if let Err(error) = persist_metadata(storage) {
                storage.metadata = previous;
                storage.metadata_dirty = previous_dirty;
                return Err(error);
            }
            Ok(storage.metadata.generation)
        })();
        self.metrics.record_phase("persistence", started.elapsed());
        if generation.is_ok() {
            self.metrics.record_flush(0);
        }
        let generation = generation?;
        let info = self.world_info()?;
        Ok(WorldMutationResult {
            info,
            backend: WorldBackend::Rust,
            generation,
        })
    }

    fn flush_pending_tile_updates(&mut self) -> Result<()> {
        if self.pending_tile_updates.is_empty() { return Ok(()); }
        let positions = std::mem::take(&mut self.pending_tile_updates);
        let mut packets = Vec::with_capacity(positions.len());
        for position in positions {
            let (tile, liquid) = self.tile_and_liquid(position)?;
            packets.push((position, crate::world::tile_protocol::tile_update(position, tile, liquid)?));
        }
        {
            let storage = self.persistent_storage_mut()?;
            storage.metadata.generation = storage.metadata.generation.saturating_add(1);
            storage.metadata_dirty = true;
        }
        self.enqueue_tile_packets(packets);
        Ok(())
    }

    /// WorldServer::queueTileUpdates / setLiquid: only to clients that have
    /// the sector; the others get the whole sector when it comes into view.
    fn enqueue_tile_packets(&mut self, packets: Vec<(TilePos, PacketGroup)>) {
        for recipient in self.attached_clients.iter().copied().collect::<Vec<_>>() {
            let view = self.client_sectors.get(&recipient);
            let packets = packets.iter()
                .filter(|(position, _)| view.is_none_or(|view| view.contains(&WorldGeometry::tile_to_sector(*position))))
                .map(|(_, packet)| packet.clone()).collect::<Vec<_>>();
            if !packets.is_empty() { self.enqueue_entity_broadcast(EntityBroadcast { recipients: vec![recipient], packets }); }
        }
    }

    /// The sectors a client has from now on.
    pub fn set_client_sectors(&mut self, connection_id: u64, sectors: BTreeSet<SectorPos>) {
        if self.attached_clients.contains(&connection_id) { self.client_sectors.insert(connection_id, sectors); }
    }

    fn enqueue_packets_to_all(&mut self, packets: Vec<PacketGroup>) {
        if packets.is_empty() { return; }
        let recipients = self.attached_clients.iter().copied().collect::<Vec<_>>();
        self.enqueue_entity_broadcast(EntityBroadcast { recipients, packets });
    }

    /// Write `worldProperties` when they changed since the last save.
    fn persist_world_properties(&mut self) -> Result<()> {
        let revision = self.kernel.properties_revision();
        let properties = self.kernel.properties_snapshot();
        let Some(storage) = self.storage.as_mut() else { return Ok(()); };
        if storage.saved_properties_revision == revision { return Ok(()); }
        storage.repository.save_world_properties(&storage.metadata.world_key, &properties)?;
        storage.saved_properties_revision = revision;
        Ok(())
    }

    pub fn stage_persistence(&mut self) -> Result<usize> {
        if self.storage.is_none() { return Ok(0); }
        let flushed = flush_storage(self.persistent_storage_mut()?)?;
        self.persist_world_properties()?;
        if let Some(service) = self.item_drops.as_ref() { service.flush()?; }
        if let Some(service) = self.containers.as_ref() { service.stage()?; }
        if let Some(service) = self.objects.as_ref() { service.stage()?; }
        Ok(flushed)
    }
    pub fn client_snapshot(&mut self, player_start: Option<[f32; 2]>) -> Result<crate::world::w2::RustWorldClientSnapshot> {
        let info = self.world_info()?;
        // SpawnTargetPosition: wrapped into the World; the initial terrain is
        // streamed around where the Player actually starts.
        let player_start = player_start
            .filter(|p| p[0].is_finite() && p[1].is_finite() && p[1] >= 0.0 && p[1] < info.height as f32)
            .map(|p| [p[0].rem_euclid(info.width.max(1) as f32), p[1]]);
        let mut start_info = info.clone();
        if let Some(start) = player_start { start_info.spawn = start; }
        // WorldServer::addClient: m_spawner.activateEmptyRegion(playerStart
        // padded by playerStartInitialGenRadius).
        let radius = self.root.as_ref().and_then(|root| root.assets().read_json("/worldserver.config").ok())
            .and_then(|config| config.get("playerStartInitialGenRadius").and_then(serde_json::Value::as_f64)).unwrap_or(70.0) as f32;
        let step = self.world_step();
        if let (Some(spawner), Ok(storage)) = (self.live_spawner.as_mut(), self.storage.as_ref().context("storage")) {
            let geometry = storage.metadata.geometry;
            let [x, y] = start_info.spawn;
            spawner.activate_empty_region([x - radius, y - radius, x + radius, y + radius], geometry, step);
        }
        self.activate_player_start(start_info.spawn, radius);
        let positions = crate::world::w2::service::initial_client_sector_positions(&start_info)?;
        let mut sectors = Vec::with_capacity(positions.len());
        for position in positions { sectors.push(self.sector(position)?); }
        sectors.sort_by_key(|sector| (sector.position.y, sector.position.x));
        let storage = self.storage.as_ref().context("client snapshot requires persistent storage")?;
        let generation = storage.repository.load_generation_manifest(&storage.metadata.world_key)?;
        let primary_biome = generation.as_ref().map(|manifest| manifest.primary_biome.clone())
            .unwrap_or_default();
        Ok(crate::world::w2::RustWorldClientSnapshot { info, primary_biome, generation,
            weather_net_state: self.weather.as_ref().map(|weather| weather.full_net_state()).unwrap_or_default(),
            sky_net_state: self.sky_net_state()?.map(|(_, state)| state),
            world_properties: self.kernel.properties_snapshot(),
            dungeon_gravity: storage.metadata.dungeon_gravity.clone(),
            dungeon_breathable: storage.metadata.dungeon_breathable.clone(), sectors, player_start })
    }

    pub fn flush(&mut self) -> Result<usize> {
        let started = Instant::now();
        let flushed = flush_storage(self.persistent_storage_mut()?)?;
        self.persist_world_properties()?;
        if let Some(service) = self.item_drops.as_ref() { service.flush()?; }
        if let Some(service) = self.containers.as_ref() { service.flush()?; }
        if let Some(service) = self.objects.as_ref() { service.flush()?; }
        // A sapling inside its two-tick conversion window becomes its tree now.
        if let Err(error) = self.process_pending_farmable_trees(u64::MAX) {
            tracing::error!(world = %self.world_id(), error = %format!("{error:#}"), "pending FarmableObject trees could not be planted before the save");
        }
        self.persist_destroyed_plants()?;
        if let Err(error) = self.persist_server_entities() {
            tracing::error!(world = %self.world_id(), %error, "server entity store write failed");
        }
        self.metrics.record_flush(flushed);
        self.metrics.record_phase("persistence", started.elapsed());
        Ok(flushed)
    }

    pub fn world_info(&mut self) -> Result<WorldInfo> {
        let started = Instant::now();
        let info = {
            let storage = self.persistent_storage_mut()?;
            let persisted_sectors = storage
                .repository
                .sector_count(&storage.metadata.world_key)?;
            let mut loaded_sectors = Vec::new();
            for position in storage.cache.positions().collect::<Vec<_>>() {
                if let Some(sector) = storage.cache.peek(position) {
                    loaded_sectors.push(WorldSectorInfo {
                        x: position.x,
                        y: position.y,
                        load_level: sector.load_level,
                        generation_level: sector.generation_level,
                        time_to_live: sector.time_to_live,
                    });
                }
            }
            loaded_sectors.sort_by_key(|sector| (sector.x, sector.y));
            world_info_from_rust(&storage.metadata, loaded_sectors, persisted_sectors)
        };
        self.metrics.record_phase("world_query", started.elapsed());
        Ok(info)
    }

    pub fn storage_stats(&mut self) -> Result<WorldStorageStats> {
        let started = Instant::now();
        let stats = {
            let storage = self.persistent_storage_mut()?;
            let persisted_sectors = storage
                .repository
                .sector_count(&storage.metadata.world_key)?;
            let SectorCacheStats {
                sectors,
                pinned,
                dirty,
                estimated_bytes,
                evictions,
            } = storage.cache.stats();
            WorldStorageStats {
                world: storage.metadata.world_key.clone(),
                backend: WorldBackend::Rust,
                persisted_sectors,
                cached_sectors: sectors,
                pinned_sectors: pinned,
                dirty_sectors: dirty,
                metadata_dirty: storage.metadata_dirty,
                estimated_cached_bytes: estimated_bytes,
                evictions,
                global_writeback: storage.repository.writeback().map(|store| store.stats()).transpose()?,
            }
        };
        self.metrics.record_phase("world_query", started.elapsed());
        Ok(stats)
    }

    pub fn performance_stats(
        &self,
        queue_capacity: usize,
        queue_depth: usize,
        target_tps: f64,
    ) -> WorldPerformanceStats {
        let mut snapshot = self.metrics.snapshot(
            self.kernel.world_id().to_string(),
            WorldBackend::Rust,
            self.kernel.clock().step().0,
            self.attached_client_count(),
            queue_capacity,
            queue_depth,
            target_tps,
        );
        let entities = self.entity_stats();
        let server_entities = self.server_entities.stats();
        snapshot.entities = entities.entities.saturating_add(server_entities.server_entities);
        snapshot.player_entities = entities.players;
        snapshot.entity_create_events = entities.create_events.saturating_add(server_entities.spawned);
        snapshot.entity_update_events = entities.update_events.saturating_add(server_entities.ticks);
        snapshot.entity_destroy_events = entities.destroy_events.saturating_add(server_entities.despawned);
        snapshot.entity_rejected_events = entities.rejected_events;
        snapshot
    }

    pub fn p95_tick_milliseconds(&self) -> f64 {
        self.metrics.p95_tick_milliseconds()
    }

    pub fn observe_queue_depth(&mut self, depth: usize) {
        self.metrics.observe_queue_depth(depth);
    }

    pub fn record_command(&mut self, started: Instant, succeeded: bool) {
        self.metrics.record_command(started.elapsed(), succeeded);
    }

    pub fn record_scheduler_lag(&mut self, lag: Duration) {
        self.metrics.record_scheduler_lag(lag);
    }

    pub fn record_catchup_ticks(&mut self, ticks: usize) {
        self.metrics.record_catchup_ticks(ticks);
    }

    pub fn record_catchup_limit(&mut self, dropped_tick_debt: u64) {
        self.lost_ticks = self.lost_ticks.saturating_add(dropped_tick_debt);
        self.metrics.record_catchup_limit(dropped_tick_debt);
    }

    pub fn record_tick_stall(&mut self) {
        self.metrics.record_stall();
    }

    pub fn shutdown(&mut self) -> Result<WorldSnapshot> {
        if self.storage.is_some() {
            self.flush()?;
        }
        self.snapshot()
    }

    fn ensure_sector_loaded(&mut self, position: SectorPos) -> Result<()> {
        // Every tile access comes through here: only real loads are timed.
        if self.persistent_storage_mut()?.cache.contains(position) {
            self.metrics.record_sector_load(true);
            return Ok(());
        }
        let started = Instant::now();
        let sector = read_sector(self.persistent_storage_mut()?, position)?;
        self.insert_loaded_sector(sector)?;
        self.metrics.record_phase("sector_load", started.elapsed());
        Ok(())
    }

    /// Reads the missing ones of `positions` on several threads: an arrival
    /// loads hundreds of sectors within one tick.
    fn preload_sectors(&mut self, positions: impl Iterator<Item = SectorPos>) -> Result<()> {
        const WORTH_THREADS: usize = 16;
        let started = Instant::now();
        let storage = self.persistent_storage_mut()?;
        let missing = positions.filter(|position| !storage.cache.contains(*position)).collect::<Vec<_>>();
        if missing.len() < WORTH_THREADS { return Ok(()); }
        let storage = &*storage;
        let sectors = crate::worldgen::parallel::map(missing.len(), 4, |index| read_sector(storage, missing[index]));
        for sector in sectors { self.insert_loaded_sector(sector?)?; }
        self.metrics.record_phase("sector_preload", started.elapsed());
        Ok(())
    }

    fn insert_loaded_sector(&mut self, sector: CompactSector) -> Result<()> {
        let storage = self.persistent_storage_mut()?;
        // v0.31 metadata stores the active damage set explicitly, but older
        // Worlds may already contain sparse damage records. A sector
        // reactivates those records as soon as it is loaded so stale
        // cracking overlays heal without a whole-planet scan.
        let recovered_positions = sector_damage_positions(&sector, storage.metadata.geometry);
        let previous_active = storage.metadata.active_damaged_blocks.len();
        storage.metadata.active_damaged_blocks.extend(recovered_positions);
        if storage.metadata.active_damaged_blocks.len() != previous_active {
            storage.metadata_dirty = true;
        }
        let pressure_flush = if storage.cache.can_insert(sector.position) { None } else {
            let flush_started = Instant::now();
            let flushed = flush_storage(storage)?;
            Some((flushed, flush_started.elapsed()))
        };
        storage.cache.insert(sector)?;
        self.metrics.record_sector_load(false);
        if let Some((flushed, elapsed)) = pressure_flush {
            self.metrics.record_flush(flushed);
            self.metrics.record_phase("persistence", elapsed);
        }
        Ok(())
    }

    /// WorldServer::init: setupForceRegions, setTileProtection(
    /// ProtectedZeroGDungeonId) and the zero-g dungeon gravities.
    fn init_world_server_defaults(&mut self) -> Result<()> {
        const ZERO_G: u16 = 65_525;
        const PROTECTED_ZERO_G: u16 = 65_524;
        if let Some(storage) = self.storage.as_mut() {
            let metadata = &mut storage.metadata;
            let mut changed = metadata.protected_dungeon_ids.insert(PROTECTED_ZERO_G);
            for id in [ZERO_G, PROTECTED_ZERO_G] {
                if metadata.dungeon_gravity.get(&id) != Some(&0.0) { metadata.dungeon_gravity.insert(id, 0.0); changed = true; }
            }
            if changed { storage.metadata_dirty = true; }
        }
        let kind = self.native_parameters.get("worldEdgeForceRegions").and_then(Value::as_str).unwrap_or("None").to_ascii_lowercase();
        let (top, bottom) = (matches!(kind.as_str(), "top" | "topandbottom"), matches!(kind.as_str(), "bottom" | "topandbottom"));
        let Some(root) = self.root.clone() else { return Ok(()) };
        if !(top || bottom) { return Ok(()); }
        let config = root.assets().read_json("/worldserver.config")?;
        let get = |key: &str| config.get(key).and_then(Value::as_f64).with_context(|| format!("/worldserver.config:{key}"));
        let (height, force, velocity) = (get("worldEdgeForceRegionHeight")?, get("worldEdgeForceRegionForce")?, get("worldEdgeForceRegionVelocity")?);
        let geometry = self.storage.as_ref().map(|s| s.metadata.geometry).context("edge force regions need world geometry")?;
        let (w, h) = (f64::from(geometry.width()), f64::from(geometry.height()));
        let filter = serde_json::json!(["player", "monster", "npc", "vehicle", "itemdrop"]);
        let mut regions = Vec::new();
        if top {
            regions.push(serde_json::json!({"type": "GradientForceRegion", "polyRegion": [[0.0, h - height], [w, h - height], [w, h], [0.0, h]],
                "gradient": [[0.0, h], [0.0, h - height]], "baseTargetVelocity": velocity, "baseControlForce": force, "categoryWhitelist": filter}));
        }
        if bottom {
            regions.push(serde_json::json!({"type": "GradientForceRegion", "polyRegion": [[0.0, 0.0], [w, 0.0], [w, height], [0.0, height]],
                "gradient": [[0.0, 0.0], [0.0, height]], "baseTargetVelocity": velocity, "baseControlForce": force, "categoryWhitelist": filter}));
        }
        for json in regions {
            let region = crate::entity::physics::force_regions::ForceRegion::from_json(&json)?;
            self.edge_force_regions.push(crate::entity::physics::force_regions::ForceRegionEntry { owner: 0, bound_box: region.bound_box(), region });
        }
        Ok(())
    }

    fn persistent_storage_mut(&mut self) -> Result<&mut PersistentWorldState> {
        self.storage
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("World has no persistent W2 storage backend"))
    }
}

/// `UpdateWorldPropertiesPacket`: DataStream map container of String -> Json.
fn world_properties_packet<'a>(entries: impl IntoIterator<Item = (&'a str, &'a Value)>) -> PacketGroup {
    let entries = entries.into_iter().collect::<Vec<_>>();
    let mut writer = crate::network::protocol::data_stream::DataWriter::new();
    writer.write_vlq_u64(entries.len() as u64);
    for (key, value) in entries {
        writer.write_string(key);
        let mut encoded = crate::network::protocol::data_stream::DataWriter::new();
        if encoded.write_json(value).is_err() {
            // Unencodable value: send null rather than a torn map.
            encoded = crate::network::protocol::data_stream::DataWriter::new();
            let _ = encoded.write_json(&Value::Null);
        }
        writer.write_raw(&encoded.into_inner());
    }
    PacketGroup { packet_type: crate::network::protocol::PacketType::UpdateWorldProperties, payload: writer.into_inner() }
}

/// A sector as stored, or a new one where nothing is stored yet.
fn read_sector(storage: &PersistentWorldState, position: SectorPos) -> Result<CompactSector> {
    if storage.repository.sector_exists(&storage.metadata.world_key, position) {
        storage.repository.load_sector(&storage.metadata.world_key, position)
    } else {
        Ok(CompactSector::new(position))
    }
}

fn build_liquid_engine(root: Option<&RustRoot>) -> Result<(Option<LiquidCellEngine>, u64, u64)> {
    let Some(root) = root else { return Ok((None, 1, 0)); };
    let gameplay = root.gameplay();
    let mut engine = LiquidCellEngine::new(gameplay.liquid_engine_parameters());
    let mut liquid_types = 0usize;
    for id in 1..=u8::MAX {
        if let Some(definition) = gameplay.liquid(id) {
            liquid_types = liquid_types.saturating_add(1);
            engine.set_liquid_tick_delta(id, definition.tick_delta);
        }
    }

    // WorldServer::init selects Medium fidelity and shouldRunThisStep() reads
    // the [period, phase] tuple from that fidelity object. Keep that exact
    // configuration boundary instead of inventing a Flux liquid cadence.
    let server = root.assets().read_json("/worldserver.config")?;
    let medium = server
        .pointer("/fidelitySettings/medium")
        .context("/worldserver.config:fidelitySettings.medium must exist")?;
    let timing = medium
        .get("liquidUpdate")
        .and_then(Value::as_array)
        .context("/worldserver.config:fidelitySettings.medium.liquidUpdate must be [period, phase]")?;
    if timing.len() != 2 {
        bail!("/worldserver.config:fidelitySettings.medium.liquidUpdate must contain exactly two unsigned integers");
    }
    let period = timing[0].as_u64()
        .context("/worldserver.config:fidelitySettings.medium.liquidUpdate[0] must be unsigned")?;
    let phase = timing[1].as_u64()
        .context("/worldserver.config:fidelitySettings.medium.liquidUpdate[1] must be unsigned")?;
    if period == 0 {
        bail!("/worldserver.config:fidelitySettings.medium.liquidUpdate period must be positive");
    }
    let processing_limit = medium
        .get("liquidEngineBackgroundProcessingLimit")
        .and_then(Value::as_u64)
        .map(usize::try_from)
        .transpose()
        .context("liquidEngineBackgroundProcessingLimit exceeds usize")?;
    engine.set_processing_limit(processing_limit);
    tracing::info!(
        liquid_types,
        update_period = period,
        update_phase = phase,
        background_processing_limit = ?processing_limit,
        "Vanilla CellularLiquid engine configured for W2 authority"
    );
    Ok((Some(engine), period, phase))
}

fn liquid_net_level_byte(level: f32) -> u8 {
    // Keep this in lock-step with the existing protocol tile writer. Vanilla's
    // LiquidStore only queues a network delta when liquid id or quantized level
    // changes; pressure remains server-only state.
    (level.clamp(0.0, 1.0) * 255.0) as u8
}

fn normalize_tile_position(
    geometry: WorldGeometry,
    topology: WorldTopology,
    position: TilePos,
) -> Result<TilePos> {
    if position.y < 0 || position.y >= i32::try_from(geometry.height())? {
        bail!("tile y {} is outside World height {}", position.y, geometry.height());
    }
    let x = match topology {
        WorldTopology::Cyclic => geometry.xwrap_i32(position.x),
        WorldTopology::Barriered if position.x >= 0 && position.x < i32::try_from(geometry.width())? => position.x,
        WorldTopology::Barriered => bail!("tile x {} is outside barriered World width {}", position.x, geometry.width()),
    };
    Ok(Vec2::new(x, position.y))
}

fn normalized_region_positions(
    geometry: WorldGeometry,
    topology: WorldTopology,
    first: TilePos,
    second: TilePos,
) -> Result<BTreeSet<TilePos>> {
    const MAX_PROTECTION_TILES: usize = 1_000_000;
    let raw_x_min = first.x.min(second.x);
    let raw_x_max = first.x.max(second.x);
    let world_x_max = i32::try_from(geometry.width())?.saturating_sub(1);
    let (x_min, x_max) = match topology {
        WorldTopology::Cyclic => (raw_x_min, raw_x_max),
        WorldTopology::Barriered => (raw_x_min.max(0), raw_x_max.min(world_x_max)),
    };
    let y_min = first.y.min(second.y).max(0);
    let y_max = first.y.max(second.y).min(i32::try_from(geometry.height())?.saturating_sub(1));
    if x_min > x_max {
        bail!("protection region does not intersect the barriered World horizontally");
    }
    if y_min > y_max {
        bail!("protection region does not intersect the World vertically");
    }
    let width = i64::from(x_max) - i64::from(x_min) + 1;
    let height = i64::from(y_max) - i64::from(y_min) + 1;
    let estimate = width.checked_mul(height).context("protection region size overflow")?;
    if estimate < 0 || usize::try_from(estimate)? > MAX_PROTECTION_TILES {
        bail!("protection region exceeds {MAX_PROTECTION_TILES} tiles");
    }
    let mut positions = BTreeSet::new();
    for y in y_min..=y_max {
        for x in x_min..=x_max {
            if let Ok(position) = normalize_tile_position(geometry, topology, Vec2::new(x, y)) {
                positions.insert(position);
            }
        }
    }
    Ok(positions)
}

fn sector_damage_positions(sector: &CompactSector, geometry: WorldGeometry) -> Vec<TilePos> {
    let mut indexes = BTreeSet::new();
    indexes.extend(sector.foreground_damage.iter().map(|entry| entry.index));
    indexes.extend(sector.background_damage.iter().map(|entry| entry.index));
    indexes.into_iter().filter_map(|index| {
        let local_x = i32::from(index % crate::game::WORLD_SECTOR_SIZE as u16);
        let local_y = i32::from(index / crate::game::WORLD_SECTOR_SIZE as u16);
        let x = sector.position.x
            .saturating_mul(crate::game::WORLD_SECTOR_SIZE)
            .saturating_add(local_x);
        let y = sector.position.y
            .saturating_mul(crate::game::WORLD_SECTOR_SIZE)
            .saturating_add(local_y);
        (y >= 0 && y < geometry.height() as i32).then(|| TilePos::new(geometry.xwrap_i32(x), y))
    }).collect()
}

fn persist_metadata(storage: &mut PersistentWorldState) -> Result<()> {
    if storage.metadata_dirty {
        storage.repository.save_metadata(&storage.metadata)?;
        storage.metadata_dirty = false;
    }
    Ok(())
}

fn ensure_storage_sector_loaded(storage: &mut PersistentWorldState, position: SectorPos) -> Result<()> {
    // Stamps the sector as used.
    if storage.cache.get(position).is_some() { return Ok(()); }
    let sector = read_sector(storage, position)?;
    let active_before = storage.metadata.active_damaged_blocks.len();
    storage.metadata.active_damaged_blocks.extend(
        sector_damage_positions(&sector, storage.metadata.geometry),
    );
    if storage.metadata.active_damaged_blocks.len() != active_before {
        storage.metadata_dirty = true;
    }
    if !storage.cache.can_insert(position) { flush_storage(storage)?; }
    storage.cache.insert(sector)?;
    Ok(())
}

fn register_persisted_item_drops(
    service: &ItemDropService,
    runtime: &mut ServerEntityRuntime,
    arena: &mut EntityArena,
    handles: &mut BTreeMap<u64, EntityHandle>,
    by_entity: &mut BTreeMap<i32, u64>,
) -> Result<()> {
    for state in service.list() {
        let handle = runtime.allocate_static_handle(Vec2::new(state.position[0], state.position[1]))?;
        let wire = match service.build_wire_entity(state.id, handle.id) {
            Ok(wire) => wire,
            Err(error) => {
                runtime.release_static_handle(handle);
                return Err(error);
            }
        };
        if let Err(error) = arena.register_server_entity_with_snapshot(wire.create, Some(wire.current_delta)) {
            runtime.release_static_handle(handle);
            return Err(error);
        }
        handles.insert(state.id, handle);
        by_entity.insert(handle.id.0, state.id);
    }
    Ok(())
}

fn register_persisted_containers(
    service: &ContainerService,
    runtime: &mut ServerEntityRuntime,
    arena: &mut EntityArena,
    handles: &mut BTreeMap<u64, EntityHandle>,
) -> Result<()> {
    let mut rebound = false;
    service.clear_entity_bindings();
    for record in service.persisted_wire_objects() {
        let handle = runtime.allocate_static_handle(Vec2::new(
            record.position[0] as f32,
            record.position[1] as f32,
        ))?;
        let create = EntityCreate {
            entity_type: EntityType::Object,
            store_data: record.store_data,
            first_net_state: record.first_net_state,
            entity_id: handle.id.0,
        };
        let current_delta = service.wire_snapshot_delta(record.container_id)?;
        if let Err(error) = arena.register_server_entity_with_snapshot(create, Some(current_delta)) {
            runtime.release_static_handle(handle);
            return Err(error);
        }
        service.bind_entity_batched(record.container_id, handle.id.0)?;
        rebound = true;
        handles.insert(record.container_id, handle);
    }
    if rebound { service.flush()?; }
    Ok(())
}

fn register_persisted_objects(
    service: &ObjectService,
    runtime: &mut ServerEntityRuntime,
    arena: &mut EntityArena,
    handles: &mut BTreeMap<u64, EntityHandle>,
) -> Result<()> {
    service.clear_entity_bindings();
    for record in service.persisted_wire_objects() {
        let handle = runtime.allocate_static_handle(Vec2::new(record.position[0] as f32, record.position[1] as f32))?;
        let create = EntityCreate {
            entity_type: EntityType::Object,
            store_data: record.store_data,
            first_net_state: record.first_net_state,
            entity_id: handle.id.0,
        };
        let current_delta = service.wire_snapshot_delta(record.object_id)?;
        if let Err(error) = arena.register_server_entity_with_snapshot(create, Some(current_delta)) {
            runtime.release_static_handle(handle);
            return Err(error);
        }
        service.bind_entity(record.object_id, handle.id.0)?;
        handles.insert(record.object_id, handle);
    }
    Ok(())
}

fn register_simulated_entity_wire(
    runtime: &mut ServerEntityRuntime,
    arena: &mut EntityArena,
    root: &RustRoot,
    handle: EntityHandle,
    world_level: f32,
) -> Result<EntityBroadcast> {
    let entity = runtime
        .entity_mut(handle.id)
        .with_context(|| format!("server entity {} disappeared before wire registration", handle.id.0))?;
    crate::entity::creature::prepare(entity, root, world_level)?;
    if let Some(creature) = entity.creature.as_mut() {
        creature.refresh_effect_animators(&entity.status, root)?;
    }
    let wire = build_server_wire_entity(entity, root)
        .with_context(|| format!("build protocol-747 {} wire entity", entity.entity_type().name()))?;
    if entity.creature.is_some() {
        let state=crate::entity::creature::state(entity)?;
        entity.creature.as_mut().unwrap().last_wire=Some(std::sync::Arc::new(state));
    }
    arena.register_server_entity_with_snapshot(wire.create, Some(wire.current_delta))
}

fn spawn_generation_entities(
    runtime: &mut ServerEntityRuntime,
    arena: &mut EntityArena,
    root: &RustRoot,
    repository: &RustWorldRepository,
    metadata: &RustWorldMetadata,
    destroyed_plants: &BTreeSet<Arc<str>>,
    cut_plants: &BTreeMap<Arc<str>, i32>,
    plants: &mut BTreeMap<i32, RuntimePlantState>,
    containers: Option<&ContainerService>,
    objects: Option<&ObjectService>,
    initial_creatures: bool,
    skip_dungeon_actors: bool,
) -> Result<()> {
    let Some(manifest) = repository.load_generation_manifest(&metadata.world_key)? else {
        return Ok(());
    };

    let compiled_plant_distributions = manifest
        .plant_distributions
        .iter()
        .map(|definition| {
            root.entities().plants().compile_distribution(
                root.assets(),
                &definition.config,
                definition.seed,
                definition.hue_shift,
            )
        })
        .collect::<Result<Vec<_>>>()?;

    let mut generated_objects_materialized = 0usize;
    let mut generated_objects_reused = 0usize;
    let mut generated_objects_deferred = 0usize;
    let mut generated_containers_materialized = 0usize;
    let mut generated_containers_reused = 0usize;
    let mut generated_containers_deferred = 0usize;
    // Tombstones of generated Objects/Containers that were removed (and
    // pruning of ones no descriptor needs any more): a removed generated
    // Object stays removed, as on Vanilla where nothing replays generation.
    let generated_keys: BTreeSet<(&str, [i32; 2])> = manifest.generated_objects.iter()
        .map(|d| (d.object_name.as_str(), d.position)).collect();
    if let Some(service) = objects { service.retain_removed_generated(|name, p| generated_keys.contains(&(name, p)))?; }
    if let Some(service) = containers { service.retain_removed_generated(|name, p| generated_keys.contains(&(name, p)))?; }
    let mut generated_removed = 0usize;
    for descriptor in &manifest.generated_objects {
        if objects.is_some_and(|s| s.removed_generated(&descriptor.object_name, descriptor.position))
            || containers.is_some_and(|s| s.removed_generated(&descriptor.object_name, descriptor.position)) {
            generated_removed += 1;
            continue;
        }
        let resolved = match root.object_database().resolve_config(
            &descriptor.object_name,
            descriptor.parameters.clone(),
        ) {
            Ok(resolved) => resolved,
            Err(error) => {
                generated_objects_deferred = generated_objects_deferred.saturating_add(1);
                tracing::warn!(
                    world = %metadata.world_key,
                    object = %descriptor.object_name,
                    source = %descriptor.source,
                    error = %error,
                    "generated Object config resolution failed"
                );
                continue;
            }
        };
        let orientation_index = match usize::try_from(descriptor.orientation_index) {
            Ok(index) => index,
            Err(error) => {
                generated_objects_deferred = generated_objects_deferred.saturating_add(1);
                tracing::warn!(
                    world = %metadata.world_key,
                    object = %descriptor.object_name,
                    error = %error,
                    "generated Object orientation index does not fit usize"
                );
                continue;
            }
        };
        let slot_count = resolved.parameters.get("slotCount")
            .or_else(|| resolved.config.get("slotCount"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if slot_count > 0 {
            let Some(service) = containers else {
                generated_containers_deferred = generated_containers_deferred.saturating_add(1);
                continue;
            };
            if service.find_generated_match(&descriptor.object_name, descriptor.position).is_some() {
                generated_containers_reused = generated_containers_reused.saturating_add(1);
                continue;
            }
            let orientations = match crate::item::object::compile_object_placement_orientations(
                &resolved, root.gameplay().as_ref(), root.assets(),
            ) {
                Ok(orientations) => orientations,
                Err(error) => {
                    generated_containers_deferred = generated_containers_deferred.saturating_add(1);
                    tracing::warn!(world=%metadata.world_key, object=%descriptor.object_name, error=%error,
                        "generated Container orientation compilation failed");
                    continue;
                }
            };
            let Some(selected) = orientations.get(orientation_index) else {
                generated_containers_deferred = generated_containers_deferred.saturating_add(1);
                tracing::warn!(world=%metadata.world_key, object=%descriptor.object_name, orientation_index,
                    configured_orientations=orientations.len(), "generated Container orientation disappeared");
                continue;
            };
            match service.create_generated_object_batched(
                &resolved,
                descriptor.position,
                descriptor.direction,
                selected,
                manifest.threat_level,
                descriptor.seed,
            ) {
                Ok(created) => {
                    generated_containers_materialized = generated_containers_materialized.saturating_add(1);
                    if !created.overflow.is_empty() {
                        tracing::warn!(world=%metadata.world_key, object=%descriptor.object_name,
                            overflow_items=created.overflow.len(), "generated Container treasure overflow is retained for later ItemDrop materialization");
                    }
                }
                Err(error) => {
                    generated_containers_deferred = generated_containers_deferred.saturating_add(1);
                    tracing::trace!(world=%metadata.world_key, object=%descriptor.object_name,
                        source=%descriptor.source, x=descriptor.position[0], y=descriptor.position[1], error=%error,
                        "generated Container retained in Generation.json until its wire layout is admitted");
                }
            }
            continue;
        }

        let Some(service) = objects else {
            generated_objects_deferred = generated_objects_deferred.saturating_add(1);
            continue;
        };
        if service.find_generated_match(
            &descriptor.object_name,
            &descriptor.parameters,
            descriptor.position,
        ).is_some() {
            generated_objects_reused = generated_objects_reused.saturating_add(1);
            continue;
        }
        match service.create_generated_object_batched(
            &resolved,
            descriptor.position,
            descriptor.direction,
            orientation_index,
        ) {
            Ok(_) => generated_objects_materialized = generated_objects_materialized.saturating_add(1),
            Err(error) => {
                generated_objects_deferred = generated_objects_deferred.saturating_add(1);
                tracing::trace!(
                    world = %metadata.world_key,
                    object = %descriptor.object_name,
                    source = %descriptor.source,
                    x = descriptor.position[0],
                    y = descriptor.position[1],
                    error = %error,
                    "generated Object retained in Generation.json until its Object subtype/wire layout is admitted"
                );
            }
        }
    }

    // Generation.json is deterministic and remains the recovery source until
    // this point. Persist each registry once after the population batch rather
    // than serializing + atomically replacing a growing store thousands of
    // times while a player is waiting for WorldStart.
    if generated_objects_materialized > 0 {
        if let Some(service) = objects { service.flush()?; }
    }
    if generated_containers_materialized > 0 {
        if let Some(service) = containers { service.flush()?; }
    }

    let mut plants_loaded = 0usize;
    let mut plants_skipped = 0usize;
    let mut legacy_plants_repositioned = 0usize;
    let mut generation_sector_cache = BTreeMap::<SectorPos, CompactSector>::new();
    let mut occupied_plant_spaces = BTreeSet::<TilePos>::new();
    for (plant_index, descriptor) in manifest.generated_plants.iter().enumerate() {
        let plant_key: Arc<str> = Arc::from(format!(
            "{}:{}:{}:{}:{}",
            descriptor.distribution_index,
            descriptor.position[0],
            descriptor.position[1],
            descriptor.seed,
            plant_index,
        ));
        if destroyed_plants.contains(&plant_key) { continue; }
        let distribution_index = descriptor.distribution_index as usize;
        let Some(Some(distribution)) = compiled_plant_distributions.get(distribution_index) else {
            plants_skipped = plants_skipped.saturating_add(1);
            tracing::trace!(
                world = %metadata.world_key,
                distribution_index,
                x = descriptor.position[0],
                y = descriptor.position[1],
                "generated Plant placement skipped because the resolved distribution has no admitted Plant-family item"
            );
            continue;
        };
        let selection_position = descriptor.selection_position.unwrap_or(descriptor.position);
        let selected_item = if descriptor.force_first_tree {
            distribution.first_tree_primary()
        } else {
            distribution.item_to_place(selection_position[0], selection_position[1]).map(|placement| placement.item)
        };
        let Some(selected_item) = selected_item else {
            plants_skipped = plants_skipped.saturating_add(1);
            tracing::trace!(
                world = %metadata.world_key,
                distribution_index,
                x = descriptor.position[0],
                y = descriptor.position[1],
                force_first_tree = descriptor.force_first_tree,
                "generated Plant placement skipped because the persisted distribution no longer selects the requested Plant"
            );
            continue;
        };

        // v0.33.1 manifests stored the selection tile directly. Vanilla's
        // simplePlacePlant tries nearby offsets so a wide tree can satisfy all
        // of its roots. Repair those old descriptors at load time without
        // changing their destruction key. New manifests already persist the
        // resolved placement and therefore use only that exact position.
        let legacy_manifest = descriptor.selection_position.is_none();
        let offsets: &[(i32, i32)] = if legacy_manifest {
            &[(0, 0), (-1, 0), (1, 0), (-2, 0), (2, 0), (-1, 1), (-1, -1), (1, 1), (1, -1)]
        } else {
            &[(0, 0)]
        };
        let mut selected = None;
        for &(offset_x, offset_y) in offsets {
            let position = TilePos::new(
                metadata.geometry.xwrap_i32(descriptor.position[0].saturating_add(offset_x)),
                descriptor.position[1].saturating_add(offset_y),
            );
            let wire = match build_plant_wire_entity(
                root.assets(),
                &selected_item,
                descriptor.seed,
                position,
                crate::game::EntityId::NULL,
            ) {
                Ok(wire) => wire,
                Err(error) => {
                    tracing::trace!(
                        world = %metadata.world_key,
                        x = position.x,
                        y = position.y,
                        error = %error,
                        "generated Plant candidate could not be built"
                    );
                    continue;
                }
            };
            if legacy_manifest && !legacy_generated_plant_position_valid(
                repository,
                metadata,
                &mut generation_sector_cache,
                &occupied_plant_spaces,
                position,
                &wire.authority,
            )? {
                continue;
            }
            selected = Some((position, wire));
            break;
        }
        let Some((position, mut wire)) = selected else {
            plants_skipped = plants_skipped.saturating_add(1);
            tracing::trace!(
                world = %metadata.world_key,
                x = descriptor.position[0],
                y = descriptor.position[1],
                "generated Plant placement skipped because no Vanilla offset satisfied its roots and spaces"
            );
            continue;
        };
        if let Some(segment) = cut_plants.get(&plant_key) { wire.cut_at_segment(*segment); }
        if legacy_manifest && position != TilePos::new(descriptor.position[0], descriptor.position[1]) {
            legacy_plants_repositioned = legacy_plants_repositioned.saturating_add(1);
        }

        let handle = match runtime.allocate_static_handle(Vec2::new(position.x as f32, position.y as f32)) {
            Ok(handle) => handle,
            Err(error) => {
                plants_skipped = plants_skipped.saturating_add(1);
                tracing::warn!(
                    world = %metadata.world_key,
                    x = position.x,
                    y = position.y,
                    error = %error,
                    "generated Plant placement skipped because no server entity id was available"
                );
                continue;
            }
        };
        wire.create.entity_id = handle.id.0;
        let authority = wire.authority;
        if let Err(error) = arena.register_server_entity_with_snapshot(wire.create, None) {
            runtime.release_static_handle(handle);
            plants_skipped = plants_skipped.saturating_add(1);
            tracing::warn!(
                world = %metadata.world_key,
                x = position.x,
                y = position.y,
                error = %error,
                "generated Plant registration skipped"
            );
            continue;
        }
        for relative in authority.spaces.iter().copied() {
            let world_position = TilePos::new(
                metadata.geometry.xwrap_i32(position.x.saturating_add(relative.x)),
                position.y.saturating_add(relative.y),
            );
            occupied_plant_spaces.insert(world_position);
        }
        plants.insert(handle.id.0, RuntimePlantState {
            key: Some(plant_key),
            handle,
            tile_position: position,
            authority,
            damage_percentage: 0.0,
            damage_effect_time: 0.0,
            damage_type: TileDamageType::Protected,
            harvested: false,
            damage_x: 0.0, damage_y: 0.0, damage_events: 0,
        });
        plants_loaded = plants_loaded.saturating_add(1);
    }

    let mut creatures_loaded = 0usize;
    let mut creatures_deferred = 0usize;
    let mut creature_deferred_reasons = BTreeMap::<String, usize>::new();
    for descriptor in manifest.generated_creatures.iter().filter(|_| initial_creatures) {
        let position = metadata.geometry.limit_f32(Vec2::new(
            descriptor.position[0],
            descriptor.position[1],
        ));
        let Some(definition) = root.entities().monster(&descriptor.monster_type) else {
            creatures_deferred = creatures_deferred.saturating_add(1);
            *creature_deferred_reasons.entry("missing-archetype".into()).or_default() += 1;
            tracing::warn!(
                world = %metadata.world_key,
                spawn_type = %descriptor.spawn_type,
                monster = %descriptor.monster_type,
                "generated Monster placement skipped because the resolved archetype is missing"
            );
            continue;
        };
        let spec = definition.spawn_spec_with_parameters(
            descriptor.seed,
            position,
            descriptor.parameters.clone(),
        );
        let (handle, _) = match runtime.spawn(spec, crate::game::WorldStep(0), metadata.geometry) {
            Ok(result) => result,
            Err(error) => {
                creatures_deferred = creatures_deferred.saturating_add(1);
                *creature_deferred_reasons.entry(format!("spawn: {error:#}")).or_default() += 1;
                tracing::warn!(
                    world = %metadata.world_key,
                    monster = %descriptor.monster_type,
                    error = %error,
                    "generated Monster placement skipped"
                );
                continue;
            }
        };
        match register_simulated_entity_wire(runtime, arena, root, handle, manifest.threat_level) {
            Ok(_) => creatures_loaded = creatures_loaded.saturating_add(1),
            Err(error) => {
                let _ = runtime.despawn(handle);
                creatures_deferred = creatures_deferred.saturating_add(1);
                *creature_deferred_reasons.entry(format!("wire: {error:#}")).or_default() += 1;
                tracing::trace!(
                    world = %metadata.world_key,
                    monster = %descriptor.monster_type,
                    error = %error,
                    "generated Monster retained in the population manifest after creature preparation or wire encoding failed"
                );
            }
        }
    }

    let mut dungeon_actors_loaded = 0usize;
    let mut dungeon_actors_deferred = 0usize;
    for (index, descriptor) in manifest.dungeon_deferred_entities.iter().enumerate() {
        // Already created once and persisted (or killed) in ServerEntities.json.
        if skip_dungeon_actors && matches!(descriptor.family.trim().to_ascii_lowercase().as_str(), "npc" | "monster" | "stagehand") { continue; }
        let position = metadata.geometry.limit_f32(Vec2::new(
            descriptor.position[0],
            descriptor.position[1],
        ));
        let seed = generation_entity_seed(
            manifest.seeds.root,
            index,
            &descriptor.family,
            &descriptor.name,
            position,
        );
        // DungeonGeneratorWorld::placeVehicle: create(name, parameters),
        // setPosition(Vec2F(tile)).
        if descriptor.family.trim().eq_ignore_ascii_case("vehicle") {
            let placed = entity_store::spawn_vehicle_into(runtime, arena, root, metadata.geometry,
                entity_store::VehicleSource::New { name: &descriptor.name, position, dynamic_config: descriptor.parameters.clone() }, None);
            match placed {
                Ok(_) => dungeon_actors_loaded = dungeon_actors_loaded.saturating_add(1),
                Err(error) => {
                    dungeon_actors_deferred = dungeon_actors_deferred.saturating_add(1);
                    tracing::warn!(world = %metadata.world_key, vehicle = %descriptor.name, error = %format!("{error:#}"), "dungeon vehicle placement skipped");
                }
            }
            continue;
        }
        // DungeonGeneratorWorld::spawnStagehand: createStagehand(type,
        // definition.parameters) then setPosition(Vec2F(tile)).
        if descriptor.family.trim().eq_ignore_ascii_case("stagehand") {
            let type_name = descriptor.parameters.get("type").and_then(Value::as_str).unwrap_or(&descriptor.name);
            let extra = descriptor.parameters.get("parameters").cloned().unwrap_or(Value::Null);
            let placed = root.entities().stagehand_config(type_name, &extra)
                .with_context(|| format!("unknown stagehand type '{type_name}'"))
                .and_then(|config| entity_store::spawn_stagehand_into(runtime, arena, root, metadata.geometry, config, Some(position)));
            match placed {
                Ok(_) => dungeon_actors_loaded = dungeon_actors_loaded.saturating_add(1),
                Err(error) => {
                    dungeon_actors_deferred = dungeon_actors_deferred.saturating_add(1);
                    tracing::warn!(world = %metadata.world_key, stagehand = %type_name, error = %format!("{error:#}"), "dungeon stagehand placement skipped");
                }
            }
            continue;
        }
        let spec = match descriptor.family.trim().to_ascii_lowercase().as_str() {
            "monster" => {
                let Some(definition) = root.entities().monster(&descriptor.name) else {
                    dungeon_actors_deferred = dungeon_actors_deferred.saturating_add(1);
                    tracing::warn!(
                        world = %metadata.world_key,
                        source_part = %descriptor.source_part,
                        monster = %descriptor.name,
                        "dungeon Monster placement skipped because the resolved archetype is missing"
                    );
                    continue;
                };
                {
                    // DungeonGeneratorWorld::spawnNpc (kind monster): the
                    // brush's `parameters` are the unique parameters and
                    // default to persistent; an explicit brush seed wins.
                    let (seed, parameters) = if descriptor.parameters.get("kind").is_some() || descriptor.parameters.get("typeName").is_some() {
                        let mut unique = descriptor.parameters.get("parameters").cloned().filter(Value::is_object).unwrap_or_else(|| serde_json::json!({}));
                        if let Some(o) = unique.as_object_mut() { o.entry("persistent").or_insert(Value::Bool(true)); }
                        (descriptor.parameters.get("seed").and_then(Value::as_u64).unwrap_or(seed), unique)
                    } else {
                        (seed, descriptor.parameters.clone())
                    };
                    definition.spawn_spec_with_parameters(seed, position, parameters)
                }
            }
            "npc" => {
                let Some(definition) = root.entities().npc(&descriptor.name) else {
                    dungeon_actors_deferred = dungeon_actors_deferred.saturating_add(1);
                    tracing::warn!(
                        world = %metadata.world_key,
                        source_part = %descriptor.source_part,
                        npc = %descriptor.name,
                        "dungeon NPC placement skipped because the resolved archetype is missing"
                    );
                    continue;
                };
                definition.spawn_spec_with_parameters(seed, position, descriptor.parameters.clone())
            }
            family => {
                dungeon_actors_deferred = dungeon_actors_deferred.saturating_add(1);
                tracing::trace!(
                    world = %metadata.world_key,
                    source_part = %descriptor.source_part,
                    family,
                    archetype = %descriptor.name,
                    "dungeon entity descriptor retained in Generation.json until its server-master family is admitted"
                );
                continue;
            }
        };
        let (handle, _) = match runtime.spawn(spec, crate::game::WorldStep(0), metadata.geometry) {
            Ok(result) => result,
            Err(error) => {
                dungeon_actors_deferred = dungeon_actors_deferred.saturating_add(1);
                tracing::warn!(
                    world = %metadata.world_key,
                    family = %descriptor.family,
                    archetype = %descriptor.name,
                    error = %error,
                    "dungeon actor placement skipped"
                );
                continue;
            }
        };
        match register_simulated_entity_wire(runtime, arena, root, handle, manifest.threat_level) {
            Ok(_) => dungeon_actors_loaded = dungeon_actors_loaded.saturating_add(1),
            Err(error) => {
                let _ = runtime.despawn(handle);
                dungeon_actors_deferred = dungeon_actors_deferred.saturating_add(1);
                tracing::trace!(
                    world = %metadata.world_key,
                    family = %descriptor.family,
                    archetype = %descriptor.name,
                    error = %error,
                    "dungeon actor retained in Generation.json until its complete protocol-747 initial NetElement store is admitted"
                );
            }
        }
    }

    tracing::info!(
        world = %metadata.world_key,
        plants_loaded,
        plants_skipped,
        legacy_plants_repositioned,
        generated_objects_materialized,
        generated_objects_reused,
        generated_objects_deferred,
        generated_removed,
        generated_containers_materialized,
        generated_containers_reused,
        generated_containers_deferred,
        creatures_loaded,
        creatures_deferred,
        creature_deferred_reasons = ?creature_deferred_reasons,
        dungeon_actors_loaded,
        dungeon_actors_deferred,
        live_heap_mb = crate::diagnostics::heap::live_megabytes(),
        "asset-driven generated entity population loaded"
    );
    Ok(())
}

fn legacy_generated_plant_position_valid(
    repository: &RustWorldRepository,
    metadata: &RustWorldMetadata,
    sector_cache: &mut BTreeMap<SectorPos, CompactSector>,
    occupied_plant_spaces: &BTreeSet<TilePos>,
    tile_position: TilePos,
    authority: &PlantAuthority,
) -> Result<bool> {
    for root in authority.roots.iter().copied() {
        let position = TilePos::new(
            metadata.geometry.xwrap_i32(tile_position.x.saturating_add(root.x)),
            tile_position.y.saturating_add(root.y),
        );
        let Some(tile) = generation_repository_tile(repository, metadata, sector_cache, position)? else {
            return Ok(false);
        };
        if !is_connectable_material(tile.foreground_material) {
            return Ok(false);
        }
    }
    for space in authority.spaces.iter().copied() {
        let position = TilePos::new(
            metadata.geometry.xwrap_i32(tile_position.x.saturating_add(space.x)),
            tile_position.y.saturating_add(space.y),
        );
        let Some(tile) = generation_repository_tile(repository, metadata, sector_cache, position)? else {
            return Ok(false);
        };
        if tile.foreground_material != EMPTY_MATERIAL_ID || occupied_plant_spaces.contains(&position) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn generation_repository_tile(
    repository: &RustWorldRepository,
    metadata: &RustWorldMetadata,
    sector_cache: &mut BTreeMap<SectorPos, CompactSector>,
    position: TilePos,
) -> Result<Option<DenseTile>> {
    if position.y < 0 || position.y >= metadata.geometry.height() as i32 {
        return Ok(None);
    }
    let position = TilePos::new(match metadata.topology {
        WorldTopology::Cyclic => metadata.geometry.xwrap_i32(position.x),
        WorldTopology::Barriered if position.x >= 0 && position.x < metadata.geometry.width() as i32 => position.x,
        WorldTopology::Barriered => return Ok(None),
    }, position.y);
    let sector_position = WorldGeometry::tile_to_sector(position);
    if !sector_cache.contains_key(&sector_position) {
        if !repository.sector_exists(&metadata.world_key, sector_position) {
            return Ok(None);
        }
        sector_cache.insert(
            sector_position,
            repository.load_sector(&metadata.world_key, sector_position)?,
        );
    }
    let local = WorldGeometry::tile_offset_in_sector(position);
    let index = CompactSector::local_index(Vec2::new(i32::from(local.x), i32::from(local.y)))?;
    Ok(Some(*sector_cache
        .get(&sector_position)
        .context("generation sector cache lost a loaded sector")?
        .tile(index)?))
}

fn generation_entity_seed(
    root_seed: u64,
    index: usize,
    family: &str,
    name: &str,
    position: Vec2<f32>,
) -> u64 {
    let mut state = 0xcbf2_9ce4_8422_2325u64 ^ root_seed.rotate_left(17);
    for byte in index
        .to_le_bytes()
        .into_iter()
        .chain(family.bytes())
        .chain([0xff])
        .chain(name.bytes())
        .chain(position.x.to_bits().to_le_bytes())
        .chain(position.y.to_bits().to_le_bytes())
    {
        state ^= u64::from(byte);
        state = state.wrapping_mul(0x0000_0100_0000_01b3);
    }
    state
}

fn flush_storage(storage: &mut PersistentWorldState) -> Result<usize> {
    let positions = storage.cache.positions().collect::<Vec<_>>();
    let mut flushed = 0usize;
    for position in positions {
        let Some(sector) = storage.cache.get_mut(position).filter(|sector| sector.dirty_count()>0) else { continue; };
        // Persist a clean view without cloning 20 KiB of tiles. Restore the
        // 128-byte dirty mask if validation, encoding or storage rejects it.
        let dirty = *sector.dirty_words();
        sector.clear_dirty();
        if let Err(error) = storage.repository.save_sector(&storage.metadata.world_key, sector) {
            sector.restore_dirty_words(dirty);
            return Err(error);
        }
        flushed = flushed.saturating_add(1);
    }
    persist_metadata(storage)?;
    Ok(flushed)
}

fn world_info_from_rust(
    metadata: &RustWorldMetadata,
    loaded_sectors: Vec<WorldSectorInfo>,
    persisted_sectors: usize,
) -> WorldInfo {
    WorldInfo {
        world: metadata.world_key.clone(),
        backend: WorldBackend::Rust,
        actor_loaded: true,
        generation: metadata.generation,
        width: metadata.geometry.width(),
        height: metadata.geometry.height(),
        topology: metadata.topology,
        protected_dungeon_ids: metadata.protected_dungeon_ids.iter().copied().collect(),
        spawn: [metadata.spawn.x, metadata.spawn.y],
        respawn_in_world: metadata.respawn_in_world,
        clock_scale: metadata.clock_scale,
        epoch_time: metadata.epoch_time,
        loaded_sectors,
        persisted_sectors,
    }
}

fn validate_clock_scale(scale: f32) -> Result<()> {
    if !scale.is_finite() || !(0.0..=1024.0).contains(&scale) {
        bail!("clock scale must be finite and inside [0, 1024]");
    }
    Ok(())
}

fn validate_position(position: Vec2<f32>) -> Result<()> {
    if !position.x.is_finite() || !position.y.is_finite() {
        bail!("world position must contain finite coordinates");
    }
    Ok(())
}

#[allow(clippy::type_complexity)]
fn load_destroyed_plants(path: &Path, storage: Option<&crate::world::writeback::WriteBackStore>) -> Result<(BTreeSet<Arc<str>>, Vec<LivePlantRecord>, BTreeMap<Arc<str>, i32>)> {
    let Some(bytes) = crate::world::writeback::load_json(storage, path)
        .with_context(|| format!("read Plant persistence {}", path.display()))? else { return Ok(Default::default()); };
    let value: Value = serde_json::from_slice(&bytes).with_context(|| format!("parse Plant persistence {}", path.display()))?;
    let version = value.get("formatVersion").and_then(Value::as_u64).unwrap_or(1);
    if version != 1 { bail!("unsupported Plant persistence formatVersion {version}"); }
    let entries = value.get("destroyed").and_then(Value::as_array)
        .context("Plant persistence destroyed must be an array")?;
    let mut output = BTreeSet::new();
    for (index, entry) in entries.iter().enumerate() {
        let key = entry.as_str().with_context(|| format!("Plant persistence destroyed[{index}] must be a string"))?;
        output.insert(Arc::from(key));
    }
    // Absent in files written before alpha.45.
    let live = match value.get("live") {
        Some(live) => serde_json::from_value(live.clone()).with_context(|| format!("parse Plant persistence live {}", path.display()))?,
        None => Vec::new(),
    };
    // Absent in files written before alpha.48.
    let cut = match value.get("cut") {
        Some(cut) => serde_json::from_value(cut.clone()).with_context(|| format!("parse Plant persistence cut {}", path.display()))?,
        None => BTreeMap::new(),
    };
    Ok((output, live, cut))
}

fn plant_store_text(destroyed: &BTreeSet<Arc<str>>, live: &[&LivePlantRecord], cut: &BTreeMap<Arc<str>, i32>) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&serde_json::json!({"formatVersion": 1, "destroyed": destroyed, "live": live, "cut": cut}))?)
}

#[cfg(test)]
mod protection_tests {
    use super::*;
    use std::{sync::Arc, time::{SystemTime, UNIX_EPOCH}};

    fn temporary_directory(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "flux-{label}-{}-{}",
            crate::runtime::process_id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ))
    }

    /// WorldServer::writeMetadata / readMetadata keep `worldProperties`.
    #[test]
    fn world_properties_survive_unload_and_reload() {
        let directory = temporary_directory("world-properties");
        let repository = Arc::new(RustWorldRepository::new(&directory).unwrap());
        let metadata = RustWorldMetadata::new("ClientShipWorld:00112233445566778899aabbccddeeff", WorldGeometry::new(64, 64)).unwrap();
        repository.create_world(&metadata).unwrap();
        let mut runtime = RustWorldRuntime::persistent(metadata.clone(), repository.clone(), None, 8).unwrap();
        runtime.set_property("ship.fuel".into(), serde_json::json!(250));
        runtime.set_property("invinciblePlayers".into(), serde_json::json!(true));
        runtime.flush().unwrap();
        runtime.remove_property("invinciblePlayers");
        runtime.stage_persistence().unwrap();
        drop(runtime);
        let reloaded = RustWorldRuntime::persistent(metadata, repository, None, 8).unwrap();
        assert_eq!(reloaded.kernel.property("ship.fuel"), Some(&serde_json::json!(250)));
        assert_eq!(reloaded.kernel.property("invinciblePlayers"), None);
        drop(reloaded);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    #[ignore = "manual static-world microbenchmark, not a player benchmark"]
    fn benchmark_static_world_avoids_unused_lua_snapshot() {
        let directory = temporary_directory("static-world-benchmark");
        let repository = Arc::new(RustWorldRepository::new(&directory).unwrap());
        let metadata = RustWorldMetadata::new("InstanceWorld:static-benchmark:-:-", WorldGeometry::new(4096, 1024)).unwrap();
        repository.create_world(&metadata).unwrap();
        let mut runtime = RustWorldRuntime::persistent(metadata, repository, None, 8).unwrap();
        for index in 0..13144 {
            let handle = runtime.server_entities.allocate_static_handle(Vec2::new((index % 4096) as f32, (index / 4096) as f32)).unwrap();
            runtime.entities.register_server_entity(EntityCreate { entity_type: EntityType::Plant,
                entity_id: handle.id.0, store_data: vec![], first_net_state: vec![] }).unwrap();
        }
        let start = std::time::Instant::now();
        for _ in 0..120 { std::hint::black_box(runtime.gameplay_lua_snapshot(WorldStep(1)).unwrap()); }
        let unused_snapshot = start.elapsed();
        let start = std::time::Instant::now(); runtime.advance(120).unwrap(); let ticks = start.elapsed();
        println!("static_world entities=13144 steps=120 avoided_snapshot_us={} optimized_tick_total_us={}", unused_snapshot.as_micros(), ticks.as_micros());
        assert_eq!(runtime.entities.stats().entities, 13144);
        drop(runtime); std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn rejected_sector_checkpoint_remains_retryable_without_losing_tiles() {
        let directory=temporary_directory("failed-sector-checkpoint");
        let repository=Arc::new(RustWorldRepository::new(&directory).unwrap());
        let world="InstanceWorld:failed-checkpoint:-:-";
        let metadata=RustWorldMetadata::new(world,WorldGeometry::new(64,64)).unwrap();
        repository.create_world(&metadata).unwrap();
        let mut runtime=RustWorldRuntime::persistent(metadata,repository.clone(),None,8).unwrap();
        let tile=DenseTile { foreground_material:37,collision:4,..Default::default() };
        runtime.set_tile(SectorPos::new(0,0),33,tile).unwrap();
        let sectors=repository.runtime_directory(world).parent().unwrap().join("sectors");
        std::fs::remove_dir(&sectors).unwrap();std::fs::write(&sectors,b"blocked").unwrap();
        assert!(runtime.stage_persistence().is_err());
        std::fs::remove_file(&sectors).unwrap();
        assert_eq!(runtime.stage_persistence().unwrap(),1);
        assert_eq!(*repository.load_sector(world,SectorPos::new(0,0)).unwrap().tile(33).unwrap(),tile);
        drop(runtime);drop(repository);std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn replication_batches_are_shared_and_overflow_is_explicit() {
        let mut runtime=RustWorldRuntime::ephemeral(WorldId::parse("InstanceWorld:queue:-:-").unwrap());
        runtime.attached_clients.extend([1,2]);
        let packet=PacketGroup { packet_type:crate::network::protocol::PacketType::EntityCreate,payload:vec![1,2,3] };
        runtime.enqueue_entity_broadcast(EntityBroadcast { recipients:vec![1,2],packets:vec![packet.clone()] });
        let a=runtime.drain_entity_packets(1,1).unwrap(); let b=runtime.drain_entity_packets(2,1).unwrap();
        assert!(Arc::ptr_eq(&a[0],&b[0]));
        let limit=MAX_PENDING_ENTITY_PACKETS_PER_CLIENT;
        runtime.enqueue_entity_broadcast(EntityBroadcast { recipients:vec![1],packets:vec![packet.clone();limit-1] });
        runtime.enqueue_entity_broadcast(EntityBroadcast { recipients:vec![1,2],packets:vec![packet;2] });
        assert!(runtime.drain_entity_packets(1,limit).unwrap_err().to_string().contains("FLUX-REPLICATION-OVERFLOW"));
        assert_eq!(runtime.drain_entity_packets(2,limit).unwrap().len(),2);
        assert!(runtime.pending_entity_packets[&1].packets.is_empty());
    }

    #[test]
    fn client_snapshot_reads_live_tiles_without_disk_checkpoint() {
        let directory=temporary_directory("live-snapshot");
        let store=crate::world::writeback::WriteBackStore::new(1<<20,false,std::time::Duration::from_secs(3600)).unwrap();
        let repository=Arc::new(RustWorldRepository::new(&directory).unwrap().with_writeback(store.clone()));
        let world="InstanceWorld:live-snapshot:-:-";
        let metadata=RustWorldMetadata::new(world,WorldGeometry::new(64,64)).unwrap();
        repository.create_world(&metadata).unwrap();
        let mut runtime=RustWorldRuntime::persistent(metadata,repository.clone(),None,8).unwrap();
        let tile=DenseTile { foreground_material:42,collision:4,..Default::default() };
        runtime.set_tile(SectorPos::new(0,0),33,tile).unwrap();
        runtime.advance(60).unwrap(); runtime.stage_persistence().unwrap();
        let snapshot=runtime.client_snapshot(None).unwrap();
        let sector=snapshot.sectors.iter().find(|sector|sector.position==SectorPos::new(0,0)).unwrap();
        assert_eq!(*sector.tile(CompactSector::local_index(TilePos::new(1,1)).unwrap()).unwrap(),tile);
        assert_eq!(store.stats().unwrap().disk_writes,0);
        assert!(store.stats().unwrap().dirty_records>0);
        store.flush().unwrap();
        assert_eq!(*repository.load_sector(world,SectorPos::new(0,0)).unwrap().tile(33).unwrap(),tile);
        drop(runtime); drop(repository); drop(store); std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn rootless_validation_world_advances_without_active_damage() {
        let root = temporary_directory("rootless-advance");
        let repository = Arc::new(RustWorldRepository::new(&root).unwrap());
        let world = "InstanceWorld:validation-world:-:-";
        let metadata = RustWorldMetadata::new(world, WorldGeometry::new(64, 64)).unwrap();
        repository.create_world(&metadata).unwrap();
        repository
            .save_sector(world, &CompactSector::new(SectorPos::new(0, 0)))
            .unwrap();

        let mut runtime =
            RustWorldRuntime::persistent(metadata, repository, None, 8).unwrap();
        runtime.advance(4).unwrap();
        assert!(runtime
            .persistent_storage_mut()
            .unwrap()
            .metadata
            .active_damaged_blocks
            .is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persisted_sparse_root_is_not_live_without_a_registered_tile_entity() {
        let root = temporary_directory("stale-root");
        let repository = Arc::new(RustWorldRepository::new(&root).unwrap());
        let world = "InstanceWorld:stale-root:-:-";
        let metadata = RustWorldMetadata::new(world, WorldGeometry::new(64, 64)).unwrap();
        repository.create_world(&metadata).unwrap();
        let mut sector = CompactSector::new(SectorPos::new(0, 0));
        let index = CompactSector::local_index(Vec2::new(4, 4)).unwrap();
        sector.set_root(index, Some(TileRoot { x: 4, y: 5 })).unwrap();
        sector.clear_dirty();
        repository.save_sector(world, &sector).unwrap();

        let mut runtime = RustWorldRuntime::persistent(metadata, repository, None, 8).unwrap();
        assert_eq!(runtime.root_source(TilePos::new(4, 4)).unwrap(), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn object_meta_material_space_is_not_a_root_and_is_cleared_on_removal() {
        let root = temporary_directory("object-material-root");
        let repository = Arc::new(RustWorldRepository::new(&root).unwrap());
        let world = "InstanceWorld:object-material-root:-:-";
        let metadata = RustWorldMetadata::new(world, WorldGeometry::new(64, 64)).unwrap();
        repository.create_world(&metadata).unwrap();
        repository.save_sector(world, &CompactSector::new(SectorPos::new(0, 0))).unwrap();
        let mut runtime = RustWorldRuntime::persistent(metadata, repository, None, 8).unwrap();
        let position = TilePos::new(6, 6);
        let object_root = TilePos::new(6, 5);
        runtime.set_object_material_space(
            position,
            crate::root::gameplay::OBJECT_SOLID_MATERIAL_ID,
            Some(object_root),
        ).unwrap();
        assert_eq!(runtime.root_source(position).unwrap(), None);
        assert_eq!(runtime.tile_and_liquid(position).unwrap().0.foreground_material, crate::root::gameplay::OBJECT_SOLID_MATERIAL_ID);
        runtime.set_object_material_space(position, EMPTY_MATERIAL_ID, None).unwrap();
        assert_eq!(runtime.tile_and_liquid(position).unwrap().0.foreground_material, EMPTY_MATERIAL_ID);
        assert_eq!(runtime.root_source(position).unwrap(), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ephemeral_plant_support_is_not_server_tile_root_or_placement_occupancy() {
        let root = temporary_directory("ephemeral-plant-root");
        let repository = Arc::new(RustWorldRepository::new(&root).unwrap());
        let world = "InstanceWorld:ephemeral-plant-root:-:-";
        let metadata = RustWorldMetadata::new(world, WorldGeometry::new(64, 64)).unwrap();
        repository.create_world(&metadata).unwrap();
        repository.save_sector(world, &CompactSector::new(SectorPos::new(0, 0))).unwrap();
        let mut runtime = RustWorldRuntime::persistent(metadata, repository, None, 8).unwrap();

        let tile_position = TilePos::new(10, 10);
        let support = TilePos::new(10, 9);
        runtime.register_plant_roots(42, tile_position, Arc::from([TilePos::new(0, -1)]), Arc::from([TilePos::new(0, 0)]), true).unwrap();

        assert_eq!(runtime.root_source(support).unwrap(), None);
        assert!(runtime.plant_by_support.get(&support).is_some_and(|ids| ids.contains(&42)));
        assert!(!runtime.entity_occupies_tile(tile_position).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn non_ephemeral_plant_support_publishes_root_source() {
        let root = temporary_directory("persistent-plant-root");
        let repository = Arc::new(RustWorldRepository::new(&root).unwrap());
        let world = "InstanceWorld:persistent-plant-root:-:-";
        let metadata = RustWorldMetadata::new(world, WorldGeometry::new(64, 64)).unwrap();
        repository.create_world(&metadata).unwrap();
        repository.save_sector(world, &CompactSector::new(SectorPos::new(0, 0))).unwrap();
        let mut runtime = RustWorldRuntime::persistent(metadata, repository, None, 8).unwrap();

        let tile_position = TilePos::new(12, 12);
        let support = TilePos::new(12, 11);
        runtime.register_plant_roots(43, tile_position, Arc::from([TilePos::new(0, -1)]), Arc::from([TilePos::new(0, 0)]), false).unwrap();

        assert_eq!(runtime.root_source(support).unwrap(), Some(tile_position));
        assert!(runtime.entity_occupies_tile(tile_position).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn vanilla_object_orientation_prefers_matching_direction_then_falls_back() {
        let root = temporary_directory("object-orientation");
        let repository = Arc::new(RustWorldRepository::new(&root).unwrap());
        let world = "InstanceWorld:object-orientation:-:-";
        let metadata = RustWorldMetadata::new(world, WorldGeometry::new(64, 64)).unwrap();
        repository.create_world(&metadata).unwrap();
        repository.save_sector(world, &CompactSector::new(SectorPos::new(0, 0))).unwrap();
        let mut runtime = RustWorldRuntime::persistent(metadata, repository, None, 8).unwrap();
        let candidate = |index, affinity| ObjectPlacementOrientation {
            index,
            direction_affinity: affinity,
            orientation: crate::item::ObjectOrientationAuthority {
                spaces: vec![[0, 0]],
                anchors: Vec::new(),
                anchor_any: false,
            },
            material_spaces: Vec::new(),
            animation: crate::entity::ObjectAnimationRuntime::default(),
        };
        let orientations = vec![candidate(0, None), candidate(1, Some(1)), candidate(2, Some(0))];
        assert_eq!(runtime.find_valid_object_orientation([5, 5], 1, &orientations).unwrap(), Some(1));
        assert_eq!(runtime.find_valid_object_orientation([5, 5], 0, &orientations).unwrap(), Some(2));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dungeon_style_protection_persists_tile_tags_and_protected_ids() {
        let root = temporary_directory("tile-protection");
        let repository = Arc::new(RustWorldRepository::new(&root).unwrap());
        let world = "InstanceWorld:protection-test:-:-";
        let metadata = RustWorldMetadata::new(world, WorldGeometry::new(64, 64)).unwrap();
        repository.create_world(&metadata).unwrap();
        repository.save_sector(world, &CompactSector::new(SectorPos::new(0, 0))).unwrap();

        let mut runtime = RustWorldRuntime::persistent(metadata, repository.clone(), None, 8).unwrap();
        let (result, sectors) = runtime
            .protect_region(Vec2::new(1, 1), Vec2::new(2, 2), 65_532)
            .unwrap();
        assert_eq!(result.affected_tiles, 4);
        assert_eq!(sectors.len(), 1);
        assert!(runtime.protection_at(Vec2::new(1, 1)).unwrap().protected);
        runtime.flush().unwrap();

        let reloaded_metadata = repository.load_metadata(world).unwrap();
        assert!(reloaded_metadata.protected_dungeon_ids.contains(&65_532));
        let sector = repository.load_sector(world, SectorPos::new(0, 0)).unwrap();
        let index = CompactSector::local_index(Vec2::new(1, 1)).unwrap();
        assert_eq!(sector.tile(index).unwrap().dungeon_id, 65_532);
        std::fs::remove_dir_all(root).unwrap();
    }
}

impl RustWorldRuntime {
    pub(crate) fn native_parameter(&self, name: &str) -> Result<Value> {
        self.native_parameters.get(name).cloned().with_context(|| format!("CPS-0205: missing world parameter {name}"))
    }
    pub(crate) fn native_weather_wind(&self) -> f32 { self.weather.as_ref().map_or(0.0, |weather| weather.snapshot().wind) }
    pub(crate) fn native_weather_effects(&self) -> Vec<String> { self.weather.as_ref().map_or_else(Vec::new, |weather| weather.active_status_effects()) }
    pub(crate) fn native_wind(&mut self, position: Vec2<f32>) -> Result<f32> {
        let (tile, _) = self.vanilla_tile(TilePos::new(position.x.floor() as i32, position.y.floor() as i32))?;
        Ok(if tile.foreground_material != EMPTY_MATERIAL_ID || tile.background_material != EMPTY_MATERIAL_ID { 0.0 } else { self.native_weather_wind() })
    }
    pub(crate) fn native_level(&self) -> f32 { self.world_threat_level }
    pub(crate) fn native_requests(&mut self) -> Vec<crate::world::provider::NativeRequest> {
        std::mem::take(&mut self.native_requests)
    }
    pub(crate) fn native_reserve(&mut self, position: Vec2<f32>) -> Result<EntityHandle> {
        self.server_entities.reserve_static_handle(position)
    }
    pub(crate) fn native_release(&mut self, handle: EntityHandle) {
        self.server_entities.release_static_handle(handle);
    }
    pub(crate) fn native_register(&mut self, handle: EntityHandle, create: EntityCreate, live: bool) -> Result<()> {
        self.entities.register_server_entity(create)?;
        if let Err(error) = self.server_entities.activate_static_handle(handle) {
            self.entities.destroy_server_entity_for(Vec::new(), EntityDestroy { entity_id: handle.id.0, final_net_state: Vec::new(), death: false })?;
            return Err(error);
        }
        if live {
            if let Some(spawner) = self.live_spawner.as_mut() {
                spawner.tracked.insert(handle.id.0); spawner.stats.admitted += 1;
            }
        }
        self.refresh_all_entity_interests()
    }
    pub(crate) fn native_publish(&mut self, handle: EntityHandle, position: Vec2<f32>, full: Vec<u8>, delta: Vec<u8>) -> Result<()> {
        self.entities.set_server_replication(handle.id.0, full, if delta.is_empty() { None } else { Some(delta) })?;
        self.server_entities.update_static_handle(handle, position)?;
        Ok(())
    }
    pub(crate) fn native_forget(&mut self, handle: EntityHandle, final_state: Vec<u8>, death: bool) -> Result<()> {
        if self.entities.entity_exists(handle.id.0) {
            let recipients = self.server_entities.clients_knowing(handle.id);
            let broadcast = self.entities.destroy_server_entity_for(recipients, EntityDestroy { entity_id: handle.id.0, final_net_state: final_state, death })?;
            self.enqueue_entity_broadcast(broadcast);
        }
        if let Some(spawner) = self.live_spawner.as_mut() { spawner.tracked.remove(&handle.id.0); }
        self.native_release(handle);
        Ok(())
    }
    fn native_store_path(&self) -> Result<PathBuf> {
        let storage = self.storage.as_ref().context("native entities require persistent Rust World")?;
        Ok(storage.repository.runtime_directory(&storage.metadata.world_key).join("NativeEntities.json"))
    }
    pub(crate) fn native_read_store(&self) -> Result<Vec<Value>> {
        let path = self.native_store_path()?;
        let storage = self.storage.as_ref().unwrap();
        let Some(bytes) = crate::world::writeback::load_json(storage.repository.writeback().map(Arc::as_ref), &path)? else { return Ok(Vec::new()); };
        if bytes.len() > 16 * 1024 * 1024 { bail!("CPS-0001: native entity store exceeds safety limit"); }
        let value: Value = serde_json::from_slice(&bytes)?;
        if value.get("formatVersion").and_then(Value::as_u64) != Some(1) {
            bail!("CPS-0005: unsupported native entity store version");
        }
        let entities = value.get("entities").and_then(Value::as_array).context("native entity store missing entities")?;
        if entities.len() > 4096 { bail!("CPS-0001: too many stored native entities"); }
        Ok(entities.clone())
    }
    pub(crate) fn native_write_store(&self, values: Vec<Value>) -> Result<()> {
        let path = self.native_store_path()?;
        let bytes = serde_json::to_vec(&serde_json::json!({"formatVersion": 1, "entities": values}))?;
        if bytes.len() > 16 * 1024 * 1024 { bail!("CPS-0001: native entity store exceeds safety limit"); }
        let storage = self.storage.as_ref().unwrap();
        crate::world::writeback::save_json(storage.repository.writeback().map(Arc::as_ref), &path, bytes)
    }
}

impl RustWorldRuntime {
    pub(crate) fn native_handle(&self, id: i32) -> Result<EntityHandle> {
        self.server_entities.static_handle(id).context("CPS-0301: no Rust reservation for native id")
    }
    pub(crate) fn native_set_bounds(&mut self, key: (String, u64, String), bounds: [f32; 4]) -> Result<()> {
        if !bounds.iter().all(|v| v.is_finite()) || bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
            bail!("CPS-0204: invalid original Monster collision bounds");
        }
        self.native_bounds.insert(key, bounds);
        Ok(())
    }
    pub(crate) fn native_refresh(&mut self) -> Result<()> { self.refresh_all_entity_interests() }
    pub(crate) fn native_root(&self) -> Result<Arc<RustRoot>> { self.root.clone().context("CPS-0102: no asset root") }
    pub(crate) fn native_send(&mut self, recipients: Vec<u64>, packet: PacketGroup) {
        self.enqueue_entity_broadcast(EntityBroadcast { recipients, packets: vec![packet] });
    }
    pub(crate) fn native_notify(&mut self, notification: &crate::network::protocol::RemoteDamageNotification) -> Result<()> {
        let n = &notification.damage_notification;
        let owners = [self.entity_owner(n.target_entity_id), self.entity_owner(notification.source_entity_id)];
        let position = Vec2::new(n.position[0], n.position[1]);
        let geometry = self.host_geometry();
        let mut destinations = self.server_entities.combat_recipients(position, geometry).into_iter().collect::<BTreeSet<_>>();
        for owner in owners.into_iter().flatten().filter(|owner| *owner != 0) { destinations.insert(u64::from(owner)); }
        self.native_send(destinations.into_iter().collect(), notification.encode()?);
        Ok(())
    }
    pub(crate) fn native_spawn_drop(&mut self, item: &Value, position: Vec2<f32>, velocity: Vec2<f32>, eternal: bool, intangible_time: f32) -> Result<()> {
        let descriptor = ItemDescriptor::parse(item)?;
        self.spawn_item_drop(&descriptor, position, velocity, eternal, intangible_time)?;
        Ok(())
    }
}

impl RustWorldRuntime {
    pub(crate) fn native_damage_tiles(&mut self, request: DamageTileGroup) -> Result<i32> {
        let mut classification = 0;
        // TileEntity interception happens before ordinary block damage and can
        // yield a result even when no material damage outcome is returned.
        if request.layer == TileLayer::Foreground {
            for position in &request.positions {
                if let Some(source) = self.root_source(*position)? {
                    if self.plant_by_root.contains_key(&source) || self.object_by_root.contains_key(&source) {
                        let protected = request.damage.damage_type == TileDamageType::Protected || self.protection_at(*position)?.protected;
                        classification = classification.max(if protected { 1 } else { 2 });
                    }
                }
            }
        }
        let results = self.damage_tiles(request)?;
        let mut packets = Vec::new();
        for result in results {
            classification = classification.max(if result.protected { 1 } else { 2 });
            packets.extend(result.packets()?);
        }
        self.enqueue_packets_to_all(packets);
        Ok(classification)
    }
}
