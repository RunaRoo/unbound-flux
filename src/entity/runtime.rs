use super::{
    ai::{find_platform_path, line_of_sight, AiTarget, NavigationGrid, PlatformPathConfig, VisibilityGrid},
    model::{
        EntityActivity, EntityDamageResult, EntityHandle, EntityIdAllocator, ServerEntity,
        ServerEntityClass, ServerEntitySpec,
    },
    spatial::EntitySpatialIndex,
    movement::sync_into_controller,
    physics::{CollisionKind, PhysicsScratch, PhysicsWorld, RectF, V2},
};
use crate::{
    config::{
        DormantActivityPolicy, EngineConfig, EntityCullingPolicy, NpcTickingPolicy,
    },
    game::{EntityId, TilePos, Vec2, WorldGeometry, WorldStep},
    gameplay_lua::{GameplayWorldSnapshot, WorldGameplayLuaRuntime},
};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};


pub trait EntityWorldGrid: NavigationGrid + VisibilityGrid {
    fn geometry(&self) -> WorldGeometry;
    fn gravity_at(&mut self, position: Vec2<f32>) -> Result<f32>;
    fn liquid_percentage(&mut self, position: Vec2<f32>, collision_bounds: [f32; 4]) -> Result<f32>;
    /// Live tile access for gameplay Lua `world.*` tile callbacks. Grids that
    /// cannot provide it leave those callbacks unavailable.
    fn gameplay_tile_view(&mut self) -> Option<&mut dyn crate::gameplay_lua::GameplayTileView> { None }
    /// Tile collision kind byte (Vanilla `CollisionKind` order). Grids that
    /// only know solid/platform derive it from NavigationGrid.
    fn tile_collision(&mut self, position: TilePos) -> Result<u8> {
        Ok(if self.solid(position)? { 5 } else if self.platform(position)? { 2 } else { 1 })
    }
    /// `WorldImpl::liquidLevel(region)`: (most common liquid id, level).
    fn liquid_level(&mut self, region: [f32; 4]) -> Result<(u8, f32)> {
        Ok((0, self.liquid_percentage(Vec2::new(0.0, 0.0), region)?))
    }
}

/// `PhysicsWorld` view of an entity World grid for the Vanilla controllers.
pub struct GridPhysics<'a, G: EntityWorldGrid + ?Sized>(pub &'a mut G);

impl<G: EntityWorldGrid + ?Sized> PhysicsWorld for GridPhysics<'_, G> {
    fn geometry(&self) -> WorldGeometry { self.0.geometry() }
    fn gravity(&mut self, position: V2) -> Result<f32> { self.0.gravity_at(Vec2::new(position[0], position[1])) }
    fn tile_collision(&mut self, x: i32, y: i32) -> Result<CollisionKind> {
        CollisionKind::from_byte(self.0.tile_collision(TilePos::new(x, y))?)
    }
    fn liquid_level(&mut self, region: &RectF) -> Result<(u8, f32)> { self.0.liquid_level(region.to_array()) }
    fn liquid_level_at(&mut self, tile: [i32; 2]) -> Result<(u8, f32)> {
        let (x, y) = (tile[0] as f32, tile[1] as f32);
        self.0.liquid_level([x, y, x + 1.0, y + 1.0])
    }
}

thread_local! {
    /// Collision buffers reused by every entity physics tick on this World
    /// owner thread (Vanilla keeps equivalent buffers per controller).
    static PHYSICS_SCRATCH: std::cell::RefCell<PhysicsScratch> = std::cell::RefCell::new(PhysicsScratch::default());
}

#[derive(Debug, Clone, Copy)]
pub struct ClientEntityInterest {
    pub connection_id: u64,
    pub center: Vec2<f32>,
    pub radius: f32,
    /// `WorldClientState::window().padded(windowMonitoringBorder)` as
    /// [xMin, yMin, xMax, yMax] (WorldServer::isVisibleToPlayer).
    pub window: Option<[i32; 4]>,
    pub player_entity_id: Option<EntityId>,
}

impl ClientEntityInterest {
    pub fn validate(self) -> Result<()> {
        if !self.center.x.is_finite() || !self.center.y.is_finite() {
            bail!("client entity-interest center contains non-finite coordinates");
        }
        if !self.radius.is_finite() || self.radius <= 0.0 {
            bail!("client entity-interest radius must be finite and positive");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum EntityWorldEvent {
    Spawned { entity_id: i32, entity_type: String, archetype: String },
    ActivityChanged { entity_id: i32, activity: EntityActivity },
    Moved { entity_id: i32, position: Vec2<f32>, velocity: Vec2<f32> },
    Landed { entity_id: i32, impact_velocity: f32 },
    StatusEffectExpired { entity_id: i32, effect: String },
    AttackRequested { entity_id: i32, target_id: i32 },
    Died { entity_id: i32 },
    Despawned { entity_id: i32 },
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityTickReport {
    pub considered: usize,
    pub active: usize,
    pub background: usize,
    pub dormant: usize,
    pub ticked: usize,
    pub deferred: usize,
    pub path_searches: usize,
    pub visibility_queries: usize,
    pub events: Vec<EntityWorldEvent>,
    /// TickTracing: nanoseconds per entity-update segment.
    #[serde(skip)]
    pub timings: EntityTickTimings,
    /// TickTracing: (entity type, archetype, nanoseconds) per ticked entity.
    #[serde(skip)]
    pub hot: Vec<(&'static str, std::sync::Arc<str>, u64)>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct EntityTickTimings {
    pub lua: u64,
    /// Entity::init of entities that are not due to update this step.
    pub init: u64,
    /// Everything before the per-entity loop (snapshots, activity clusters).
    pub prepare: u64,
    pub should_die: u64,
    pub ai_physics: u64,
    pub npc_tools: u64,
    pub status: u64,
}

#[inline]
fn lap(mark: &mut std::time::Instant) -> u64 {
    let now = std::time::Instant::now();
    let nanos = now.duration_since(*mark).as_nanos().min(u64::MAX as u128) as u64;
    *mark = now;
    nanos
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRuntimeStats {
    pub server_entities: usize,
    pub active_entities: usize,
    pub background_entities: usize,
    pub dormant_entities: usize,
    pub indexed_entities: usize,
    pub observers: usize,
    pub spawned: u64,
    pub despawned: u64,
    pub ticks: u64,
    pub deferred_ticks: u64,
    pub live_spawning: Option<super::cell_spawn::SpawnStats>,
}

#[derive(Debug, Clone, Default)]
pub struct EntityInterestDelta {
    pub enters: Vec<EntityHandle>,
    pub updates: Vec<EntityHandle>,
    pub leaves: Vec<EntityId>,
}

#[derive(Debug, Clone, Copy)]
struct StaticEntityRecord {
    handle: EntityHandle,
    position: Vec2<f32>,
    /// `Entity::metaBoundBox`, relative to `position`.
    bounds: [f32; 4],
    net_version: u64,
}

/// Entities whose metaBoundBox reaches further than this from their position
/// are tested against every region instead of being looked up by position.
const WIDE_ENTITY_EXTENT: f32 = 16.0;
/// `Object::metaBoundBox` without an orientation; small wire entities
/// (drops, projectiles) are about this size.
const DEFAULT_STATIC_BOUNDS: [f32; 4] = [-1.0, -1.0, 1.0, 1.0];

fn is_wide(bounds: [f32; 4]) -> bool { bounds.iter().any(|edge| edge.abs() > WIDE_ENTITY_EXTENT) }

fn server_entity_meta_bounds(entity: &ServerEntity) -> [f32; 4] {
    entity.meta_bound_box().unwrap_or(entity.movement.collision_bounds)
}

pub struct ServerEntityRuntime {
    allocator: EntityIdAllocator,
    entities: BTreeMap<EntityId, ServerEntity>,
    /// Positive ids reserved for static server-mastered wire entities such as
    /// Plants. They share the Vanilla server id allocator with simulated actors
    /// but are not fed through actor AI or physics.
    static_handles: BTreeMap<EntityId, StaticEntityRecord>,
    spatial: EntitySpatialIndex,
    /// See WIDE_ENTITY_EXTENT.
    wide_entities: BTreeSet<EntityId>,
    interests: BTreeMap<u64, ClientEntityInterest>,
    /// Player::position by Player entity id, from the clients' own movement
    /// state. Never the camera: a window centre is off by up to a screen.
    player_positions: BTreeMap<i32, Vec2<f32>>,
    known_by_client: BTreeMap<u64, BTreeMap<EntityId, u64>>,
    geometry: WorldGeometry,
    engine: EngineConfig,
    /// Vanilla's loaded area this tick (engine.vanilla_loaded_area).
    loaded_area: Option<crate::world::loaded_area::LoadedAreaView>,
    spawned: u64,
    despawned: u64,
    ticks: u64,
    deferred_ticks: u64,
    tick_cursor: Option<EntityId>,
}

impl Default for ServerEntityRuntime {
    fn default() -> Self {
        Self {
            allocator: EntityIdAllocator::default(),
            entities: BTreeMap::new(),
            static_handles: BTreeMap::new(),
            spatial: EntitySpatialIndex::default(),
            wide_entities: BTreeSet::new(),
            interests: BTreeMap::new(),
            player_positions: BTreeMap::new(),
            known_by_client: BTreeMap::new(),
            geometry: WorldGeometry::default(),
            engine: EngineConfig::default(),
            loaded_area: None,
            spawned: 0,
            despawned: 0,
            ticks: 0,
            deferred_ticks: 0,
            tick_cursor: None,
        }
    }
}

impl ServerEntityRuntime {
    pub fn new(geometry: WorldGeometry) -> Result<Self> {
        Self::new_with_config(geometry, EngineConfig::default())
    }

    pub fn new_with_config(geometry: WorldGeometry, engine: EngineConfig) -> Result<Self> {
        geometry.validate()?;
        if geometry.is_null() {
            bail!("server entity runtime requires non-null World geometry");
        }
        if engine.maximum_entity_ticks_per_step == 0 {
            bail!("maximum entity ticks per World step must be positive");
        }
        if !engine.active_entity_radius.is_finite() || engine.active_entity_radius <= 0.0 {
            bail!("active entity radius must be finite and positive");
        }
        if !engine.entity_cluster_size_tiles.is_finite()
            || engine.entity_cluster_size_tiles < 1.0
        {
            bail!("entity cluster size must be finite and at least one tile");
        }
        Ok(Self {
            geometry,
            engine,
            ..Self::default()
        })
    }

    pub fn set_maximum_ticks_per_step(&mut self, maximum: usize) -> Result<()> {
        if maximum == 0 {
            bail!("maximum entity ticks per World step must be positive");
        }
        self.engine.maximum_entity_ticks_per_step = maximum;
        Ok(())
    }

    pub fn set_client_interest(&mut self, interest: ClientEntityInterest) -> Result<()> {
        interest.validate()?;
        self.interests.insert(interest.connection_id, interest);
        self.known_by_client.entry(interest.connection_id).or_default();
        Ok(())
    }

    pub(crate) fn combat_recipients(&self, position: Vec2<f32>, geometry: WorldGeometry) -> Vec<u64> {
        self.interests.values().filter(|interest|
            geometry.diff_f32(position.x, interest.center.x).powi(2)
                + (position.y - interest.center.y).powi(2) <= interest.radius.powi(2))
            .map(|interest| interest.connection_id).collect()
    }
    pub(crate) fn static_handle(&self, id: i32) -> Option<EntityHandle> {
        self.static_handles.get(&EntityId(id)).map(|record| record.handle)
    }

    pub fn engine_config(&self) -> &EngineConfig { &self.engine }

    pub fn observer_windows(&self) -> Vec<(Vec2<f32>, f32)> {
        self.interests.values().map(|interest| (interest.center, interest.radius)).collect()
    }

    pub fn has_client_interest(&self, connection_id: u64) -> bool {
        self.interests.contains_key(&connection_id)
    }

    pub fn client_interests(&self) -> impl Iterator<Item = &ClientEntityInterest> { self.interests.values() }

    pub fn client_interest(&self, connection_id: u64) -> Option<ClientEntityInterest> {
        self.interests.get(&connection_id).copied()
    }

    /// Client monitoring windows (padded), for `world.isVisibleToPlayer`.
    pub fn client_windows(&self) -> Vec<[i32; 4]> {
        self.interests.values().filter_map(|interest| interest.window).collect()
    }

    pub fn set_player_positions(&mut self, positions: BTreeMap<i32, Vec2<f32>>) {
        self.player_positions = positions;
    }

    /// Where a client's Player is. The window centre only stands in until
    /// the client's first movement state (or when it could not be decoded).
    pub fn interest_player_position(&self, interest: &ClientEntityInterest) -> Option<(i32, Vec2<f32>)> {
        let id = interest.player_entity_id?.0;
        Some((id, self.player_positions.get(&id).copied().unwrap_or(interest.center)))
    }

    /// Player::position of every client Player in this World. A Player has
    /// its position from its EntityCreate on; the client state that names it
    /// arrives later. Without it, a script that still follows the Player from
    /// an earlier visit (same entity id) fails and its pet dies.
    pub fn player_positions(&self) -> BTreeMap<i32, Vec2<f32>> {
        let mut positions = self.player_positions.clone();
        positions.extend(self.interests.values().filter_map(|interest| self.interest_player_position(interest)));
        positions
    }

    /// The Player entity a client connection controls.
    pub fn client_player_entity(&self, connection_id: u64) -> Option<i32> {
        self.interests.get(&connection_id)?.player_entity_id.map(|id| id.0)
    }

    pub fn remove_client_interest(&mut self, connection_id: u64) {
        self.interests.remove(&connection_id);
        self.known_by_client.remove(&connection_id);
    }

    pub fn spawn(
        &mut self,
        spec: ServerEntitySpec,
        step: WorldStep,
        geometry: WorldGeometry,
    ) -> Result<(EntityHandle, EntityWorldEvent)> {
        if self.geometry.is_null() { self.geometry = geometry; }
        let handle = self.allocator.allocate()?;
        let entity = ServerEntity::from_spec(handle, spec, step)?;
        self.spatial.insert(handle.id, entity.transform.position, geometry);
        let event = EntityWorldEvent::Spawned {
            entity_id: handle.id.0,
            entity_type: entity.entity_type().name().to_owned(),
            archetype: entity.archetype.to_string(),
        };
        if is_wide(server_entity_meta_bounds(&entity)) { self.wide_entities.insert(handle.id); }
        self.entities.insert(handle.id, entity);
        self.spawned = self.spawned.saturating_add(1);
        Ok((handle, event))
    }

    pub fn despawn(&mut self, handle: EntityHandle) -> Option<EntityWorldEvent> {
        if !self.allocator.is_current(handle) {
            return None;
        }
        let entity = self.entities.remove(&handle.id)?;
        self.spatial.remove(handle.id);
        self.wide_entities.remove(&handle.id);
        for known in self.known_by_client.values_mut() {
            known.remove(&handle.id);
        }
        self.allocator.release(entity.handle);
        self.despawned = self.despawned.saturating_add(1);
        Some(EntityWorldEvent::Despawned { entity_id: handle.id.0 })
    }

    /// Adopt a script-created entity initialized before world publication.
    pub fn insert_prepared(&mut self, mut entity: ServerEntity, geometry: WorldGeometry) -> Result<EntityHandle> {
        if self.entities.contains_key(&entity.handle.id) {
            bail!("prepared server entity {} is already live", entity.handle.id.0);
        }
        self.allocator.use_reserved(entity.handle.id);
        let handle = self.allocator.allocate()?;
        entity.handle = handle;
        self.spatial.insert(handle.id, entity.transform.position, geometry);
        if is_wide(server_entity_meta_bounds(&entity)) { self.wide_entities.insert(handle.id); }
        self.entities.insert(handle.id, entity);
        self.spawned = self.spawned.saturating_add(1);
        Ok(handle)
    }

    pub fn despawn_id(&mut self, id: EntityId) -> Option<EntityWorldEvent> {
        let handle = self.entities.get(&id)?.handle;
        self.despawn(handle)
    }

    pub fn entity(&self, id: EntityId) -> Option<&ServerEntity> { self.entities.get(&id) }
    pub fn entities(&self) -> impl Iterator<Item = &ServerEntity> { self.entities.values() }

    /// Reserve a static EntityId and record without publishing it into the
    /// spatial-interest index.  This is used for transactions that must make
    /// the EntityArena record authoritative before any client can discover the
    /// id through interest calculation.
    pub fn reserve_static_handle(&mut self, position: Vec2<f32>) -> Result<EntityHandle> {
        if !position.x.is_finite() || !position.y.is_finite() {
            bail!("static entity position contains non-finite coordinates");
        }
        let handle = self.allocator.allocate()?;
        let position = self.geometry.limit_f32(position);
        let record = StaticEntityRecord { handle, position, bounds: DEFAULT_STATIC_BOUNDS, net_version: 1 };
        if self.static_handles.insert(handle.id, record).is_some() {
            bail!("static entity allocator produced duplicate id {}", handle.id.0);
        }
        self.spawned = self.spawned.saturating_add(1);
        Ok(handle)
    }

    /// The static entity's `metaBoundBox`, relative to its position.
    pub fn set_static_bounds(&mut self, id: EntityId, bounds: [f32; 4]) {
        let Some(record) = self.static_handles.get_mut(&id) else { return; };
        if bounds.iter().any(|edge| !edge.is_finite()) { return; }
        record.bounds = bounds;
        if is_wide(bounds) { self.wide_entities.insert(id); } else { self.wide_entities.remove(&id); }
    }

    pub fn activate_static_handle(&mut self, handle: EntityHandle) -> Result<()> {
        let record = self.static_handles.get(&handle.id)
            .with_context(|| format!("unknown reserved static entity {}", handle.id.0))?;
        if record.handle != handle { bail!("stale static entity handle {}", handle.id.0); }
        self.spatial.insert(handle.id, record.position, self.geometry);
        Ok(())
    }

    /// The next spawned/static entity takes `id` (see `reserve_server_entity_id`).
    pub fn use_reserved_entity_id(&mut self, id: crate::game::EntityId) { self.allocator.use_reserved(id); }
    pub fn clear_reserved_entity_id(&mut self) { self.allocator.clear_reserved(); }

    pub fn allocate_static_handle(&mut self, position: Vec2<f32>) -> Result<EntityHandle> {
        let handle = self.reserve_static_handle(position)?;
        if let Err(error) = self.activate_static_handle(handle) {
            self.release_static_handle(handle);
            return Err(error);
        }
        Ok(handle)
    }

    pub fn release_static_handle(&mut self, handle: EntityHandle) -> bool {
        if self.static_handles.get(&handle.id).map(|record| record.handle) != Some(handle) {
            return false;
        }
        self.static_handles.remove(&handle.id);
        self.spatial.remove(handle.id);
        self.wide_entities.remove(&handle.id);
        for known in self.known_by_client.values_mut() {
            known.remove(&handle.id);
        }
        self.allocator.release(handle);
        self.despawned = self.despawned.saturating_add(1);
        true
    }

    pub fn update_static_handle(&mut self, handle: EntityHandle, position: Vec2<f32>) -> Result<()> {
        if !position.x.is_finite() || !position.y.is_finite() {
            bail!("static entity position contains non-finite coordinates");
        }
        let position = self.geometry.limit_f32(position);
        let record = self.static_handles.get_mut(&handle.id)
            .with_context(|| format!("unknown static entity {}", handle.id.0))?;
        if record.handle != handle {
            bail!("stale static entity handle {}", handle.id.0);
        }
        record.position = position;
        record.net_version = record.net_version.saturating_add(1).max(2);
        self.spatial.update(handle.id, position, self.geometry);
        Ok(())
    }

    /// A static (Object/Container) entity's network state changed without a
    /// position change. Bumping the version is what puts it into the next
    /// interest refresh `updates`, i.e. what makes clients that already know
    /// the entity receive the delta.
    pub fn touch_static(&mut self, id: EntityId) -> bool {
        match self.static_handles.get_mut(&id) {
            Some(record) => {
                record.net_version = record.net_version.saturating_add(1).max(2);
                true
            }
            None => false,
        }
    }

    pub fn contains_static(&self, id: EntityId) -> bool {
        self.static_handles.contains_key(&id)
    }

    /// Connections that currently have this server-master entity in their
    /// interest baseline. Destruction must only be sent to these clients; a
    /// client that never received EntityCreate must not receive EntityDestroy.
    pub fn clients_knowing(&self, id: EntityId) -> Vec<u64> {
        self.known_by_client
            .iter()
            .filter_map(|(connection_id, known)| known.contains_key(&id).then_some(*connection_id))
            .collect()
    }
    pub fn entity_mut(&mut self, id: EntityId) -> Option<&mut ServerEntity> { self.entities.get_mut(&id) }
    pub fn contains(&self, id: EntityId) -> bool { self.entities.contains_key(&id) }

    pub fn apply_damage(&mut self, id: EntityId, amount: f32) -> Result<EntityDamageResult> {
        if !amount.is_finite() || amount < 0.0 {
            bail!("server entity damage must be finite and non-negative");
        }
        let entity = self
            .entities
            .get_mut(&id)
            .ok_or_else(|| anyhow::anyhow!("unknown server entity {}", id.0))?;
        let previous_health = entity.vitals.health;
        let died = if entity.status.stats.is_resource("health") {
            let invulnerable = entity.status.stats.stat_positive("invulnerable");
            entity.vitals.invulnerable = invulnerable;
            if invulnerable || amount == 0.0 || entity.status.stats.resource("health") <= 0.0 {
                false
            } else {
                let was_alive = entity.status.stats.resource("health") > 0.0;
                entity.status.stats.modify_resource("health", -amount)?;
                sync_vitals_from_status(entity)?;
                was_alive && !entity.vitals.alive()
            }
        } else {
            entity.vitals.apply_damage(amount)?
        };
        let health_lost = (previous_health - entity.vitals.health).max(0.0);
        if health_lost > 0.0 || died {
            entity.mark_dirty();
        }
        Ok(EntityDamageResult {
            entity_id: id.0,
            position: entity.transform.position,
            previous_health,
            health: entity.vitals.health,
            maximum_health: entity.vitals.maximum_health,
            health_lost,
            died,
        })
    }

    /// Run `f` on one server entity detached from the map, with mutable
    /// access to all other server entities (gameplay Lua messaging).
    pub fn with_detached_entity<R>(
        &mut self,
        id: EntityId,
        f: impl FnOnce(&mut ServerEntity, &mut BTreeMap<EntityId, ServerEntity>) -> R,
    ) -> Option<R> {
        let mut entity = self.entities.remove(&id)?;
        let result = f(&mut entity, &mut self.entities);
        self.entities.insert(id, entity);
        Some(result)
    }

    /// The server entity map, for lending to gameplay Lua messaging while no
    /// entity of it is executing.
    pub fn entity_map_mut(&mut self) -> &mut BTreeMap<EntityId, ServerEntity> {
        &mut self.entities
    }

    /// Server entity id carrying `unique_id`, if loaded.
    pub fn entity_by_unique_id(&self, unique_id: &str) -> Option<EntityId> {
        self.entities.values()
            .find(|entity| entity.unique_id.as_deref() == Some(unique_id))
            .map(|entity| entity.handle.id)
    }

    pub fn tick<G: EntityWorldGrid>(
        &mut self,
        grid: &mut G,
        step: WorldStep,
        dt: f32,
        mut gameplay_lua: Option<&mut WorldGameplayLuaRuntime>,
        world_snapshot: std::sync::Arc<GameplayWorldSnapshot>,
    ) -> Result<EntityTickReport> {
        if !dt.is_finite() || dt <= 0.0 {
            bail!("entity tick delta must be finite and positive");
        }
        let geometry = grid.geometry();
        let mut report = EntityTickReport::default();
        let prepare_started = std::time::Instant::now();
        let mut ids = self.entities.keys().copied().collect::<Vec<_>>();
        if let Some(cursor) = self.tick_cursor {
            let start = ids.partition_point(|id| *id <= cursor);
            let length = ids.len();
            if length > 0 { ids.rotate_left(start % length); }
        }
        report.considered = ids.len();
        let observer_targets = self
            .interests
            .values()
            .filter_map(|interest| self.interest_player_position(interest).map(|(id, position)| (EntityId(id), position)))
            .collect::<Vec<_>>();
        let active_clusters = self.active_entity_clusters(geometry);

        // WorldServer::addEntity runs Entity::init at once, so every entity
        // a script can reach has run init before any entity updates (an
        // entity re-created from its sector store, or spawned last step,
        // may be queried and called by an entity earlier in this pass).
        if let Some(lua) = gameplay_lua.as_deref_mut() {
            for id in &ids {
                let pending = self.entities.get(id).is_some_and(|entity| !entity.script_failed
                    && entity.script.as_ref().is_some_and(|script| script.scripted()))
                    && !lua.entity_initialized(id.0);
                if !pending { continue; }
                let mut entity = self.entities.remove(id)
                    .ok_or_else(|| anyhow::anyhow!("server entity {} disappeared before Lua init", id.0))?;
                let init_started = std::time::Instant::now();
                let result = lua.init_entity(&mut entity, world_snapshot.clone(), grid.gameplay_tile_view(), Some(&mut self.entities));
                self.entities.insert(*id, entity);
                report.timings.init += init_started.elapsed().as_nanos() as u64;
                result?;
            }
        }

        report.timings.prepare = (prepare_started.elapsed().as_nanos() as u64).saturating_sub(report.timings.init);
        for id in ids {
            let Some(snapshot) = self.entities.get(&id) else { continue; };
            let activity = self.activity_for(snapshot, geometry, &active_clusters);
            match activity {
                EntityActivity::Active => report.active += 1,
                EntityActivity::Background => report.background += 1,
                EntityActivity::Dormant => report.dormant += 1,
            }
            let due = match activity {
                EntityActivity::Active => true,
                EntityActivity::Background => {
                    let interval = snapshot
                        .background_tick_interval
                        .max(self.engine.dormant_tick_interval_steps);
                    step.0.saturating_sub(snapshot.last_tick_step.0) >= u64::from(interval)
                }
                EntityActivity::Dormant => false,
            };
            let elapsed_steps = if activity == EntityActivity::Background { step.0.saturating_sub(snapshot.last_tick_step.0).max(1) } else { 1 };
            let status_dt = dt * elapsed_steps.min(u64::from(u32::MAX)) as f32;
            let activity_changed = snapshot.activity != activity;
            let has_script = snapshot.script.as_ref().is_some_and(|script| script.scripted());
            if activity_changed {
                if let Some(entity) = self.entities.get_mut(&id) {
                    entity.activity = activity;
                    entity.mark_dirty();
                }
                report.events.push(EntityWorldEvent::ActivityChanged { entity_id: id.0, activity });
            }
            if !due {
                // WorldServer::addEntity runs Entity::init at once, wherever
                // the entity is; only `update` waits for activity.
                if has_script {
                    if let Some(lua) = gameplay_lua.as_deref_mut() {
                        if !lua.entity_initialized(id.0) {
                            let init_started = std::time::Instant::now();
                            let mut entity = self.entities.remove(&id)
                                .ok_or_else(|| anyhow::anyhow!("server entity {} disappeared before Lua init", id.0))?;
                            let result = lua.init_entity(
                                &mut entity,
                                world_snapshot.clone(),
                                grid.gameplay_tile_view(),
                                Some(&mut self.entities),
                            );
                            self.entities.insert(id, entity);
                            report.timings.init += init_started.elapsed().as_nanos() as u64;
                            result?;
                        }
                    }
                }
                continue;
            }
            if report.ticked >= self.engine.maximum_entity_ticks_per_step {
                report.deferred += 1;
                self.deferred_ticks = self.deferred_ticks.saturating_add(1);
                continue;
            }

            let entity_started = std::time::Instant::now();
            let mut mark = entity_started;
            // Vanilla Monster::update: a knocked-out monster only runs its
            // knockout timer; otherwise the script updates and shouldDie()
            // decides the knockout.
            let knocked_out = self.entities.get(&id)
                .and_then(|entity| entity.creature.as_ref())
                .is_some_and(|creature| creature.combat.knocked_out);
            // Vehicle::update (master): animator and MovementController before
            // the script.
            if let Some(vehicle) = self.entities.get_mut(&id).and_then(|entity| entity.vehicle.as_mut()) {
                vehicle.mc.init(geometry);
                vehicle.mc.ignore_physics_entity = Some(id.0);
                let mut world = GridPhysics(&mut *grid);
                PHYSICS_SCRATCH.with(|scratch| vehicle.tick_master(&mut world, &mut scratch.borrow_mut(), dt))?;
                let entity = self.entities.get_mut(&id).expect("vehicle entity present");
                let mc = &entity.vehicle.as_ref().expect("vehicle state present").mc;
                entity.transform.position = Vec2::new(mc.position[0], mc.position[1]);
                entity.transform.velocity = Vec2::new(mc.velocity[0], mc.velocity[1]);
            }
            if let Some(lua) = gameplay_lua.as_deref_mut() {
                if has_script && !knocked_out {
                    // Detach the entity while its script runs so message
                    // handlers can nest into the other server entities.
                    let mut entity = self.entities.remove(&id)
                        .ok_or_else(|| anyhow::anyhow!("server entity {} disappeared before Lua update", id.0))?;
                    let result = lua.tick_entity(
                        &mut entity,
                        world_snapshot.clone(),
                        step.0,
                        dt,
                        grid.gameplay_tile_view(),
                        Some(&mut self.entities),
                    );
                    self.entities.insert(id, entity);
                    result?;
                }
            }
            report.timings.lua += lap(&mut mark);
            // Stagehand::update runs only its script; shouldDestroy is m_dead.
            if let Some(entity) = self.entities.get_mut(&id).filter(|entity| entity.class == ServerEntityClass::Stagehand) {
                entity.last_tick_step = step;
                self.spatial.update(id, entity.transform.position, geometry);
                let dead = entity.stagehand.as_ref().is_some_and(|stagehand| stagehand.dead);
                if dead && !entity.death_event_emitted {
                    entity.death_event_emitted = true;
                    report.events.push(EntityWorldEvent::Died { entity_id: id.0 });
                }
                report.hot.push(("stagehand", entity.archetype.clone(), lap(&mut mark)));
                self.tick_cursor = Some(id);
                report.ticked += 1;
                self.ticks = self.ticks.saturating_add(1);
                continue;
            }
            // Vehicle::update after the script; shouldDestroy is vehicle.destroy().
            if let Some(entity) = self.entities.get_mut(&id).filter(|entity| entity.class == ServerEntityClass::Vehicle) {
                entity.last_tick_step = step;
                if let Some(vehicle) = entity.vehicle.as_mut() {
                    vehicle.end_tick(dt);
                    // Entities updated after this one see where it moved.
                    let collisions = if vehicle.should_destroy { Vec::new() } else { vehicle.moving_collisions() };
                    crate::entity::physics::moving_collisions::publish_entity(id.0, collisions);
                    let (p, v) = (vehicle.mc.position, vehicle.mc.velocity);
                    entity.transform.position = Vec2::new(p[0], p[1]);
                    entity.transform.velocity = Vec2::new(v[0], v[1]);
                }
                self.spatial.update(id, entity.transform.position, geometry);
                let destroy = entity.vehicle.as_ref().is_some_and(|vehicle| vehicle.should_destroy);
                if destroy && !entity.death_event_emitted {
                    entity.death_event_emitted = true;
                    report.events.push(EntityWorldEvent::Died { entity_id: id.0 });
                }
                report.hot.push(("vehicle", entity.archetype.clone(), lap(&mut mark)));
                self.tick_cursor = Some(id);
                report.ticked += 1;
                self.ticks = self.ticks.saturating_add(1);
                continue;
            }
            // WorldServer::update asks Npc::shouldDestroy after the whole
            // Npc::update (status tick included); Monster::update checks
            // shouldDie before tickMaster.
            let is_npc = self.entities.get(&id)
                .and_then(|entity| entity.creature.as_ref())
                .is_some_and(|creature| creature.npc.is_some());
            if knocked_out {
                if let Some(creature) = self.entities.get_mut(&id).and_then(|entity| entity.creature.as_mut()) {
                    creature.combat.knockout_timer -= dt;
                }
            } else if !is_npc && self.entities.get(&id).is_some_and(|entity| entity.creature.is_some()) {
                self.evaluate_should_die(id, gameplay_lua.as_deref_mut(), &world_snapshot, grid, has_script)?;
            }

            report.timings.should_die += lap(&mut mark);
            // Refresh after Lua init/update: script callbacks may have changed
            // transform, status or persistence before authoritative physics.
            let snapshot = self.entities.get(&id)
                .ok_or_else(|| anyhow::anyhow!("server entity {} disappeared after Lua update", id.0))?;
            let scripted = snapshot.script.as_ref().is_some_and(|script| script.scripted());
            let native_behavior = scripted && gameplay_lua.as_ref().is_some_and(|lua| lua.entity_uses_native_behavior(id.0));
            let native_ai = !scripted || native_behavior;
            let target = if native_ai {
                select_target(grid, geometry, snapshot, &observer_targets, &mut report)?
            } else {
                None
            };
            let path_action = if !native_ai {
                None
            } else if let Some(target) = target {
                if step.0 >= snapshot.brain.next_path_step.0 {
                    let start = TilePos::new(
                        geometry.xwrap_f32(snapshot.transform.position.x).floor() as i32,
                        snapshot.transform.position.y.floor() as i32,
                    );
                    let goal = TilePos::new(
                        geometry.xwrap_f32(target.position.x).floor() as i32,
                        target.position.y.floor() as i32,
                    );
                    report.path_searches += 1;
                    find_platform_path(grid, geometry, start, goal, PlatformPathConfig::default())?
                        .map(|path| path.first_action)
                } else {
                    snapshot.brain.cached_path_action
                }
            } else {
                None
            };
            let deterministic_coin = deterministic_bit(snapshot.seed, step.0, 0x57414e44);
            let intent = if !native_ai {
                super::ai::AiIntent::default()
            } else {
                let entity = self.entities.get_mut(&id)
                    .ok_or_else(|| anyhow::anyhow!("server entity {} disappeared during AI decision", id.0))?;
                if step.0 >= entity.brain.next_path_step.0 {
                    entity.brain.cached_path_action = path_action;
                    entity.brain.next_path_step = WorldStep(step.0.saturating_add(entity.brain.profile.path_refresh_steps));
                }
                let cached_action = entity.brain.cached_path_action;
                let position = entity.transform.position;
                entity.brain.decide(step, position, target, cached_action, deterministic_coin)
            };

            let before = self.entities.get(&id)
                .ok_or_else(|| anyhow::anyhow!("server entity {} disappeared before movement", id.0))?
                .transform;
            {
                let entity = self.entities.get_mut(&id)
                    .ok_or_else(|| anyhow::anyhow!("server entity {} disappeared during movement", id.0))?;
                let liquid_percentage = grid.liquid_percentage(entity.transform.position, entity.movement.collision_bounds)?;
                entity.last_liquid_percentage = liquid_percentage;
                if native_ai {
                    apply_intent(entity, intent, dt, liquid_percentage)?;
                }
                let landing_impact = integrate_entity(grid, geometry, entity, dt, liquid_percentage, &world_snapshot)?;
                if let Some(impact_velocity) = landing_impact {
                    report.events.push(EntityWorldEvent::Landed { entity_id: id.0, impact_velocity });
                }
                entity.last_tick_step = step;
                if entity.transform != before {
                    entity.mark_dirty();
                }
            }
            let after = self.entities.get(&id)
                .ok_or_else(|| anyhow::anyhow!("server entity {} disappeared after movement", id.0))?
                .transform;
            self.spatial.update(id, after.position, geometry);
            report.timings.ai_physics += lap(&mut mark);
            if let Some(entity) = self.entities.get_mut(&id) {
                if entity.creature.as_ref().is_some_and(|c| c.npc.is_some()) {
                    super::npc::tick_entity(entity, &world_snapshot, dt, step.0);
                    // Npc::tickShared: ToolUser tick (server ActiveItems).
                    if let Some(lua) = gameplay_lua.as_deref_mut() {
                        if let Err(error) = lua.tick_npc_tools(entity, world_snapshot.clone(), step.0, dt, grid.gameplay_tile_view()) {
                            tracing::warn!(entity_id = id.0, %error, "NPC tool tick failed");
                        }
                    }
                }
            }
            report.timings.npc_tools += lap(&mut mark);
            if after != before {
                report.events.push(EntityWorldEvent::Moved { entity_id: id.0, position: after.position, velocity: after.velocity });
            }
            {
                let entity = self.entities.get_mut(&id)
                    .ok_or_else(|| anyhow::anyhow!("server entity {} disappeared during status tick", id.0))?;
                if let Some(creature)=entity.creature.as_mut() {
                    creature.animator.set_flipped((entity.transform.facing < 0) != creature.reversed);
                    creature.animator.tick(status_dt)?;
                    for (_, animator) in creature.effect_animators.values_mut() { animator.tick(status_dt)?; }
                }
                let previous_vitals = entity.vitals;
                let expired_effects = if let Some(lua) = gameplay_lua.as_deref_mut() {
                    // StatusController environment phase (wrapTick timer).
                    let sample = if entity.status.environment_timer_wrap_tick(dt) {
                        Some(sample_status_environment(grid, entity, &world_snapshot)?)
                    } else {
                        None
                    };
                    lua.tick_status(entity, world_snapshot.clone(), step.0, status_dt, grid.gameplay_tile_view(), sample.as_ref())?
                } else {
                    if !entity.status.primary_script_sources.is_empty() || entity.status.unique_effects().any(|effect| !effect.definition.scripts.is_empty()) {
                        entity.script_failed = true;
                    }
                    entity.status.tick_stats(status_dt)?;
                    let retired = entity.status.finish_effect_tick(status_dt)?;
                    for name in &retired {
                        if let Some(effect) = entity.status.take_retiring_unique_effect(name) { entity.status.cleanup_unique_effect_modifier_groups(&effect)?; }
                    }
                    retired
                };
                sync_vitals_from_status(entity)?;
                if entity.vitals != previous_vitals || !expired_effects.is_empty() {
                    entity.mark_dirty();
                }
                for effect in expired_effects {
                    report.events.push(EntityWorldEvent::StatusEffectExpired { entity_id: id.0, effect });
                }
            }
            report.timings.status += lap(&mut mark);
            if is_npc && !knocked_out {
                self.evaluate_should_die(id, gameplay_lua.as_deref_mut(), &world_snapshot, grid, has_script)?;
                report.timings.should_die += lap(&mut mark);
            }
            // 0.36 native runtime is deliberately peaceful. Hostile attack
            // requests remain a 0.37 combat-provider concern.
            let _ = intent.attack;
            let emit_death = {
                let entity = self.entities.get_mut(&id)
                    .ok_or_else(|| anyhow::anyhow!("server entity {} disappeared before vitality check", id.0))?;
                let creature_destroy = entity.creature.as_ref()
                    .map(|creature| creature.combat.knocked_out && creature.combat.knockout_timer <= 0.0);
                if let Some(destroy) = creature_destroy {
                    // Monster::shouldDestroy: knocked out and timer elapsed.
                    if destroy && !entity.death_event_emitted {
                        entity.death_event_emitted = true;
                        true
                    } else {
                        false
                    }
                } else if entity.vitals.alive() && !entity.script_failed {
                    entity.death_event_emitted = false;
                    false
                } else if entity.death_event_emitted {
                    false
                } else {
                    entity.death_event_emitted = true;
                    true
                }
            };
            if emit_death {
                report.events.push(EntityWorldEvent::Died { entity_id: id.0 });
            }
            if let Some(entity) = self.entities.get(&id) {
                report.hot.push((entity.entity_type().name(), entity.archetype.clone(),
                    entity_started.elapsed().as_nanos().min(u64::MAX as u128) as u64));
            }
            self.tick_cursor = Some(id);
            report.ticked += 1;
            self.ticks = self.ticks.saturating_add(1);
        }
        Ok(report)
    }

    pub fn interest_delta(&mut self, connection_id: u64) -> Result<EntityInterestDelta> {
        let interest = self
            .interests
            .get(&connection_id)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("connection {connection_id} has no entity interest"))?;
        let visible = self.visible_entity_ids(interest);
        let known = self.known_by_client.entry(connection_id).or_default();
        let mut delta = EntityInterestDelta::default();
        for id in &visible {
            let (handle, net_version) = if let Some(entity) = self.entities.get(id) {
                (entity.handle, entity.net_version)
            } else if let Some(entity) = self.static_handles.get(id) {
                (entity.handle, entity.net_version)
            } else {
                continue;
            };
            match known.get(id).copied() {
                None => {
                    known.insert(*id, net_version);
                    delta.enters.push(handle);
                }
                Some(version) if version < net_version => {
                    known.insert(*id, net_version);
                    delta.updates.push(handle);
                }
                _ => {}
            }
        }
        let leaves = known
            .keys()
            .copied()
            .filter(|id| !visible.contains(id))
            .collect::<Vec<_>>();
        for id in leaves {
            known.remove(&id);
            delta.leaves.push(id);
        }
        Ok(delta)
    }

    /// WorldServer::queueUpdatePackets: EntityMap::entityQuery of every
    /// monitoring region, i.e. the entity's metaBoundBox touches it. A
    /// backdrop Object is dozens of tiles wide and stays while any part of
    /// it can be on screen, however far away its root tile is.
    fn visible_entity_ids(&self, interest: ClientEntityInterest) -> BTreeSet<EntityId> {
        let geometry = self.geometry;
        let regions = self.monitoring_regions(&interest);
        let regions = if interest.window.is_some() { regions } else {
            // No window yet: a square around the interest centre.
            let (c, r) = (interest.center, interest.radius);
            vec![[(c.x - r).floor() as i32, (c.y - r).floor() as i32, (c.x + r).ceil() as i32, (c.y + r).ceil() as i32]]
        };
        let mut visible = BTreeSet::new();
        for region in regions {
            let region = region.map(|edge| edge as f32);
            let near = self.spatial.query_rect([
                region[0] - WIDE_ENTITY_EXTENT, region[1] - WIDE_ENTITY_EXTENT,
                region[2] + WIDE_ENTITY_EXTENT, region[3] + WIDE_ENTITY_EXTENT,
            ], geometry);
            visible.extend(near.iter().chain(&self.wide_entities).copied()
                .filter(|id| self.entity_touches(*id, region)));
        }
        visible
    }

    fn entity_touches(&self, id: EntityId, region: [f32; 4]) -> bool {
        let Some((position, bounds)) = self.entity_position(id).zip(self.entity_meta_bounds(id)) else { return false; };
        let region_center = (region[0] + region[2]) * 0.5;
        let dx = self.geometry.diff_f32(position.x + (bounds[0] + bounds[2]) * 0.5, region_center).abs();
        dx <= (bounds[2] - bounds[0] + region[2] - region[0]) * 0.5
            && position.y + bounds[1] <= region[3]
            && position.y + bounds[3] >= region[1]
    }

    /// `Entity::metaBoundBox`, relative to the entity's position.
    fn entity_meta_bounds(&self, id: EntityId) -> Option<[f32; 4]> {
        self.entities.get(&id).map(server_entity_meta_bounds)
            .or_else(|| self.static_handles.get(&id).map(|record| record.bounds))
    }

    /// WorldClientState::monitoringRegions: the padded window, and a region
    /// of the same size centred on the Player, so that nothing near it is
    /// dropped while the camera pans or looks at another entity.
    pub fn monitoring_regions(&self, interest: &ClientEntityInterest) -> Vec<[i32; 4]> {
        // An unset window is RectI() padded by windowMonitoringBorder.
        let window = interest.window.unwrap_or([-32, -32, 32, 32]);
        let mut regions = Vec::with_capacity(2);
        if interest.window.is_some() { regions.push(window); }
        if let Some((_, player)) = self.interest_player_position(interest) {
            let (w, h) = (window[2] - window[0], window[3] - window[1]);
            let (cx, cy) = (player.x.round() as i32, player.y.round() as i32);
            regions.push([cx - w / 2, cy - h / 2, cx - w / 2 + w, cy - h / 2 + h]);
        }
        regions
    }

    pub(crate) fn entity_position(&self, id: EntityId) -> Option<Vec2<f32>> {
        self.entities.get(&id).map(|entity| entity.transform.position)
            .or_else(|| self.static_handles.get(&id).map(|entity| entity.position))
    }

    pub fn clear_dirty_flags(&mut self) {
        for entity in self.entities.values_mut() {
            entity.dirty = false;
        }
    }

    pub fn stats(&self) -> EntityRuntimeStats {
        let mut stats = EntityRuntimeStats {
            server_entities: self.entities.len().saturating_add(self.static_handles.len()),
            indexed_entities: self.spatial.len(),
            observers: self.interests.len(),
            spawned: self.spawned,
            despawned: self.despawned,
            ticks: self.ticks,
            deferred_ticks: self.deferred_ticks,
            ..EntityRuntimeStats::default()
        };
        for entity in self.entities.values() {
            match entity.activity {
                EntityActivity::Active => stats.active_entities += 1,
                EntityActivity::Background => stats.background_entities += 1,
                EntityActivity::Dormant => stats.dormant_entities += 1,
            }
        }
        stats
    }

    fn active_entity_clusters(&self, geometry: WorldGeometry) -> BTreeSet<(i32, i32)> {
        if self.engine.entity_culling == EntityCullingPolicy::PerEntity
            || self.interests.is_empty()
        {
            return BTreeSet::new();
        }

        let cluster_size = self.engine.entity_cluster_size_tiles;
        let cluster_radius = cluster_size * std::f32::consts::SQRT_2 * 0.5;
        let mut cluster_activation_radius: BTreeMap<(i32, i32), f32> = BTreeMap::new();
        for entity in self.entities.values() {
            let key = entity_cluster_key(entity.transform.position, geometry, cluster_size);
            let radius = entity
                .activation_radius
                .max(self.engine.active_entity_radius);
            cluster_activation_radius
                .entry(key)
                .and_modify(|current| *current = (*current).max(radius))
                .or_insert(radius);
        }

        cluster_activation_radius
            .into_iter()
            .filter_map(|(key, entity_radius)| {
                let center = entity_cluster_center(key, geometry, cluster_size);
                self.interests
                    .values()
                    .any(|interest| {
                        let radius = interest.radius.max(entity_radius) + cluster_radius;
                        wrapped_distance_squared(geometry, center, interest.center)
                            <= radius * radius
                    })
                    .then_some(key)
            })
            .collect()
    }

    /// The loaded area when engine.vanilla_loaded_area is on and the World
    /// tracks one.
    pub fn vanilla_loaded_area(&self) -> Option<&crate::world::loaded_area::LoadedAreaView> {
        self.loaded_area.as_ref().filter(|_| self.engine.vanilla_loaded_area)
    }

    pub fn set_loaded_area(&mut self, view: Option<crate::world::loaded_area::LoadedAreaView>) {
        self.loaded_area = view;
    }

    pub fn engine(&self) -> &EngineConfig { &self.engine }

    /// Whether any client's interest region is registered (a player is on
    /// this World).
    pub fn has_any_client_interest(&self) -> bool { !self.interests.is_empty() }

    /// Whether a position lies in the simulated region around any client
    /// (WorldServer only updates entities of loaded sectors).
    pub fn position_active(&self, position: Vec2<f32>, geometry: WorldGeometry) -> bool {
        if let Some(area) = self.vanilla_loaded_area() {
            return area.position_active([position.x, position.y]);
        }
        self.interests.values().any(|interest| {
            let radius = interest.radius.max(self.engine.active_entity_radius);
            wrapped_distance_squared(geometry, position, interest.center) <= radius * radius
        })
    }

    /// Monster::shouldDie / Npc::shouldDestroy;
    /// a positive verdict knocks the creature out.
    fn evaluate_should_die<G: EntityWorldGrid>(
        &mut self,
        id: EntityId,
        gameplay_lua: Option<&mut WorldGameplayLuaRuntime>,
        world_snapshot: &std::sync::Arc<GameplayWorldSnapshot>,
        grid: &mut G,
        has_script: bool,
    ) -> Result<()> {
        let mut entity = self.entities.remove(&id)
            .ok_or_else(|| anyhow::anyhow!("server entity {} disappeared before shouldDie", id.0))?;
        let scripted = match gameplay_lua {
            Some(lua) if has_script => lua.invoke_entity_checked(&mut entity, world_snapshot.clone(), "shouldDie", serde_json::json!([]), grid.gameplay_tile_view()),
            _ => Ok(None),
        };
        let should_die = scripted.map(|answer| should_die_verdict(answer, entity.status.stats.resource("health"), entity.script_failed));
        if matches!(should_die, Ok(true)) {
            super::creature::knockout(&mut entity);
        }
        self.entities.insert(id, entity);
        should_die.map(|_| ())
    }

    fn activity_for(
        &self,
        entity: &ServerEntity,
        geometry: WorldGeometry,
        active_clusters: &BTreeSet<(i32, i32)>,
    ) -> EntityActivity {
        if entity.awaiting_sector { return EntityActivity::Dormant; }
        // keepAlive entities keep their sector loaded (WorldStorage sector
        // TTL, WorldGenerator::entityKeepAlive), so they always update: the
        // story NPCs (`nuru`: keepAlive) walk on while the player is away.
        // Spawner monsters are keepAlive too, but Vanilla's Spawner removes
        // them when their spawn cell goes inactive; they keep the culling.
        if entity.keep_alive && matches!(entity.class, ServerEntityClass::Stagehand | ServerEntityClass::Npc) {
            return EntityActivity::Active;
        }
        if entity.class == ServerEntityClass::Npc {
            match self.engine.npc_ticking {
                NpcTickingPolicy::Disabled => return EntityActivity::Dormant,
                NpcTickingPolicy::Loaded | NpcTickingPolicy::All => {
                    return EntityActivity::Active;
                }
                NpcTickingPolicy::Visible => {}
            }
        }

        let active = if let Some(area) = self.vanilla_loaded_area() {
            area.position_active([entity.transform.position.x, entity.transform.position.y])
        } else if self.engine.entity_culling == EntityCullingPolicy::Clustered {
            active_clusters.contains(&entity_cluster_key(
                entity.transform.position,
                geometry,
                self.engine.entity_cluster_size_tiles,
            ))
        } else {
            self.interests.values().any(|interest| {
                let radius = interest
                    .radius
                    .max(entity.activation_radius)
                    .max(self.engine.active_entity_radius);
                wrapped_distance_squared(geometry, entity.transform.position, interest.center)
                    <= radius * radius
            })
        };
        if active {
            return EntityActivity::Active;
        }

        match self.engine.dormant_activity {
            DormantActivityPolicy::Full => EntityActivity::Active,
            DormantActivityPolicy::Coarse => EntityActivity::Background,
            DormantActivityPolicy::Freeze => EntityActivity::Dormant,
        }
    }

}

/// `invoke<bool>("shouldDie")`: LuaConverter<bool>
/// turns nil into false and any other non-boolean into true. Only an absent
/// function (or an errored script) falls through to
/// `!resourcePositive("health") || m_scriptComponent.error()`.
fn should_die_verdict(answer: Option<Option<serde_json::Value>>, health: f32, script_failed: bool) -> bool {
    match answer {
        Some(None) => false,
        Some(Some(serde_json::Value::Bool(value))) => value,
        Some(Some(_)) => true,
        None => health <= 0.0 || script_failed,
    }
}

fn sync_vitals_from_status(entity: &mut ServerEntity) -> Result<()> {
    if !entity.status.stats.is_resource("health") {
        return Ok(());
    }
    let maximum = entity.status.stats.resource_max("health")?
        .with_context(|| format!("entity {} health resource has no maximum", entity.handle.id.0))?;
    if !maximum.is_finite() || maximum <= 0.0 {
        bail!("entity {} health resource maximum must be finite and positive", entity.handle.id.0);
    }
    let health = entity.status.stats.resource("health").clamp(0.0, maximum);
    entity.vitals.maximum_health = maximum;
    entity.vitals.health = health;
    entity.vitals.invulnerable = entity.status.stats.stat_positive("invulnerable");
    entity.vitals.validate()
}

fn select_target<G: EntityWorldGrid>(
    grid: &mut G,
    geometry: WorldGeometry,
    entity: &ServerEntity,
    observers: &[(EntityId, Vec2<f32>)],
    report: &mut EntityTickReport,
) -> Result<Option<AiTarget>> {
    let mut best: Option<(f32, AiTarget)> = None;
    for (target_id, position) in observers {
        let dx = geometry.diff_f32(position.x, entity.transform.position.x);
        let dy = position.y - entity.transform.position.y;
        let distance_squared = dx * dx + dy * dy;
        if distance_squared > entity.brain.profile.sight_radius * entity.brain.profile.sight_radius {
            continue;
        }
        report.visibility_queries += 1;
        let visible = line_of_sight(
            grid,
            geometry,
            Vec2::new(entity.transform.position.x, entity.transform.position.y + entity.body.height * 0.6),
            Vec2::new(position.x, position.y + 0.8),
            entity.brain.profile.sight_radius,
        )?;
        let target = AiTarget {
            entity_id: *target_id,
            position: Vec2::new(entity.transform.position.x + dx, position.y),
            velocity: Vec2::new(0.0, 0.0),
            visible,
            hostile: matches!(
                entity.brain.kind,
                super::ai::BrainKind::HostileMonster
                    | super::ai::BrainKind::HostileNpc
                    | super::ai::BrainKind::PassiveCritter
            ),
        };
        if best.as_ref().map_or(true, |(best_distance, _)| distance_squared < *best_distance) {
            best = Some((distance_squared, target));
        }
    }
    Ok(best.map(|(_, target)| target))
}

/// Flux's native brain (entities without a Vanilla behaviour script) drives
/// the same ActorMovementController controls a script would.
fn apply_intent(
    entity: &mut ServerEntity,
    intent: super::ai::AiIntent,
    _dt: f32,
    _liquid_percentage: f32,
) -> Result<()> {
    let position = [entity.transform.position.x, entity.transform.position.y];
    let velocity = [entity.transform.velocity.x, entity.transform.velocity.y];
    let facing = entity.transform.facing;
    let amc = entity.movement_runtime.ensure_actor(&entity.movement, position, velocity, facing)?;
    if intent.move_direction != 0 {
        amc.controls.control_move(intent.move_direction.signum(), intent.run);
    }
    if intent.jump { amc.controls.control_jump(false); }
    if intent.drop { amc.controls.down = true; }
    Ok(())
}

/// `StatusController::tickMaster` environment phase: status effects of
/// overlapping StatusEffectEntities (Objects), world environment effects and
/// weather effects when exposed (`WorldServer::exposedToWeather`).
fn sample_status_environment<G: EntityWorldGrid>(
    grid: &mut G,
    entity: &ServerEntity,
    snapshot: &GameplayWorldSnapshot,
) -> Result<crate::entity::environment::StatusEnvironmentSample> {
    use crate::entity::physics::{line_collision, poly::{mul, normalized}, PolyF, DEFAULT_COLLISION_SET};
    let mut sample = crate::entity::environment::StatusEnvironmentSample::default();
    if entity.status.stats.stat_positive("statusImmunity") {
        // Vanilla: "entities" becomes empty, environment untouched, no weather.
        return Ok(sample);
    }
    let env = &snapshot.environment;
    let geometry = snapshot.geometry;
    let (body, position) = match entity.movement_runtime.actor.as_deref() {
        Some(actor) => (actor.collision_body(), actor.position()),
        None => {
            let p = [entity.transform.position.x, entity.transform.position.y];
            (PolyF::from_rect(&RectF::from_array(entity.movement_runtime.collision_bounds).translated(p)), p)
        }
    };
    if !body.is_null() {
        let body_bounds = body.bound_box();
        let center = body.center();
        for object in env.objects.values() {
            let Some(area) = object.status_area.as_ref() else { continue };
            let area_center = area.center();
            let shift = [geometry.nearest_to_f32(center[0], area_center[0]) - area_center[0], 0.0];
            let area = area.translated(shift);
            if area.bound_box().intersects(&body_bounds, true) && area.intersects(&body) {
                sample.entities.extend(object.status_effects.iter().cloned());
            }
        }
    }
    if entity.status.applies_environment_status_effects {
        sample.environment = Some(env.environment_status_effects.iter()
            .map(|name| crate::entity::status::PersistentStatusEffect::Unique(name.clone())).collect());
    }
    if entity.status.applies_weather_status_effects && !env.weather_status_effects.is_empty() {
        let underground = snapshot.underground_level >= position[1];
        let (x, y) = (position[0].floor() as i32, position[1].floor() as i32);
        let (liquid, _) = grid.liquid_level([x as f32, y as f32, x as f32 + 1.0, y as f32 + 1.0])?;
        if !underground && liquid == 0 {
            let distance = env.weather_ray_distance;
            let offset = mul(normalized([-env.weather_wind * env.weather_ray_wind_influence, distance]), distance);
            let end = [position[0] + offset[0], position[1] + offset[1]];
            let mut world = GridPhysics(grid);
            let blocked = PHYSICS_SCRATCH.with(|scratch| line_collision(position, end, DEFAULT_COLLISION_SET, &mut world, &mut scratch.borrow_mut()))?;
            if !blocked {
                sample.weather = env.weather_status_effects.iter()
                    .map(|name| crate::entity::status::EphemeralStatusEffect { effect: name.clone(), duration: None }).collect();
            }
        }
    }
    Ok(sample)
}

/// Vanilla `ActorMovementController::tickMaster` for one server-master
/// actor. Returns the impact speed when the actor just landed.
fn integrate_entity<G: EntityWorldGrid>(
    grid: &mut G,
    geometry: WorldGeometry,
    entity: &mut ServerEntity,
    dt: f32,
    _liquid_percentage: f32,
    world_snapshot: &GameplayWorldSnapshot,
) -> Result<Option<f32>> {
    let was_on_ground = entity.movement_runtime.on_ground;
    let impact_velocity = entity.transform.velocity.y;
    let position = [entity.transform.position.x, entity.transform.position.y];
    let velocity = [entity.transform.velocity.x, entity.transform.velocity.y];
    let facing = entity.transform.facing;
    let mirror_resting = entity.movement_runtime.resting;
    let path_moved = std::mem::take(&mut entity.movement_runtime.path_moved);
    let entity_id = entity.handle.id.0;
    let amc = entity.movement_runtime.ensure_actor(&entity.movement, position, velocity, facing)?;
    amc.mc.init(geometry);
    amc.mc.ignore_physics_entity = Some(entity_id);
    // AnchorableEntity::anchor for the current anchor state.
    let anchor = amc.anchor_state
        .and_then(|(anchorable, index)| world_snapshot.environment.lounge_anchor(anchorable, index))
        .map(|lounge| lounge.anchor);
    sync_into_controller(&mut amc.mc, mirror_resting, position, velocity);
    if facing != 0 { amc.facing_direction = facing; }
    let mut world = GridPhysics(grid);
    if let Some(path) = path_moved {
        // tickMaster returns before physics: the PathController moved the
        // actor, and its flags come from the path action.
        amc.tick_path_moved(&mut world, path)?;
    } else {
        PHYSICS_SCRATCH.with(|scratch| amc.tick_master(&mut world, &mut scratch.borrow_mut(), dt, anchor))?;
    }
    let (p, v) = (amc.position(), amc.mc.velocity);
    let new_facing = amc.facing();
    let liquid = amc.mc.liquid_percentage;
    entity.transform.position = Vec2::new(p[0], p[1]);
    entity.transform.velocity = Vec2::new(v[0], v[1]);
    if new_facing != 0 { entity.transform.facing = new_facing; }
    entity.last_liquid_percentage = liquid;
    entity.movement_runtime.publish();
    Ok((path_moved.is_none() && !was_on_ground && entity.movement_runtime.on_ground && impact_velocity < 0.0)
        .then_some(impact_velocity.abs()))
}

fn entity_cluster_key(
    position: Vec2<f32>,
    geometry: WorldGeometry,
    cluster_size: f32,
) -> (i32, i32) {
    let x = geometry.xwrap_f32(position.x);
    let y = geometry.yclamp_f32(position.y);
    (
        (x / cluster_size).floor() as i32,
        (y / cluster_size).floor() as i32,
    )
}

fn entity_cluster_center(
    key: (i32, i32),
    geometry: WorldGeometry,
    cluster_size: f32,
) -> Vec2<f32> {
    Vec2::new(
        geometry.xwrap_f32((key.0 as f32 + 0.5) * cluster_size),
        geometry.yclamp_f32((key.1 as f32 + 0.5) * cluster_size),
    )
}

fn wrapped_distance_squared(geometry: WorldGeometry, a: Vec2<f32>, b: Vec2<f32>) -> f32 {
    let dx = geometry.diff_f32(a.x, b.x);
    let dy = a.y - b.y;
    dx * dx + dy * dy
}

fn deterministic_bit(seed: u64, step: u64, tag: u64) -> bool {
    let mut value = seed ^ step.rotate_left(17) ^ tag;
    value ^= value >> 30;
    value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94d0_49bb_1331_11eb);
    (value ^ (value >> 31)) & 1 == 0
}

#[cfg(test)]
mod player_position_tests {
    use super::*;

    #[test]
    fn a_player_has_a_position_before_its_client_state_names_it() {
        let mut runtime = ServerEntityRuntime::default();
        let position = Vec2::new(10.0, 20.0);
        runtime.set_player_positions(BTreeMap::from([(-65536, position)]));
        assert_eq!(runtime.player_positions(), BTreeMap::from([(-65536, position)]));
        runtime.set_player_positions(BTreeMap::new());
        assert!(runtime.player_positions().is_empty());
    }
}

#[cfg(test)]
mod visibility_tests {
    use super::*;

    const WIDTH: u32 = 2000;

    fn sees(position: [f32; 2], bounds: [f32; 4], window: [i32; 4], player: Option<[f32; 2]>) -> bool {
        let mut runtime = ServerEntityRuntime::new(WorldGeometry::new(WIDTH, 2000)).unwrap();
        let handle = runtime.allocate_static_handle(Vec2::new(position[0], position[1])).unwrap();
        runtime.set_static_bounds(handle.id, bounds);
        if let Some(player) = player {
            runtime.set_player_positions(BTreeMap::from([(-65536, Vec2::new(player[0], player[1]))]));
        }
        let center = Vec2::new((window[0] + window[2]) as f32 * 0.5, (window[1] + window[3]) as f32 * 0.5);
        let interest = ClientEntityInterest {
            connection_id: 1, center, radius: 93.0, window: Some(window),
            player_entity_id: player.map(|_| EntityId(-65536)),
        };
        runtime.visible_entity_ids(interest).contains(&handle.id)
    }

    /// objects/protectorate: a backdrop Object, 80 tiles wide.
    const BACKDROP: [f32; 4] = [-10.0, -10.0, 70.0, 70.0];

    #[test]
    fn a_backdrop_stays_until_its_whole_box_has_left_the_window() {
        assert!(sees([78.0, 800.0], BACKDROP, [140, 770, 280, 860], None));
        assert!(sees([78.0, 800.0], BACKDROP, [147, 770, 287, 860], None));
        assert!(!sees([78.0, 800.0], BACKDROP, [150, 770, 290, 860], None));
        assert!(!sees([78.0, 800.0], BACKDROP, [140, 880, 280, 970], None));
        // The root tile alone would be far outside.
        assert!(!sees([78.0, 800.0], DEFAULT_STATIC_BOUNDS, [140, 770, 280, 860], None));
    }

    #[test]
    fn a_window_across_the_seam_sees_both_sides() {
        assert!(sees([1930.0, 800.0], BACKDROP, [-5, 770, 135, 860], None));
        assert!(sees([1995.0, 800.0], DEFAULT_STATIC_BOUNDS, [-20, 770, 120, 860], None));
        assert!(sees([5.0, 800.0], DEFAULT_STATIC_BOUNDS, [1900, 770, 2040, 860], None));
        assert!(!sees([1000.0, 800.0], DEFAULT_STATIC_BOUNDS, [-20, 770, 120, 860], None));
    }

    #[test]
    fn what_is_around_the_player_stays_while_the_camera_looks_away() {
        let window = [900, 770, 1040, 860];
        assert!(!sees([110.0, 800.0], DEFAULT_STATIC_BOUNDS, window, None));
        assert!(sees([110.0, 800.0], DEFAULT_STATIC_BOUNDS, window, Some([100.0, 800.0])));
    }
}
