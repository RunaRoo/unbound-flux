//! Persistent, stock-visible server-master ItemDrop runtime.

use crate::{
    assets::AssetDatabase,
    entity::{
        physics::{PhysicsScratch, PhysicsWorld},
        tick_drop_movement, EntityCreate, EntityType, MovementParameters, MovementRuntimeState,
    },
    game::{EntityId, WorldGeometry},
    item::{inventory::PlayerInventoryService, ItemDatabase, ItemStack},
    network::protocol::data_stream::{DataReader, DataWriter},
    root::ItemDescriptor,
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};

const POSITION_QUANTUM: f32 = 0.0125;
const VELOCITY_QUANTUM: f32 = 0.00625;
const MAX_LIVE_DROPS: usize = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ItemDropMode { Intangible, Available, Taken, Dead }

impl ItemDropMode {
    const fn wire_value(self) -> i64 {
        match self {
            Self::Intangible => 0,
            Self::Available => 1,
            Self::Taken => 2,
            Self::Dead => 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemDropState {
    pub id: u64,
    pub item: ItemDescriptor,
    pub position: [f32; 2],
    pub velocity: [f32; 2],
    pub mode: ItemDropMode,
    pub owning_entity: Option<i32>,
    /// Persistent recipient used to replay an interrupted inventory transfer.
    pub pickup_recipient: Option<String>,
    pub eternal: bool,
    pub age_seconds: f64,
    /// `EpochTimer::m_lastSeenEpochTime` shared by `m_dropAge` and
    /// `m_ageItemsTimer` (both are updated every tick).
    pub last_epoch_time: Option<f64>,
    /// `m_ageItemsTimer` elapsed time.
    pub age_items_elapsed: f64,
    pub intangible_remaining: f32,
    /// MovementController contact/rest state is a live NetElement concern, not
    /// ItemDrop disk persistence, matching Vanilla's diskStore boundary.
    #[serde(skip)]
    pub movement: MovementRuntimeState,
    pub revision: u64,
}

#[derive(Debug, Clone)]
struct LiveItemDrop {
    state: ItemDropState,
    item: ItemStack,
}

#[derive(Debug, Clone)]
pub struct ItemDropConfig {
    pub randomized_distance: f32,
    pub randomized_speed: f32,
    pub throw_speed: f32,
    pub throw_intangible_time: f32,
    pub velocity: f32,
    pub velocity_approach: f32,
    pub pickup_distance: f32,
    pub after_taken_life: f32,
    pub movement: MovementParameters,
    /// Vanilla `/default_movement.config` (MovementController defaults).
    pub physics_defaults: Arc<crate::entity::physics::MovementParameters>,
    /// `/itemdrop.config:movementSettings` as Vanilla MovementParameters.
    pub physics_settings: Arc<crate::entity::physics::MovementParameters>,
    /// `ageItemsEvery` (default 10).
    pub age_items_every: f64,
    pub combine_chance: f32,
    pub combine_radius: f32,
}

impl ItemDropConfig {
    pub fn compile(assets: &AssetDatabase) -> Result<Self> {
        let value = assets.read_json("/itemdrop.config").context("resolve /itemdrop.config")?;
        let default_movement = assets.read_json("/default_movement.config")
            .context("resolve /default_movement.config for ItemDrop MovementController")?;
        let movement = MovementParameters::merged(&default_movement, value.get("movementSettings"))
            .context("compile /itemdrop.config:movementSettings")?;
        Ok(Self {
            randomized_distance: number(value.get("randomizedDistance"), "randomizedDistance", 0.0)?,
            randomized_speed: number(value.get("randomizedSpeed"), "randomizedSpeed", 0.0)?,
            throw_speed: number(value.get("throwSpeed"), "throwSpeed", 0.0)?,
            throw_intangible_time: number(value.get("throwIntangibleTime"), "throwIntangibleTime", 0.0)?,
            velocity: number(value.get("velocity"), "velocity", 0.0)?,
            velocity_approach: number(value.get("velocityApproach"), "velocityApproach", 0.0)?,
            pickup_distance: number(value.get("pickupDistance"), "pickupDistance", 0.0)?,
            after_taken_life: number(value.get("afterTakenLife"), "afterTakenLife", 0.0)?,
            movement,
            physics_defaults: Arc::new(crate::entity::physics::MovementParameters::from_json(&default_movement)
                .context("parse /default_movement.config")?),
            physics_settings: Arc::new(crate::entity::physics::MovementParameters::from_json(
                value.get("movementSettings").unwrap_or(&JsonValue::Null))
                .context("parse /itemdrop.config:movementSettings")?),
            age_items_every: value.get("ageItemsEvery").and_then(JsonValue::as_f64).unwrap_or(10.0),
            combine_chance: number(value.get("combineChance"), "combineChance", 0.0)?.clamp(0.0, 1.0),
            combine_radius: number(value.get("combineRadius"), "combineRadius", 1.5)?.max(0.0),
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct ItemDropTickReport {
    pub changed: Vec<ItemDropState>,
    pub destroyed: Vec<u64>,
    pub merged: usize,
}

#[derive(Debug, Clone)]
pub struct ItemDropWireEntity {
    pub create: EntityCreate,
    pub current_delta: Vec<u8>,
}

/// Stock SpawnEntity ItemDrop payload. Only an unowned, fresh drop is admitted;
/// client movement/collision flags are decoded but rebuilt by Rust physics.
#[derive(Debug)]
pub struct ClientItemDrop {
    pub item: ItemDescriptor,
    pub position: [f32; 2],
    pub velocity: [f32; 2],
    pub intangible_time: f32,
}
impl ClientItemDrop {
    pub fn decode(store: &[u8], first_state: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(store);
        let item = ItemDescriptor::read(&mut reader)?;
        if item.is_empty() { bail!("client ItemDrop is empty"); }
        if reader.read_bool()? { bail!("client ItemDrop cannot be eternal"); }
        if reader.read_bool()? { let _ = reader.read_f64()?; }
        let age = reader.read_f64()?;
        let duration = reader.read_f32()?;
        let remaining = reader.read_f32()?;
        reader.finish()?;
        if !age.is_finite() || age < 0.0 || !duration.is_finite() || !remaining.is_finite()
            || !(0.0..=60.0).contains(&duration) || !(0.0..=duration).contains(&remaining) {
            bail!("invalid client ItemDrop timers");
        }
        let mut reader = DataReader::new(first_state);
        if !reader.read_bool()? { bail!("client ItemDrop requires a full first state"); }
        let mode = reader.read_vlq_i64()?;
        if !matches!(mode, 0 | 1) || reader.read_vlq_i64()? != 0 {
            bail!("client ItemDrop must be unowned and available/intangible");
        }
        let points = reader.read_vlq_u64()?;
        if points > 256 { bail!("client ItemDrop collision polygon exceeds limit"); }
        for _ in 0..points { finite(reader.read_f32()?)?; finite(reader.read_f32()?)?; }
        let mass = finite(reader.read_f32()?)?;
        if mass <= 0.0 { bail!("client ItemDrop mass must be positive"); }
        let position = [read_fixed(&mut reader, POSITION_QUANTUM)?, read_fixed(&mut reader, POSITION_QUANTUM)?];
        let velocity = [read_fixed(&mut reader, VELOCITY_QUANTUM)?, read_fixed(&mut reader, VELOCITY_QUANTUM)?];
        let _ = read_fixed(&mut reader, 0.01)?;
        for _ in 0..3 { let _ = reader.read_bool()?; }
        if reader.read_bool()? { finite(reader.read_f32()?)?; }
        for _ in 0..2 { let _ = reader.read_bool()?; }
        if reader.read_bool()? { let _ = reader.read_i32()?; let _ = reader.read_vlq_u64()?; }
        for _ in 0..2 { let _ = read_fixed(&mut reader, POSITION_QUANTUM)?; }
        let mirrored = ItemDescriptor::read(&mut reader)?;
        reader.finish()?;
        if mirrored.to_json() != item.to_json() { bail!("client ItemDrop descriptor disagrees with its store"); }
        Ok(Self { item, position, velocity, intangible_time: if mode == 0 { remaining } else { 0.0 } })
    }
}
fn finite(value: f32) -> Result<f32> {
    if !value.is_finite() { bail!("non-finite ItemDrop wire value"); } Ok(value)
}
fn read_fixed(reader: &mut DataReader<'_>, quantum: f32) -> Result<f32> {
    finite(reader.read_vlq_i64()? as f32 * quantum)
}

#[derive(Clone)]
pub struct ItemDropService {
    writeback: Arc<std::sync::OnceLock<Arc<crate::world::writeback::WriteBackStore>>>,
    items: Arc<ItemDatabase>,
    inventories: Arc<PlayerInventoryService>,
    config: Arc<ItemDropConfig>,
    path: Arc<PathBuf>,
    inner: Arc<Mutex<ItemDropInner>>,
}

#[derive(Default)]
struct ItemDropInner {
    next_id: u64,
    drops: BTreeMap<u64, LiveItemDrop>,
    dirty: bool,
}

impl ItemDropService {
    pub fn new(
        assets: &AssetDatabase,
        items: Arc<ItemDatabase>,
        inventories: Arc<PlayerInventoryService>,
        path: impl Into<PathBuf>,
    ) -> Result<Self> {
        Self::new_with_writeback(assets, items, inventories, path, None)
    }

    pub fn new_with_writeback(
        assets: &AssetDatabase,
        items: Arc<ItemDatabase>,
        inventories: Arc<PlayerInventoryService>,
        path: impl Into<PathBuf>,
        storage: Option<Arc<crate::world::writeback::WriteBackStore>>,
    ) -> Result<Self> {
        let service = Self {
            writeback: Arc::new(std::sync::OnceLock::new()),
            items,
            inventories,
            config: Arc::new(ItemDropConfig::compile(assets)?),
            path: Arc::new(path.into()),
            inner: Arc::new(Mutex::new(ItemDropInner {
                next_id: 1,
                drops: BTreeMap::new(),
                dirty: false,
            })),
        };
        if let Some(storage) = storage {
            service.writeback.set(storage).map_err(|_| anyhow::anyhow!("storage already configured"))?;
        }
        service.load()?;
        Ok(service)
    }

    pub fn config(&self) -> &ItemDropConfig { self.config.as_ref() }

    pub fn spawn(
        &self,
        descriptor: &ItemDescriptor,
        position: [f32; 2],
        velocity: [f32; 2],
        eternal: bool,
        intangible_time: f32,
    ) -> Result<ItemDropState> {
        if descriptor.is_empty() { bail!("cannot spawn an empty ItemDrop"); }
        validate_vec2(position, "ItemDrop position")?;
        validate_vec2(velocity, "ItemDrop velocity")?;
        if !intangible_time.is_finite() || intangible_time < 0.0 {
            bail!("ItemDrop intangible time must be finite and non-negative");
        }
        let item = self.items.create(descriptor)?;
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("ItemDrop registry poisoned"))?;
        if inner.drops.len() >= MAX_LIVE_DROPS {
            bail!("World ItemDrop limit {MAX_LIVE_DROPS} reached");
        }
        let id = inner.next_id.max(1);
        inner.next_id = id.checked_add(1).context("ItemDrop id space exhausted")?;
        let mode = if intangible_time > 0.0 { ItemDropMode::Intangible } else { ItemDropMode::Available };
        let mut movement = MovementRuntimeState::default();
        movement.mass = self.config.movement.mass;
        let state = ItemDropState {
            id,
            item: item.descriptor(),
            position,
            velocity,
            mode,
            owning_entity: None,
            pickup_recipient: None,
            eternal,
            age_seconds: 0.0,
            last_epoch_time: None,
            age_items_elapsed: 0.0,
            intangible_remaining: intangible_time,
            movement,
            revision: 1,
        };
        inner.drops.insert(id, LiveItemDrop { state: state.clone(), item });
        inner.dirty = true;
        Ok(state)
    }

    pub fn spawn_randomized(
        &self,
        descriptor: &ItemDescriptor,
        position: [f32; 2],
        eternal: bool,
    ) -> Result<ItemDropState> {
        let sequence = self.inner.lock()
            .map_err(|_| anyhow::anyhow!("ItemDrop registry poisoned"))?
            .next_id.max(1);
        let angle = unit_f32(splitmix64(sequence ^ descriptor_hash(descriptor))) * std::f32::consts::TAU;
        let offset = [
            angle.cos() * self.config.randomized_distance,
            angle.sin().abs() * self.config.randomized_distance,
        ];
        self.spawn(
            descriptor,
            [position[0] + offset[0] / 8.0, position[1] + offset[1] / 8.0],
            [offset[0] * self.config.randomized_speed, offset[1] * self.config.randomized_speed],
            eternal,
            0.0,
        )
    }

    pub fn throw_drop(
        &self,
        descriptor: &ItemDescriptor,
        position: [f32; 2],
        direction: [f32; 2],
        eternal: bool,
    ) -> Result<ItemDropState> {
        validate_vec2(direction, "ItemDrop throw direction")?;
        let length = (direction[0] * direction[0] + direction[1] * direction[1]).sqrt();
        let velocity = if length > 0.0 {
            [direction[0] / length * self.config.throw_speed, direction[1] / length * self.config.throw_speed]
        } else {
            [0.0, 0.0]
        };
        self.spawn(descriptor, position, velocity, eternal, self.config.throw_intangible_time)
    }

    pub fn list(&self) -> Vec<ItemDropState> {
        self.inner.lock()
            .map(|inner| inner.drops.values().map(|drop| drop.state.clone()).collect())
            .unwrap_or_default()
    }

    /// Positions and collision boxes of live drops, without cloning item
    /// state (used by gameplay Lua entity queries every tick).
    pub fn spatial(&self) -> Vec<(u64, [f32; 2], [f32; 4], Arc<str>)> {
        match self.inner.lock() {
            Ok(inner) => inner.drops.values()
                .filter(|drop| drop.state.mode != ItemDropMode::Dead)
                .map(|drop| (drop.state.id, drop.state.position, drop.state.movement.collision_bounds, drop.state.item.name.clone()))
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn get(&self, id: u64) -> Option<ItemDropState> {
        self.inner.lock().ok()?.drops.get(&id).map(|drop| drop.state.clone())
    }

    pub fn build_wire_entity(&self, id: u64, entity_id: EntityId) -> Result<ItemDropWireEntity> {
        let state = self.get(id).with_context(|| format!("unknown ItemDrop {id}"))?;
        let create = EntityCreate {
            entity_type: EntityType::ItemDrop,
            store_data: item_drop_store(&state)?,
            first_net_state: item_drop_full_state(&state)?,
            entity_id: entity_id.0,
        };
        Ok(ItemDropWireEntity {
            current_delta: item_drop_delta(&state)?,
            create,
        })
    }

    pub fn tick<O>(
        &self,
        dt: f32,
        epoch_time: Option<f64>,
        world: &mut dyn PhysicsWorld,
        mut owner_position: O,
    ) -> Result<ItemDropTickReport>
    where
        O: FnMut(i32) -> Option<[f32; 2]>,
    {
        let geometry = world.geometry();
        let mut scratch = PhysicsScratch::default();
        if !dt.is_finite() || dt < 0.0 { bail!("ItemDrop tick dt must be finite and non-negative"); }
        let mut report = ItemDropTickReport::default();
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("ItemDrop registry poisoned"))?;
        let mut changed_ids = BTreeSet::new();

        for drop in inner.drops.values_mut() {
            if drop.state.mode == ItemDropMode::Dead {
                report.destroyed.push(drop.state.id);
                continue;
            }
            let before = drop.state.clone();
            // EpochTimer::update: drops age by World time, also while the
            // World was unloaded; without a World clock, by the timestep.
            let elapsed = match (epoch_time, drop.state.last_epoch_time) {
                (Some(now), Some(last)) => (now - last).max(0.0),
                (Some(_), None) => 0.0,
                (None, _) => f64::from(dt),
            };
            drop.state.last_epoch_time = epoch_time;
            drop.state.age_seconds += elapsed;
            drop.state.age_items_elapsed += elapsed;
            // ItemDatabase::ageItem every `ageItemsEvery` (Intangible / Available).
            if matches!(drop.state.mode, ItemDropMode::Intangible | ItemDropMode::Available)
                && drop.state.age_items_elapsed > self.config.age_items_every
            {
                let aging = std::mem::take(&mut drop.state.age_items_elapsed);
                let mut slot = Some(drop.item.clone());
                match self.items.age_item(&mut slot, aging) {
                    Ok(true) => match slot {
                        Some(item) => { drop.state.item = item.descriptor(); drop.item = item; }
                        None => { drop.state.mode = ItemDropMode::Dead; report.destroyed.push(drop.state.id); continue; }
                    },
                    Ok(false) => {}
                    Err(error) => tracing::warn!(drop = drop.state.id, error = %format!("{error:#}"), "ItemDrop could not be aged"),
                }
            }
            let mut collision_enabled = true;
            let mut gravity_enabled = true;

            match drop.state.mode {
                ItemDropMode::Intangible => {
                    drop.state.intangible_remaining = (drop.state.intangible_remaining - dt).max(0.0);
                    if drop.state.intangible_remaining <= 0.0 {
                        drop.state.mode = ItemDropMode::Available;
                    }
                }
                ItemDropMode::Available => {
                    if !drop.state.eternal
                        && drop.state.age_seconds > f64::from(drop.item.time_to_live(&self.items)?)
                    {
                        drop.state.mode = ItemDropMode::Dead;
                        report.destroyed.push(drop.state.id);
                    }
                }
                ItemDropMode::Taken => {
                    collision_enabled = false;
                    gravity_enabled = false;
                    let Some(owner_id) = drop.state.owning_entity else {
                        drop.state.mode = ItemDropMode::Dead;
                        report.destroyed.push(drop.state.id);
                        continue;
                    };
                    let Some(owner) = owner_position(owner_id) else {
                        drop.state.mode = ItemDropMode::Dead;
                        report.destroyed.push(drop.state.id);
                        continue;
                    };
                    let diff = [
                        geometry.diff_f32(owner[0], drop.state.position[0]),
                        owner[1] - drop.state.position[1],
                    ];
                    let magnitude = (diff[0] * diff[0] + diff[1] * diff[1]).sqrt();
                    if magnitude < self.config.pickup_distance
                        || drop.state.age_seconds > f64::from(self.config.after_taken_life)
                    {
                        drop.state.mode = ItemDropMode::Dead;
                        report.destroyed.push(drop.state.id);
                    } else if magnitude > 0.0 {
                        let target = [
                            diff[0] / magnitude * self.config.velocity,
                            diff[1] / magnitude * self.config.velocity,
                        ];
                        let previous_velocity = drop.state.velocity;
                        approach_velocity(
                            &mut drop.state.velocity,
                            target,
                            self.config.velocity_approach / self.config.movement.mass * dt,
                        );
                        if drop.state.velocity != previous_velocity {
                            drop.state.movement.resting = false;
                        }
                    }
                }
                ItemDropMode::Dead => {}
            }

            if drop.state.mode != ItemDropMode::Dead {
                tick_drop_movement(
                    &self.config.physics_defaults,
                    &self.config.physics_settings,
                    &mut drop.state.movement,
                    &mut drop.state.position,
                    &mut drop.state.velocity,
                    dt,
                    world,
                    &mut scratch,
                    collision_enabled,
                    gravity_enabled,
                )?;
                let bounds = drop.state.movement.collision_bounds;
                // Vanilla: only Intangible / Available drops die at the World limit.
                if matches!(drop.state.mode, ItemDropMode::Intangible | ItemDropMode::Available)
                    && (drop.state.position[1] + bounds[1] <= 0.0
                        || drop.state.position[1] + bounds[3] >= geometry.height() as f32)
                {
                    drop.state.mode = ItemDropMode::Dead;
                    report.destroyed.push(drop.state.id);
                }
            }

            if wire_changed(&before, &drop.state) {
                drop.state.revision = drop.state.revision.wrapping_add(1);
                changed_ids.insert(drop.state.id);
            }
        }

        // Ages and epoch timers must survive a World unload.
        if !inner.drops.is_empty() { inner.dirty = true; }
        report.merged = combine_compatible(
            &mut inner,
            &self.config,
            geometry,
            &mut changed_ids,
            &mut report.destroyed,
        )?;
        report.destroyed.sort_unstable();
        report.destroyed.dedup();
        for id in &report.destroyed { inner.drops.remove(id); }
        report.changed = changed_ids.into_iter()
            .filter_map(|id| inner.drops.get(&id).map(|drop| drop.state.clone()))
            .collect();
        if dt > 0.0 && (!inner.drops.is_empty() || !report.destroyed.is_empty()) {
            inner.dirty = true;
        }
        Ok(report)
    }

    /// Vanilla `ItemDrop::take` / `takeBy` for `world.takeItemDrop`: only
    /// when `canTake()` (Available, no owner, non-empty). The drop turns
    /// Taken and flies to `taken_by` (or dies next tick without one).
    pub fn script_take(&self, id: u64, taken_by: Option<i32>) -> Result<Option<ItemDescriptor>> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("ItemDrop registry poisoned"))?;
        let Some(drop) = inner.drops.get_mut(&id) else { return Ok(None) };
        if drop.state.mode != ItemDropMode::Available || drop.state.owning_entity.is_some() || drop.item.is_empty() {
            return Ok(None);
        }
        drop.state.owning_entity = taken_by;
        drop.state.mode = ItemDropMode::Taken;
        drop.state.age_seconds = 0.0;
        drop.state.revision = drop.state.revision.wrapping_add(1);
        let item = drop.item.clone();
        inner.dirty = true;
        Ok(Some(item.descriptor()))
    }

    pub fn pickup(
        &self,
        id: u64,
        player_uuid: &str,
        owning_entity: i32,
    ) -> Result<(ItemDescriptor, ItemDropState)> {
        let transaction_id = self.pickup_transaction_id(id);
        let item = {
            let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("ItemDrop registry poisoned"))?;
            let drop = inner.drops.get_mut(&id).with_context(|| format!("unknown ItemDrop {id}"))?;
            if drop.state.mode != ItemDropMode::Available || drop.state.owning_entity.is_some() {
                bail!("ItemDrop {id} cannot be taken in mode {:?}", drop.state.mode);
            }
            drop.state.owning_entity = Some(owning_entity);
            drop.state.pickup_recipient = Some(player_uuid.to_owned());
            drop.state.mode = ItemDropMode::Taken;
            drop.state.age_seconds = 0.0;
            drop.state.revision = drop.state.revision.wrapping_add(1);
            let item = drop.item.clone();
            inner.dirty = true;
            item
        };

        // Publish the pending recipient before mutating the Player inventory.
        // If the process stops between these writes, load() replays the same
        // idempotent inventory transaction and then retires the taken drop.
        self.persist()?;
        let result = self.inventories.with_idempotent_transaction(
            player_uuid,
            &transaction_id,
            |inventory| {
                // WorldServer (RequestDrop) gives the item without looking at
                // the inventory: the client owns it and drops what is left.
                let _ = inventory.add_stack(item.clone())?;
                Ok(item.descriptor())
            },
        );
        match result {
            Ok(Some(descriptor)) => {
                let state = self.get(id).with_context(|| format!("ItemDrop {id} disappeared after pickup"))?;
                Ok((descriptor, state))
            }
            Ok(None) => {
                // A replayed request can observe the receipt after the first
                // transfer committed. Return the original descriptor without
                // inserting a second copy.
                let state = self.get(id).with_context(|| format!("ItemDrop {id} disappeared after pickup replay"))?;
                Ok((item.descriptor(), state))
            }
            Err(error) => {
                let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("ItemDrop registry poisoned"))?;
                if let Some(drop) = inner.drops.get_mut(&id) {
                    drop.state.owning_entity = None;
                    drop.state.pickup_recipient = None;
                    drop.state.mode = ItemDropMode::Available;
                    drop.state.revision = drop.state.revision.wrapping_add(1);
                    inner.dirty = true;
                }
                drop(inner);
                self.persist()?;
                Err(error)
            }
        }
    }

    pub fn remove(&self, id: u64) -> Result<Option<ItemDescriptor>> {
        let item = {
            let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("ItemDrop registry poisoned"))?;
            let item = inner.drops.remove(&id).map(|drop| drop.item.descriptor());
            if item.is_some() { inner.dirty = true; }
            item
        };
        Ok(item)
    }

    /// `ItemDrop::diskStore` of one drop.
    pub fn vanilla_disk_store(&self, id: u64) -> Result<JsonValue> {
        let state = self.get(id).with_context(|| format!("no ItemDrop {id}"))?;
        let mode = match state.mode {
            ItemDropMode::Intangible => "Intangible", ItemDropMode::Available => "Available",
            ItemDropMode::Taken => "Taken", ItemDropMode::Dead => "Dead",
        };
        Ok(serde_json::json!({
            "item": crate::world::vanilla_storage::item_store(self.items.assets(), &state.item)?,
            "position": state.position,
            "mode": mode,
            "eternal": state.eternal,
            "dropAge": {"lastEpochTime": state.last_epoch_time, "elapsedTime": state.age_seconds},
            "ageItemsTimer": {"lastEpochTime": state.last_epoch_time, "elapsedTime": state.age_items_elapsed},
        }))
    }

    /// `ItemDrop(diskStore)`. Taken and dead drops are not restored.
    pub fn restore_vanilla_disk_store(&self, store: &JsonValue) -> Result<Option<u64>> {
        let item = crate::world::vanilla_storage::item_from_store(store.get("item").unwrap_or(&JsonValue::Null))?;
        if item.is_empty() { return Ok(None); }
        let mode = store.get("mode").and_then(JsonValue::as_str).unwrap_or("Available");
        if matches!(mode, "Taken" | "Dead") { return Ok(None); }
        let position = store.get("position").and_then(JsonValue::as_array)
            .and_then(|a| Some([a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32]))
            .context("ItemDrop diskStore position")?;
        let eternal = store.get("eternal").and_then(JsonValue::as_bool).unwrap_or(false);
        let state = self.spawn(&item, position, [0.0, 0.0], eternal, 0.0)?;
        let timer = |key: &str, field: &str| store.get(key).and_then(|t| t.get(field)).and_then(JsonValue::as_f64);
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("ItemDrop registry poisoned"))?;
        if let Some(drop) = inner.drops.get_mut(&state.id) {
            drop.state.mode = ItemDropMode::Available;
            drop.state.age_seconds = timer("dropAge", "elapsedTime").unwrap_or(0.0);
            drop.state.age_items_elapsed = timer("ageItemsTimer", "elapsedTime").unwrap_or(0.0);
            drop.state.last_epoch_time = timer("dropAge", "lastEpochTime");
        }
        Ok(Some(state.id))
    }

    pub fn flush(&self) -> Result<()> {
        let dirty = self.inner.lock().map_err(|_| anyhow::anyhow!("ItemDrop registry poisoned"))?.dirty;
        if dirty { self.persist()?; }
        Ok(())
    }

    pub fn persist(&self) -> Result<()> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("ItemDrop registry poisoned"))?;
        let value = serde_json::json!({
            "formatVersion": 2,
            "nextId": inner.next_id,
            "drops": inner.drops.values().map(|drop| &drop.state).collect::<Vec<_>>()
        });
        crate::world::writeback::save_json(self.writeback.get().map(Arc::as_ref), self.path.as_ref(), serde_json::to_vec(&value)?)?;
        inner.dirty = false;
        Ok(())
    }

    fn load(&self) -> Result<()> {
        let Some(bytes) = crate::world::writeback::load_json(self.writeback.get().map(Arc::as_ref), self.path.as_ref())
            .with_context(|| format!("read ItemDrop store {}", self.path.display()))? else { return Ok(()); };
        let value: JsonValue = serde_json::from_slice(&bytes).with_context(|| format!("parse ItemDrop store {}", self.path.display()))?;
        let object = value.as_object().context("ItemDrop store must be an object")?;
        let next_id = object.get("nextId").and_then(JsonValue::as_u64).unwrap_or(1).max(1);
        let mut drops = BTreeMap::new();
        let mut store_changed = false;
        for (index, value) in object.get("drops").and_then(JsonValue::as_array).into_iter().flatten().enumerate() {
            let mut state = parse_state(value).with_context(|| format!("load ItemDrop store entry {index}"))?;
            state.movement.mass = self.config.movement.mass;
            if state.mode == ItemDropMode::Dead {
                store_changed = true;
                continue;
            }
            if state.mode == ItemDropMode::Taken {
                let reconciled = if let Some(recipient) = state.pickup_recipient.as_deref() {
                    let item = self.items.create(&state.item)?;
                    let transaction_id = self.pickup_transaction_id(state.id);
                    match self.inventories.with_idempotent_transaction(recipient, &transaction_id, |inventory| {
                        let _ = inventory.add_stack(item.clone())?;
                        Ok(())
                    }) {
                        Ok(_) => true,
                        Err(error) => {
                            tracing::warn!(
                                drop_id = state.id,
                                recipient,
                                error = %error,
                                "interrupted ItemDrop pickup could not be reconciled; restoring the drop as available"
                            );
                            false
                        }
                    }
                } else {
                    true
                };
                // The visual owner is not stable across a restart. A
                // reconciled taken entity is retired; a failed transfer is put
                // back on the floor rather than aborting World startup.
                store_changed = true;
                if reconciled { continue; }
                state.mode = ItemDropMode::Available;
            }
            state.owning_entity = None;
            state.pickup_recipient = None;
            // Vanilla ItemDrop(Json): diskStore saves position and epoch
            // timers, but not velocity or the temporary pickup exclusion
            // GameTimer. Keep legacy store fields readable while restoring
            // the same fresh MovementController / completed timer state.
            state.velocity = [0.0, 0.0];
            state.intangible_remaining = 0.0;
            let item = self.items.create(&state.item)?;
            if drops.insert(state.id, LiveItemDrop { state, item }).is_some() {
                bail!("duplicate ItemDrop id in persistent store");
            }
        }
        if drops.len() > MAX_LIVE_DROPS { bail!("persistent ItemDrop count exceeds {MAX_LIVE_DROPS}"); }
        let next_id = next_id
            .max(drops.keys().next_back().copied().unwrap_or(0).saturating_add(1))
            .max(1);
        *self.inner.lock().map_err(|_| anyhow::anyhow!("ItemDrop registry poisoned"))? =
            ItemDropInner { next_id, drops, dirty: store_changed };
        if store_changed { self.persist()?; }
        Ok(())
    }

    fn pickup_transaction_id(&self, id: u64) -> String {
        let path_hash = self.path.to_string_lossy().bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
        format!("itemdrop:{path_hash:016x}:{id}")
    }
}

/// Vanilla rolls `Random::randf() < combineChance` for every drop on every
/// tick. The roll is derived from the drop's age so it changes each tick
/// (a resting drop keeps its revision) while staying reproducible.
fn combine_roll(drop: &LiveItemDrop) -> f32 {
    unit_f32(splitmix64(drop.state.id ^ drop.state.revision ^ drop.state.age_seconds.to_bits()))
}

fn combine_compatible(
    inner: &mut ItemDropInner,
    config: &ItemDropConfig,
    geometry: WorldGeometry,
    changed: &mut BTreeSet<u64>,
    destroyed: &mut Vec<u64>,
) -> Result<usize> {
    if config.combine_chance <= 0.0 || config.combine_radius <= 0.0 { return Ok(0); }
    let ids = inner.drops.keys().copied().collect::<Vec<_>>();
    let radius2 = config.combine_radius * config.combine_radius;
    let mut merged = 0usize;
    let cells_x = ((geometry.width() as f32 / config.combine_radius).ceil() as i64).max(1);
    let cell = |position: [f32; 2]| (
        (geometry.xwrap_f32(position[0]) / config.combine_radius).floor() as i64,
        (position[1] / config.combine_radius).floor() as i64,
    );
    let mut cells = BTreeMap::<(i64, i64), Vec<u64>>::new();
    for id in &ids {
        let drop = &inner.drops[id];
        if drop.state.mode == ItemDropMode::Available {
            cells.entry(cell(drop.state.position)).or_default().push(*id);
        }
    }
    for left_id in ids.iter().copied() {
        if !inner.drops.contains_key(&left_id) { continue; }
        let chance = inner.drops.get(&left_id).map_or(1.0, combine_roll);
        if chance >= config.combine_chance { continue; }
        let Some(left) = inner.drops.get(&left_id) else { continue; };
        if left.state.mode != ItemDropMode::Available { continue; }
        let (cx, cy) = cell(left.state.position);
        let mut candidates = BTreeSet::new();
        // The final cyclic cell can be shorter than radius. Two cells in X
        // cover that seam; the precise wrapped distance check remains below.
        for dx in -2..=2 { for dy in -1..=1 {
            if let Some(ids) = cells.get(&((cx + dx).rem_euclid(cells_x), cy + dy)) {
                // Either drop of a pair may start the merge, as in Vanilla.
                candidates.extend(ids.iter().copied().filter(|id| *id != left_id));
            }
        }}
        for right_id in candidates {
            let Some(left) = inner.drops.get(&left_id) else { break; };
            let Some(right) = inner.drops.get(&right_id) else { continue; };
            if left.state.mode != ItemDropMode::Available || right.state.mode != ItemDropMode::Available { continue; }
            let dx = geometry.diff_f32(left.state.position[0], right.state.position[0]);
            let dy = left.state.position[1] - right.state.position[1];
            if dx * dx + dy * dy >= radius2 || left.item.could_stack(&right.item) != right.item.count() { continue; }

            let mut right = inner.drops.remove(&right_id).expect("drop checked above");
            let left = inner.drops.get_mut(&left_id).expect("drop checked above");
            if !left.item.stack_with(&mut right.item) || !right.item.is_empty() {
                bail!("ItemDrop merge invariant failed for {left_id} and {right_id}");
            }
            left.state.item = left.item.descriptor();
            left.state.age_seconds = left.state.age_seconds.min(right.state.age_seconds);
            left.state.position = [
                geometry.xwrap_f32(
                    left.state.position[0]
                        + geometry.diff_f32(right.state.position[0], left.state.position[0]) * 0.5,
                ),
                (left.state.position[1] + right.state.position[1]) * 0.5,
            ];
            left.state.velocity = [
                (left.state.velocity[0] + right.state.velocity[0]) * 0.5,
                (left.state.velocity[1] + right.state.velocity[1]) * 0.5,
            ];
            left.state.movement.resting = false;
            left.state.movement.on_ground = false;
            left.state.revision = left.state.revision.wrapping_add(1);
            changed.insert(left_id);
            destroyed.push(right_id);
            merged += 1;
            break;
        }
    }
    Ok(merged)
}

fn item_drop_store(state: &ItemDropState) -> Result<Vec<u8>> {
    let mut writer = DataWriter::new();
    state.item.write(&mut writer)?;
    writer.write_bool(state.eternal);
    writer.write_bool(false); // EpochTimer.lastSeenEpochTime = Nothing.
    writer.write_f64(state.age_seconds);
    writer.write_f32(state.intangible_remaining);
    writer.write_f32(state.intangible_remaining);
    Ok(writer.into_inner())
}

fn item_drop_full_state(state: &ItemDropState) -> Result<Vec<u8>> {
    let mut writer = DataWriter::new();
    writer.write_bool(true);
    writer.write_vlq_i64(state.mode.wire_value());
    writer.write_vlq_i64(i64::from(state.owning_entity.unwrap_or(0)));
    write_movement_full(&mut writer, state)?;
    state.item.write(&mut writer)?;
    Ok(writer.into_inner())
}

pub fn item_drop_delta(state: &ItemDropState) -> Result<Vec<u8>> {
    let mut writer = DataWriter::new();
    writer.write_bool(false);
    write_group_index(&mut writer, 0);
    writer.write_vlq_i64(state.mode.wire_value());
    write_group_index(&mut writer, 1);
    writer.write_vlq_i64(i64::from(state.owning_entity.unwrap_or(0)));
    write_group_index(&mut writer, 2);
    write_group_index(&mut writer, 2);
    write_fixed(&mut writer, state.position[0], POSITION_QUANTUM)?;
    write_group_index(&mut writer, 3);
    write_fixed(&mut writer, state.position[1], POSITION_QUANTUM)?;
    write_group_index(&mut writer, 4);
    write_fixed(&mut writer, state.velocity[0], VELOCITY_QUANTUM)?;
    write_group_index(&mut writer, 5);
    write_fixed(&mut writer, state.velocity[1], VELOCITY_QUANTUM)?;
    write_group_index(&mut writer, 7);
    writer.write_bool(state.movement.colliding);
    write_group_index(&mut writer, 8);
    writer.write_bool(state.movement.collision_stuck);
    write_group_index(&mut writer, 9);
    writer.write_bool(state.movement.null_colliding);
    write_group_index(&mut writer, 11);
    writer.write_bool(state.movement.on_ground);
    write_group_index(&mut writer, 12);
    writer.write_bool(state.movement.zero_g);
    writer.write_vlq_u64(0); // MovementController terminator.
    write_group_index(&mut writer, 3);
    state.item.write(&mut writer)?;
    writer.write_vlq_u64(0); // ItemDrop top-level terminator.
    Ok(writer.into_inner())
}

fn write_movement_full(writer: &mut DataWriter, state: &ItemDropState) -> Result<()> {
    // ItemDrop falls back to a one-tile collision rectangle when its drawable
    // bounds are empty. Flux cannot render server-side item drawables, so the
    // same safe fallback is used for the wire MovementController.
    writer.write_vlq_u64(4);
    let [x_min, y_min, x_max, y_max] = state.movement.collision_bounds;
    for [x, y] in [[x_min, y_min], [x_max, y_min], [x_max, y_max], [x_min, y_max]] {
        writer.write_f32(x);
        writer.write_f32(y);
    }
    writer.write_f32(state.movement.mass);
    write_fixed(writer, state.position[0], POSITION_QUANTUM)?;
    write_fixed(writer, state.position[1], POSITION_QUANTUM)?;
    write_fixed(writer, state.velocity[0], VELOCITY_QUANTUM)?;
    write_fixed(writer, state.velocity[1], VELOCITY_QUANTUM)?;
    write_fixed(writer, 0.0, 0.01)?; // rotation
    writer.write_bool(state.movement.colliding);
    writer.write_bool(state.movement.collision_stuck);
    writer.write_bool(state.movement.null_colliding);
    writer.write_bool(false); // Maybe stickingDirection
    writer.write_bool(state.movement.on_ground);
    writer.write_bool(state.movement.zero_g);
    writer.write_bool(false); // Maybe surfaceMovingCollision
    write_fixed(writer, 0.0, POSITION_QUANTUM)?;
    write_fixed(writer, 0.0, POSITION_QUANTUM)?;
    Ok(())
}

fn write_group_index(writer: &mut DataWriter, zero_based: u64) {
    writer.write_vlq_u64(zero_based + 1);
}

fn write_fixed(writer: &mut DataWriter, value: f32, quantum: f32) -> Result<()> {
    if !value.is_finite() { bail!("cannot encode non-finite ItemDrop movement value"); }
    writer.write_vlq_i64((value / quantum).round() as i64);
    Ok(())
}


fn approach_velocity(current: &mut [f32; 2], target: [f32; 2], maximum_delta: f32) {
    if !maximum_delta.is_finite() || maximum_delta <= 0.0 { return; }
    let diff = [target[0] - current[0], target[1] - current[1]];
    let magnitude = (diff[0] * diff[0] + diff[1] * diff[1]).sqrt();
    if magnitude <= 0.0 { return; }
    let applied = magnitude.min(maximum_delta);
    current[0] += diff[0] * (applied / magnitude);
    current[1] += diff[1] * (applied / magnitude);
}

fn wire_changed(before: &ItemDropState, after: &ItemDropState) -> bool {
    before.item != after.item
        || before.position != after.position
        || before.velocity != after.velocity
        || before.mode != after.mode
        || before.owning_entity != after.owning_entity
        || before.movement.colliding != after.movement.colliding
        || before.movement.collision_stuck != after.movement.collision_stuck
        || before.movement.null_colliding != after.movement.null_colliding
        || before.movement.on_ground != after.movement.on_ground
        || before.movement.zero_g != after.movement.zero_g
}

fn parse_state(value: &JsonValue) -> Result<ItemDropState> {
    let object = value.as_object().context("ItemDrop state must be an object")?;
    let id = object.get("id").and_then(JsonValue::as_u64).context("ItemDrop.id must be u64")?;
    if id == 0 { bail!("ItemDrop.id must be positive"); }
    let item = ItemDescriptor::parse(object.get("item").context("ItemDrop.item is missing")?)?;
    let position = vec2(object.get("position"), "ItemDrop.position")?;
    let velocity = vec2(object.get("velocity"), "ItemDrop.velocity")?;
    let mode: ItemDropMode = serde_json::from_value(object.get("mode").cloned().context("ItemDrop.mode is missing")?)?;
    let owning_entity = object.get("owningEntity").and_then(JsonValue::as_i64)
        .map(i32::try_from).transpose().context("ItemDrop.owningEntity does not fit i32")?;
    let pickup_recipient = object.get("pickupRecipient").and_then(JsonValue::as_str).map(str::to_owned);
    if pickup_recipient.as_ref().is_some_and(|recipient| recipient.is_empty() || recipient.len() > 512) {
        bail!("ItemDrop.pickupRecipient has an invalid length");
    }
    let eternal = object.get("eternal").and_then(JsonValue::as_bool).unwrap_or(false);
    let age_seconds = object.get("ageSeconds").and_then(JsonValue::as_f64).unwrap_or(0.0);
    let intangible_remaining_raw = object.get("intangibleRemaining").and_then(JsonValue::as_f64).unwrap_or(0.0);
    if !age_seconds.is_finite() || age_seconds < 0.0 { bail!("ItemDrop.ageSeconds must be finite and non-negative"); }
    if !intangible_remaining_raw.is_finite() || intangible_remaining_raw < 0.0 || intangible_remaining_raw > f32::MAX as f64 {
        bail!("ItemDrop.intangibleRemaining must fit a finite non-negative f32");
    }
    let revision = object.get("revision").and_then(JsonValue::as_u64).unwrap_or(0);
    Ok(ItemDropState {
        id,
        item,
        position,
        velocity,
        mode,
        owning_entity,
        pickup_recipient,
        eternal,
        age_seconds,
        last_epoch_time: object.get("lastEpochTime").and_then(JsonValue::as_f64),
        age_items_elapsed: object.get("ageItemsElapsed").and_then(JsonValue::as_f64).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0),
        intangible_remaining: intangible_remaining_raw as f32,
        movement: MovementRuntimeState::default(),
        revision,
    })
}

fn number(value: Option<&JsonValue>, name: &str, default: f32) -> Result<f32> {
    let value = value.and_then(JsonValue::as_f64).unwrap_or(default as f64);
    if !value.is_finite() || value < f32::MIN as f64 || value > f32::MAX as f64 {
        bail!("/itemdrop.config.{name} must fit finite f32");
    }
    Ok(value as f32)
}

fn vec2(value: Option<&JsonValue>, context: &str) -> Result<[f32; 2]> {
    let values = value.and_then(JsonValue::as_array).with_context(|| format!("{context} must be an array"))?;
    if values.len() != 2 { bail!("{context} must contain two numbers"); }
    let x = values[0].as_f64().with_context(|| format!("{context}[0] must be numeric"))?;
    let y = values[1].as_f64().with_context(|| format!("{context}[1] must be numeric"))?;
    if !x.is_finite() || !y.is_finite() || x.abs() > f32::MAX as f64 || y.abs() > f32::MAX as f64 {
        bail!("{context} values must fit finite f32");
    }
    Ok([x as f32, y as f32])
}

fn validate_vec2(value: [f32; 2], context: &str) -> Result<()> {
    if value.iter().any(|component| !component.is_finite()) {
        bail!("{context} must contain finite values");
    }
    Ok(())
}

fn descriptor_hash(descriptor: &ItemDescriptor) -> u64 {
    descriptor.name().bytes().fold(descriptor.count(), |hash, byte| {
        hash.rotate_left(5) ^ u64::from(byte)
    })
}

fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9E3779B97F4A7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D049BB133111EB);
    value ^ (value >> 31)
}

fn unit_f32(value: u64) -> f32 {
    ((value >> 40) as u32) as f32 / ((1_u32 << 24) - 1) as f32
}


#[cfg(test)]
mod tests {
    use super::*;

    fn merge_fixture(count: u64, spacing: f32) -> (ItemDropInner, ItemDropConfig) {
        let definition = Arc::new(crate::item::generated_definition(0, crate::item::ItemType::Generic,
            "wood", "Wood", Arc::from("/"), serde_json::json!({})));
        let mut inner = ItemDropInner::default();
        for id in 1..=count {
            let mut state = wire_fixture(); state.id = id; state.mode = ItemDropMode::Available;
            state.item = state.item.with_count(1);
            state.position = [((id - 1) as f32 * spacing) % 100.0, ((id - 1) / 20) as f32 * spacing];
            let item = ItemStack { definition: definition.clone(), parameters: state.item.parameters.clone(),
                count: 1, max_stack: 1000, config: Arc::new(serde_json::json!({})) };
            inner.drops.insert(id, LiveItemDrop { state, item });
        }
        let config = ItemDropConfig { age_items_every: 10.0, randomized_distance: 0.0, randomized_speed: 0.0,
            throw_speed: 0.0, throw_intangible_time: 0.0, velocity: 0.0, velocity_approach: 0.0,
            pickup_distance: 0.0, after_taken_life: 0.0, movement: MovementParameters { mass: 1.0, gravity_multiplier: 1.0, bounce_factor: 0.0, stop_on_first_bounce: false,
                max_movement_per_step: 1.0, speed_limit: None, liquid_buoyancy: 0.0, air_buoyancy: 0.0,
                air_friction: 0.0, liquid_friction: 0.0, ground_friction: 0.0, collision_enabled: true,
                friction_enabled: true, gravity_enabled: true, ignore_platform_collision: false, rest_duration: 0 },
            physics_defaults: Default::default(), physics_settings: Default::default(),
            combine_chance: 1.0, combine_radius: 1.5 };
        (inner, config)
    }
    #[test]
    fn spatial_merge_matches_pair_scan_including_cyclic_seam() {
        for spacing in [0.05, 0.7, 1.3, 1.5, 3.0] {
            let (mut fast, config) = merge_fixture(100, spacing);
            let (mut reference, _) = merge_fixture(100, spacing);
            let geometry = WorldGeometry::new(100, 1024);
            for _ in 0..5 {
                let (mut changed, mut removed) = (BTreeSet::new(), Vec::new());
                let (mut expected_changed, mut expected_removed) = (BTreeSet::new(), Vec::new());
                let merges = combine_compatible(&mut fast, &config, geometry, &mut changed, &mut removed).unwrap();
                let expected = combine_reference(&mut reference, &config, geometry, &mut expected_changed, &mut expected_removed).unwrap();
                assert_eq!((merges, changed, removed), (expected, expected_changed, expected_removed));
                let a = fast.drops.values().map(|d| serde_json::to_value(&d.state).unwrap()).collect::<Vec<_>>();
                let b = reference.drops.values().map(|d| serde_json::to_value(&d.state).unwrap()).collect::<Vec<_>>();
                assert_eq!(a, b);
            }
        }
    }
    #[test]
    #[ignore = "manual microbenchmark; no real client/mod load"]
    fn benchmark_sparse_item_drop_merge() {
        let (mut fast, config) = merge_fixture(8000, 4.0);
        let (mut reference, _) = merge_fixture(8000, 4.0);
        let geometry = WorldGeometry::new(100, 65536);
        let start = std::time::Instant::now();
        combine_reference(&mut reference, &config, geometry, &mut BTreeSet::new(), &mut Vec::new()).unwrap();
        let baseline = start.elapsed();
        let start = std::time::Instant::now();
        combine_compatible(&mut fast, &config, geometry, &mut BTreeSet::new(), &mut Vec::new()).unwrap();
        let optimized = start.elapsed();
        println!("sparse_drop_merge count=8000 baseline_us={} optimized_us={}", baseline.as_micros(), optimized.as_micros());
        assert_eq!(fast.drops.len(), reference.drops.len());
    }

fn combine_reference(
    inner: &mut ItemDropInner,
    config: &ItemDropConfig,
    geometry: WorldGeometry,
    changed: &mut BTreeSet<u64>,
    destroyed: &mut Vec<u64>,
) -> Result<usize> {
    if config.combine_chance <= 0.0 || config.combine_radius <= 0.0 { return Ok(0); }
    let ids = inner.drops.keys().copied().collect::<Vec<_>>();
    let radius2 = config.combine_radius * config.combine_radius;
    let mut merged = 0usize;
    for left_id in ids.iter().copied() {
        if destroyed.contains(&left_id) { continue; }
        let chance = inner.drops.get(&left_id).map_or(1.0, combine_roll);
        if chance >= config.combine_chance { continue; }
        for right_id in ids.iter().copied().filter(|id| *id != left_id) {
            if destroyed.contains(&right_id) { continue; }
            let Some(left) = inner.drops.get(&left_id) else { break; };
            let Some(right) = inner.drops.get(&right_id) else { continue; };
            if left.state.mode != ItemDropMode::Available || right.state.mode != ItemDropMode::Available { continue; }
            let dx = geometry.diff_f32(left.state.position[0], right.state.position[0]);
            let dy = left.state.position[1] - right.state.position[1];
            if dx * dx + dy * dy >= radius2 || left.item.could_stack(&right.item) != right.item.count() { continue; }

            let mut right = inner.drops.remove(&right_id).expect("drop checked above");
            let left = inner.drops.get_mut(&left_id).expect("drop checked above");
            if !left.item.stack_with(&mut right.item) || !right.item.is_empty() {
                bail!("ItemDrop merge invariant failed for {left_id} and {right_id}");
            }
            left.state.item = left.item.descriptor();
            left.state.age_seconds = left.state.age_seconds.min(right.state.age_seconds);
            left.state.position = [
                geometry.xwrap_f32(
                    left.state.position[0]
                        + geometry.diff_f32(right.state.position[0], left.state.position[0]) * 0.5,
                ),
                (left.state.position[1] + right.state.position[1]) * 0.5,
            ];
            left.state.velocity = [
                (left.state.velocity[0] + right.state.velocity[0]) * 0.5,
                (left.state.velocity[1] + right.state.velocity[1]) * 0.5,
            ];
            left.state.movement.resting = false;
            left.state.movement.on_ground = false;
            left.state.revision = left.state.revision.wrapping_add(1);
            changed.insert(left_id);
            destroyed.push(right_id);
            merged += 1;
            break;
        }
    }
    Ok(merged)
}

    fn wire_fixture() -> ItemDropState {
        let mut movement = MovementRuntimeState::default(); movement.mass = 1.0;
        ItemDropState { id: 1, item: ItemDescriptor::new("wood", 3, serde_json::json!({})).unwrap(),
            position: [5.0, 10.0], velocity: [2.0, 0.0], mode: ItemDropMode::Intangible,
            owning_entity: None, pickup_recipient: None, eternal: false, age_seconds: 0.0, last_epoch_time: None, age_items_elapsed: 0.0,
            intangible_remaining: 1.0, movement, revision: 1 }
    }
    #[test]
    fn stock_thrown_drop_round_trips_and_rejects_owned_eternal_and_corrupt_payloads() {
        let state = wire_fixture();
        let store = item_drop_store(&state).unwrap();
        let full = item_drop_full_state(&state).unwrap();
        let decoded = ClientItemDrop::decode(&store, &full).unwrap();
        assert_eq!(decoded.item.count(), 3);
        assert_eq!(decoded.position, state.position);
        assert_eq!(decoded.velocity, state.velocity);
        assert_eq!(decoded.intangible_time, 1.0);
        for cut in 0..full.len() { assert!(ClientItemDrop::decode(&store, &full[..cut]).is_err()); }
        let mut changed = state.clone(); changed.eternal = true;
        assert!(ClientItemDrop::decode(&item_drop_store(&changed).unwrap(), &full).is_err());
        changed = state.clone(); changed.owning_entity = Some(-1);
        assert!(ClientItemDrop::decode(&store, &item_drop_full_state(&changed).unwrap()).is_err());
        changed = state.clone(); changed.item = state.item.with_count(4);
        assert!(ClientItemDrop::decode(&store, &item_drop_full_state(&changed).unwrap()).is_err());
    }

    #[test]
    fn approach_velocity_respects_force_budget() {
        let mut current = [0.0, 0.0];
        approach_velocity(&mut current, [10.0, 0.0], 2.5);
        assert_eq!(current, [2.5, 0.0]);
        approach_velocity(&mut current, [3.0, 0.0], 2.5);
        assert_eq!(current, [3.0, 0.0]);
    }

    #[test]
    fn persisted_pickup_recipient_round_trips_through_manual_parser() {
        let value = serde_json::json!({
            "id": 7,
            "item": {"name": "dirtmaterial", "count": 1, "parameters": {}},
            "position": [1.0, 2.0],
            "velocity": [0.0, 0.0],
            "mode": "Taken",
            "owningEntity": -1,
            "pickupRecipient": "abc-123",
            "eternal": false,
            "ageSeconds": 0.0,
            "intangibleRemaining": 0.0,
            "revision": 2
        });
        let state = parse_state(&value).unwrap();
        assert_eq!(state.pickup_recipient.as_deref(), Some("abc-123"));
        assert_eq!(state.mode, ItemDropMode::Taken);
    }
}

#[cfg(all(test, feature = "rustlua"))]
mod persistence_tests;

