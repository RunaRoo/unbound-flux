//! Persistent, stock-wire container and crafting-station authority.
//!
//! Container Objects keep their exact client/mod supplied Object wire bytes,
//! while all item mutations are validated against the typed ItemDatabase and
//! the persistent Player inventory ledger. This lets Flux admit modded Object
//! NetElements without treating the client as an item authority.

use crate::{
    item::{
        inventory::PlayerInventoryService,
        object::{build_generated_object_wire, ObjectPlacementOrientation},
        recipe::ItemRecipe,
        treasure::TreasureDatabase,
        ItemBag, ItemDatabase, ItemStack, ResolvedItemConfig,
    },
    network::protocol::data_stream::{DataReader, DataWriter},
    root::ItemDescriptor,
};
use anyhow::{bail, Context, Result};
use crate::world::wiring::{self, WireNodeState};
use serde::Serialize;
use serde_json::Value as JsonValue;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};

const MAX_CONTAINER_SLOTS: usize = 1_000_000;
#[cfg(all(test, feature = "rustlua"))]
mod aging_tests;
const OBJECT_BASE_ELEMENT_COUNT: u64 = 22;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerCraftState {
    pub recipe: Option<ItemDescriptor>,
    pub progress: f32,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct ContainerState {
    pub id: u64,
    pub entity_id: Option<i32>,
    pub object_name: Arc<str>,
    /// Object instance parameters, including per-instance food-aging settings.
    pub parameters: JsonValue,
    pub position: [i32; 2],
    pub bag: ItemBag,
    pub initialized: bool,
    pub treasure_seed: u64,
    pub opened_by: BTreeSet<Arc<str>>,
    pub open_frame_index: i64,
    pub auto_close_cooldown_seconds: f32,
    /// `ContainerObject::m_ageItemsTimer`.
    pub age_items_timer: super::EpochTimer,
    /// Reconstructed from immutable ObjectConfig/instance parameters on load.
    /// Avoid resolving/serializing the config cache key on every World tick.
    age_settings: Option<(f64, f64)>,
    pub auto_close_remaining_seconds: f32,
    pub craft: ContainerCraftState,
    pub recipe_group: Option<Arc<str>>,
    pub input_nodes: usize,
    pub output_nodes: usize,
    /// Vanilla diskStore `inputWireNodes` / `outputWireNodes`.
    pub input_wire_nodes: Vec<WireNodeState>,
    pub output_wire_nodes: Vec<WireNodeState>,
    pub wire_store_data: Vec<u8>,
    pub wire_first_net_state: Vec<u8>,
    pub revision: u64,
    /// `Entity::uniqueId` of the ContainerObject (configured `uniqueId`
    /// parameter or `world.setUniqueId` from its own script).
    pub unique_id: Option<Arc<str>>,
    /// `Object::writeStoredData` script `storage` of the ContainerObject.
    pub script_storage: Option<JsonValue>,
}

impl ContainerState {
    pub fn to_json(&self) -> JsonValue {
        serde_json::json!({
            "id": self.id,
            "entityId": self.entity_id,
            "objectName": self.object_name.as_ref(),
            "parameters": self.parameters,
            "position": self.position,
            "itemBag": self.bag.to_json(),
            "initialized": self.initialized,
            "treasureSeed": self.treasure_seed,
            "openFrameIndex": self.open_frame_index,
            "autoCloseCooldownSeconds": self.auto_close_cooldown_seconds,
            "ageItemsTimer": self.age_items_timer,
            "craft": self.craft,
            "recipeGroup": self.recipe_group.as_deref(),
            "inputNodes": self.input_nodes,
            "outputNodes": self.output_nodes,
            "inputWireNodes": self.input_wire_nodes,
            "outputWireNodes": self.output_wire_nodes,
            "wireStoreData": self.wire_store_data,
            "wireFirstNetState": self.wire_first_net_state,
            "revision": self.revision,
            "uniqueId": self.unique_id.as_deref(),
            "scriptStorage": self.script_storage
        })
    }

    fn item_net_element_index(&self) -> u64 {
        OBJECT_BASE_ELEMENT_COUNT
            + u64::try_from(self.input_nodes.saturating_add(self.output_nodes)).unwrap_or(u64::MAX).saturating_mul(2)
            + 3
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerSnapshot {
    pub id: u64,
    pub entity_id: Option<i32>,
    pub object_name: String,
    pub position: [i32; 2],
    pub slots: JsonValue,
    pub opened_by: Vec<String>,
    pub craft: ContainerCraftState,
    pub recipe_group: Option<String>,
    pub wire_backed: bool,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerCreateResult {
    pub container: ContainerSnapshot,
    pub overflow: Vec<ItemDescriptor>,
}

#[derive(Debug, Clone)]
pub struct PersistedContainerWire {
    pub container_id: u64,
    pub entity_id: Option<i32>,
    pub position: [i32; 2],
    pub store_data: Vec<u8>,
    pub first_net_state: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct ContainerScriptSource {
    pub object_name: Arc<str>,
    pub parameters: JsonValue,
    pub position: [i32; 2],
    pub entity_id: Option<i32>,
    pub wire_first_net_state: Vec<u8>,
    pub unique_id: Option<Arc<str>>,
    pub script_storage: Option<JsonValue>,
    pub input_wire_nodes: Vec<WireNodeState>,
    pub output_wire_nodes: Vec<WireNodeState>,
}

#[derive(Debug, Clone)]
pub struct ContainerWireUpdate {
    pub entity_id: i32,
    pub delta: Vec<u8>,
}

#[derive(Clone)]
pub struct ContainerService {
    writeback: Arc<std::sync::OnceLock<Arc<crate::world::writeback::WriteBackStore>>>,
    staged: Arc<crate::world::writeback::StagedRegistry>,
    items: Arc<ItemDatabase>,
    treasure: Arc<TreasureDatabase>,
    inventories: Arc<PlayerInventoryService>,
    path: Arc<PathBuf>,
    inner: Arc<Mutex<ContainerInner>>,
}

#[derive(Default)]
struct ContainerInner {
    next_id: u64,
    containers: BTreeMap<u64, ContainerState>,
    by_entity: BTreeMap<i32, u64>,
    /// Fast deterministic Generation.json restart lookup. As with generic
    /// Objects, name + position is the compatibility identity used by the old
    /// linear scan, but keeping an index avoids O(N²) restart/materialization.
    by_generated_position: BTreeMap<(Arc<str>, [i32; 2]), Vec<u64>>,
    /// `WorldServer` unique-id index for ContainerObjects.
    by_unique_id: BTreeMap<Arc<str>, u64>,
    /// Name + position of removed Containers; see `object::RemovedGenerated`.
    removed_generated: crate::item::object::RemovedGenerated,
}

impl ContainerService {
    pub fn new(
        items: Arc<ItemDatabase>,
        treasure: Arc<TreasureDatabase>,
        inventories: Arc<PlayerInventoryService>,
        path: impl Into<PathBuf>,
    ) -> Result<Self> {
        Self::new_with_writeback(items, treasure, inventories, path, None)
    }

    pub fn new_with_writeback(
        items: Arc<ItemDatabase>,
        treasure: Arc<TreasureDatabase>,
        inventories: Arc<PlayerInventoryService>,
        path: impl Into<PathBuf>,
        storage: Option<Arc<crate::world::writeback::WriteBackStore>>,
    ) -> Result<Self> {
        let service = Self {
            writeback: Arc::new(std::sync::OnceLock::new()),
            staged: Arc::default(),
            items, treasure, inventories, path: Arc::new(path.into()),
            inner: Arc::new(Mutex::new(ContainerInner { next_id: 1, ..ContainerInner::default() })),
        };
        if let Some(storage) = storage {
            service.writeback.set(storage).map_err(|_| anyhow::anyhow!("storage already configured"))?;
        }
        service.load()?;
        Ok(service)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create(
        &self,
        object_name: &str,
        position: [i32; 2],
        slots: usize,
        initial_items: &[ItemDescriptor],
        treasure_pools: &[String],
        threat_level: f32,
        treasure_seed: u64,
    ) -> Result<ContainerCreateResult> {
        self.create_internal(
            object_name, position, slots, initial_items, treasure_pools,
            threat_level, treasure_seed, None, 2, 0.5, 0, 0, Vec::new(), Vec::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_wire_object(
        &self,
        object_name: &str,
        position: [i32; 2],
        slots: usize,
        initial_items: &[ItemDescriptor],
        treasure_pools: &[String],
        threat_level: f32,
        treasure_seed: u64,
        recipe_group: Option<&str>,
        open_frame_index: i64,
        auto_close_cooldown_seconds: f32,
        input_nodes: usize,
        output_nodes: usize,
        store_data: Vec<u8>,
        first_net_state: Vec<u8>,
    ) -> Result<ContainerCreateResult> {
        if store_data.is_empty() || first_net_state.is_empty() {
            bail!("wire-backed container requires Object netStore and firstNetState bytes");
        }
        self.create_internal(
            object_name, position, slots, initial_items, treasure_pools,
            threat_level, treasure_seed, recipe_group, open_frame_index, auto_close_cooldown_seconds,
            input_nodes, output_nodes, store_data, first_net_state,
        )
    }

    /// Vanilla `ContainerObject::init(World, Master)` path for generated
    /// dungeon/biome Containers. This is intentionally independent from
    /// ObjectItem: world-only Container Objects are legal even when they can
    /// never exist in a Player inventory.
    pub fn create_generated_object(
        &self,
        resolved: &ResolvedItemConfig,
        position: [i32; 2],
        direction: u8,
        selected: &ObjectPlacementOrientation,
        world_threat_level: f32,
        default_treasure_seed: u64,
    ) -> Result<ContainerCreateResult> {
        self.create_generated_object_impl(
            resolved,
            position,
            direction,
            selected,
            world_threat_level,
            default_treasure_seed,
            true,
        )
    }

    /// Population-materialization variant that leaves persistence to the
    /// caller so thousands of generated containers can be committed in one
    /// atomic store write instead of one full rewrite per insertion.
    pub fn create_generated_object_batched(
        &self,
        resolved: &ResolvedItemConfig,
        position: [i32; 2],
        direction: u8,
        selected: &ObjectPlacementOrientation,
        world_threat_level: f32,
        default_treasure_seed: u64,
    ) -> Result<ContainerCreateResult> {
        self.create_generated_object_impl(
            resolved,
            position,
            direction,
            selected,
            world_threat_level,
            default_treasure_seed,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn create_generated_object_impl(
        &self,
        resolved: &ResolvedItemConfig,
        position: [i32; 2],
        direction: u8,
        selected: &ObjectPlacementOrientation,
        world_threat_level: f32,
        default_treasure_seed: u64,
        persist: bool,
    ) -> Result<ContainerCreateResult> {
        let object_name = resolved.config.get("objectName").and_then(JsonValue::as_str)
            .unwrap_or_else(|| resolved.definition.name());
        let slots = generated_usize_value(resolved, "slotCount")?
            .filter(|value| *value > 0)
            .with_context(|| format!("generated Container '{object_name}' has no positive slotCount"))?;
        if slots > MAX_CONTAINER_SLOTS { bail!("generated Container slotCount exceeds the one-million-slot safety limit"); }
        let initial_items = generated_descriptor_array(resolved, "initialItems")?;
        let treasure_pools = generated_string_array(resolved, "treasurePools")?;
        let level = generated_f32_value(resolved, "level")?.unwrap_or(world_threat_level)
            + generated_f32_value(resolved, "levelAdjustment")?.unwrap_or(0.0);
        if !level.is_finite() || level < 0.0 { bail!("generated Container level must be finite and non-negative"); }
        let treasure_seed = generated_u64_value(resolved, "treasureSeed")?
            .unwrap_or(default_treasure_seed);
        let recipe_group = generated_string_value(resolved, "recipeGroup");
        let open_frame_index = i64::try_from(generated_u64_value(resolved, "openFrameIndex")?.unwrap_or(2))
            .context("generated Container openFrameIndex does not fit i64")?;
        let auto_close_cooldown_seconds = generated_u64_value(resolved, "autoCloseCooldown")?
            .unwrap_or(30) as f32 / 60.0;
        let input_nodes = generated_array_len(resolved, "inputNodes")?;
        let output_nodes = generated_array_len(resolved, "outputNodes")?;

        let (bag, overflow) = self.prepare_initial_bag(
            slots, &initial_items, &treasure_pools, level, treasure_seed,
        )?;
        let (store_data, mut first_net_state) = build_generated_object_wire(
            resolved, position, direction, selected, Some(true),
            crate::item::object::object_animator(resolved, self.items.assets().as_ref(), direction == 0)?.as_ref(),
            crate::item::object::generated_unique_id(resolved),
        )?;
        // ContainerObject appends exactly four NetElements after Object:
        // opened, crafting, craftingProgress, itemsNetState.
        let mut container_state = DataWriter::new();
        container_state.write_vlq_i64(0);
        container_state.write_bool(false);
        container_state.write_f32(0.0);
        let mut bag_writer = DataWriter::new();
        write_item_bag(&mut bag_writer, &bag)?;
        container_state.write_bytes(&bag_writer.into_inner());
        first_net_state.extend_from_slice(&container_state.into_inner());

        self.insert_prepared_impl(
            object_name,
            position,
            bag,
            overflow,
            treasure_seed,
            recipe_group.as_deref(),
            open_frame_index,
            auto_close_cooldown_seconds,
            input_nodes,
            output_nodes,
            store_data,
            first_net_state,
            persist,
        )
    }

    /// `ContainerObject::diskStore`: Object::writeStoredData plus opened,
    /// currentState, crafting, craftingProgress, initialized, items and
    /// ageItemsTimer.
    pub fn vanilla_disk_store(&self, id: u64) -> Result<JsonValue> {
        let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get(&id).with_context(|| format!("unknown container {id}"))?;
        let header = crate::item::ObjectInitialHeader::decode(&state.wire_first_net_state)
            .with_context(|| format!("container '{}' net state", state.object_name))?;
        let assets = self.items.assets();
        let items = state.bag.slots().iter().map(|slot| match slot {
            Some(stack) => crate::world::vanilla_storage::item_store(assets, &stack.descriptor()),
            None => Ok(JsonValue::Null),
        }).collect::<Result<Vec<_>>>()?;
        Ok(serde_json::json!({
            "name": state.object_name.as_ref(),
            "parameters": state.parameters,
            "uniqueId": state.unique_id.as_deref(),
            "tilePosition": state.position,
            "orientationIndex": header.orientation_index,
            "direction": if header.direction == 1 { "right" } else { "left" },
            "scriptStorage": state.script_storage.clone().filter(JsonValue::is_object).unwrap_or_else(|| serde_json::json!({})),
            "interactive": header.interactive,
            "inputWireNodes": wiring::nodes_to_vanilla(&state.input_wire_nodes),
            "outputWireNodes": wiring::nodes_to_vanilla(&state.output_wire_nodes),
            "opened": 0,
            "currentState": 0,
            "crafting": state.craft.active,
            "craftingProgress": state.craft.progress,
            "initialized": state.initialized,
            "items": items,
            "ageItemsTimer": state.age_items_timer,
        }))
    }

    /// `ContainerObject(config, diskStore)`: built like a placed container,
    /// then the stored items, crafting state and timers replace the fresh
    /// ones. The caller persists.
    pub fn restore_vanilla_disk_store(
        &self,
        resolved: &ResolvedItemConfig,
        selected: &ObjectPlacementOrientation,
        direction: u8,
        store: &JsonValue,
    ) -> Result<u64> {
        let position = store.get("tilePosition").and_then(JsonValue::as_array)
            .and_then(|a| Some([a.first()?.as_i64()? as i32, a.get(1)?.as_i64()? as i32]))
            .context("container diskStore tilePosition")?;
        let created = self.create_generated_object_impl(resolved, position, direction, selected, 0.0, 0, false)?;
        let id = created.container.id;
        let unique_id = store.get("uniqueId").and_then(JsonValue::as_str).map(Arc::<str>::from);
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get_mut(&id).context("restored container vanished")?;
        let slots = state.bag.size();
        let mut bag = ItemBag::new(slots);
        for (index, value) in store.get("items").and_then(JsonValue::as_array).into_iter().flatten().enumerate().take(slots) {
            let descriptor = crate::world::vanilla_storage::item_from_store(value)
                .with_context(|| format!("container item {index}"))?;
            if !descriptor.is_empty() { bag.slots_mut()[index] = Some(self.items.create(&descriptor)?); }
        }
        state.bag = bag;
        state.initialized = store.get("initialized").and_then(JsonValue::as_bool).unwrap_or(true);
        state.craft.active = store.get("crafting").and_then(JsonValue::as_bool).unwrap_or(false);
        state.craft.progress = store.get("craftingProgress").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
        if let Some(timer) = store.get("ageItemsTimer").and_then(|t| serde_json::from_value(t.clone()).ok()) { state.age_items_timer = timer; }
        state.script_storage = store.get("scriptStorage").filter(|v| v.as_object().is_some_and(|m| !m.is_empty())).cloned();
        state.input_wire_nodes = wiring::nodes_from_vanilla(store.get("inputWireNodes"));
        state.output_wire_nodes = wiring::nodes_from_vanilla(store.get("outputWireNodes"));
        if unique_id.is_some() { state.unique_id = unique_id.clone(); }
        // The first network state carries the bag: rebuild it.
        let (_, mut first_net_state) = build_generated_object_wire(
            resolved, position, direction, selected, Some(true),
            crate::item::object::object_animator(resolved, self.items.assets().as_ref(), direction == 0)?.as_ref(),
            state.unique_id.clone(),
        )?;
        let mut container_state = DataWriter::new();
        container_state.write_vlq_i64(0);
        container_state.write_bool(state.craft.active);
        container_state.write_f32(state.craft.progress.clamp(0.0, 1.0));
        let mut bag_writer = DataWriter::new();
        write_item_bag(&mut bag_writer, &state.bag)?;
        container_state.write_bytes(&bag_writer.into_inner());
        first_net_state.extend_from_slice(&container_state.into_inner());
        state.wire_first_net_state = first_net_state;
        if let Some(unique) = unique_id { inner.by_unique_id.insert(unique, id); }
        Ok(id)
    }

    /// A Generation.json Container removed earlier must not be materialized again.
    pub fn removed_generated(&self, object_name: &str, position: [i32; 2]) -> bool {
        self.inner.lock().is_ok_and(|inner| inner.removed_generated.contains(&(Arc::<str>::from(object_name), position)))
    }

    /// See `ObjectService::retain_removed_generated`.
    pub fn retain_removed_generated(&self, keep: impl Fn(&str, [i32; 2]) -> bool) -> Result<()> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let before = inner.removed_generated.len();
        inner.removed_generated.retain(|(name, position)| keep(name, *position));
        let changed = inner.removed_generated.len() != before;
        drop(inner);
        if changed { self.persist()?; }
        Ok(())
    }

    pub fn find_generated_match(&self, object_name: &str, position: [i32; 2]) -> Option<u64> {
        let inner = self.inner.lock().ok()?;
        let key = (Arc::<str>::from(object_name), position);
        inner.by_generated_position.get(&key)?.first().copied()
    }

    #[allow(clippy::too_many_arguments)]
    fn create_internal(
        &self,
        object_name: &str,
        position: [i32; 2],
        slots: usize,
        initial_items: &[ItemDescriptor],
        treasure_pools: &[String],
        threat_level: f32,
        treasure_seed: u64,
        recipe_group: Option<&str>,
        open_frame_index: i64,
        auto_close_cooldown_seconds: f32,
        input_nodes: usize,
        output_nodes: usize,
        wire_store_data: Vec<u8>,
        wire_first_net_state: Vec<u8>,
    ) -> Result<ContainerCreateResult> {
        if object_name.trim().is_empty() { bail!("container object name cannot be empty"); }
        if slots == 0 { bail!("container slot count must be greater than zero"); }
        if slots > MAX_CONTAINER_SLOTS { bail!("container slot count exceeds the one-million-slot safety limit"); }
        if !threat_level.is_finite() || threat_level < 0.0 { bail!("container threat level must be finite and non-negative"); }
        if open_frame_index < 0 { bail!("container openFrameIndex must be non-negative"); }
        if !auto_close_cooldown_seconds.is_finite() || auto_close_cooldown_seconds < 0.0 {
            bail!("container autoCloseCooldown must be finite and non-negative");
        }
        let (bag, overflow) = self.prepare_initial_bag(
            slots, initial_items, treasure_pools, threat_level, treasure_seed,
        )?;
        self.insert_prepared(
            object_name, position, bag, overflow, treasure_seed, recipe_group,
            open_frame_index, auto_close_cooldown_seconds, input_nodes, output_nodes,
            wire_store_data, wire_first_net_state,
        )
    }

    /// The ContainerObject's Object name (`Object::name`), without cloning
    /// its contents.
    pub fn object_name(&self, id: u64) -> Option<Arc<str>> {
        self.inner.lock().ok()?.containers.get(&id).map(|state| state.object_name.clone())
    }

    pub fn snapshot(&self, id: u64) -> Result<ContainerSnapshot> {
        let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        inner.containers.get(&id).map(snapshot).with_context(|| format!("unknown container {id}"))
    }

    pub fn list(&self) -> Vec<ContainerSnapshot> {
        self.inner.lock().map(|inner| inner.containers.values().map(snapshot).collect()).unwrap_or_default()
    }

    pub fn persisted_wire_objects(&self) -> Vec<PersistedContainerWire> {
        self.inner.lock().map(|inner| inner.containers.values()
            .filter(|state| !state.wire_store_data.is_empty() && !state.wire_first_net_state.is_empty())
            .map(|state| PersistedContainerWire {
                container_id: state.id,
                entity_id: state.entity_id,
                position: state.position,
                store_data: state.wire_store_data.clone(),
                first_net_state: state.wire_first_net_state.clone(),
            }).collect()).unwrap_or_default()
    }

    pub fn wire_object(&self, id: u64) -> Result<PersistedContainerWire> {
        let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get(&id).with_context(|| format!("unknown container {id}"))?;
        if state.wire_store_data.is_empty() || state.wire_first_net_state.is_empty() {
            bail!("container {id} is not backed by a stock Object wire entity");
        }
        Ok(PersistedContainerWire {
            container_id: state.id,
            entity_id: state.entity_id,
            position: state.position,
            store_data: state.wire_store_data.clone(),
            first_net_state: state.wire_first_net_state.clone(),
        })
    }

    /// Replace the replicated Object first NetElement state of a stock
    /// container (repair of records saved with orientationIndex = NPos).
    /// Persisted by the following `bind_entity`.
    pub fn replace_wire_first_net_state(&self, id: u64, first_net_state: Vec<u8>) -> Result<()> {
        if first_net_state.is_empty() { bail!("container {id} wire first state must not be empty"); }
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get_mut(&id).with_context(|| format!("unknown container {id}"))?;
        state.wire_first_net_state = first_net_state;
        state.revision = state.revision.wrapping_add(1);
        Ok(())
    }

    /// EntityIds are per-World-load (WorldServer assigns fresh ids when it
    /// loads entities), so persisted / previous bindings are stale before the
    /// registry is re-registered.
    pub fn clear_entity_bindings(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.by_entity.clear();
            for state in inner.containers.values_mut() { state.entity_id = None; }
        }
    }

    pub fn bind_entity(&self, id: u64, entity_id: i32) -> Result<ContainerSnapshot> {
        self.bind_entity_impl(id, entity_id, true)
    }

    /// Startup/bulk-registration variant. Entity ids are assigned to all
    /// persisted Containers in one pass; defer the full JSON checkpoint until
    /// the caller has bound the whole registry.
    pub fn bind_entity_batched(&self, id: u64, entity_id: i32) -> Result<ContainerSnapshot> {
        self.bind_entity_impl(id, entity_id, false)
    }

    fn bind_entity_impl(&self, id: u64, entity_id: i32, persist: bool) -> Result<ContainerSnapshot> {
        if entity_id <= 0 { bail!("container Object entity id must be positive"); }
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        if let Some(existing) = inner.by_entity.get(&entity_id).copied() {
            if existing != id { bail!("Object entity {entity_id} is already bound to container {existing}"); }
        }
        let previous = inner.containers.get(&id).with_context(|| format!("unknown container {id}"))?.entity_id;
        if let Some(previous) = previous { inner.by_entity.remove(&previous); }
        let state = inner.containers.get_mut(&id).expect("container checked above");
        state.entity_id = Some(entity_id);
        state.revision = state.revision.wrapping_add(1);
        let result = snapshot(state);
        inner.by_entity.insert(entity_id, id);
        drop(inner);
        if persist { self.persist()?; }
        Ok(result)
    }

    pub fn container_for_entity(&self, entity_id: i32) -> Option<u64> {
        self.inner.lock().ok()?.by_entity.get(&entity_id).copied()
    }

    /// `WorldServer::findUniqueEntity` / `loadUniqueEntity` for ContainerObjects.
    pub fn container_for_unique_id(&self, unique_id: &str) -> Option<u64> {
        self.inner.lock().ok()?.by_unique_id.get(unique_id).copied()
    }

    /// Everything the master-side Object script of a ContainerObject needs.
    pub fn script_source(&self, id: u64) -> Result<ContainerScriptSource> {
        let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get(&id).with_context(|| format!("unknown container {id}"))?;
        Ok(ContainerScriptSource {
            object_name: state.object_name.clone(),
            parameters: state.parameters.clone(),
            position: state.position,
            entity_id: state.entity_id,
            wire_first_net_state: state.wire_first_net_state.clone(),
            unique_id: state.unique_id.clone(),
            script_storage: state.script_storage.clone(),
            input_wire_nodes: state.input_wire_nodes.clone(),
            output_wire_nodes: state.output_wire_nodes.clone(),
        })
    }

    /// See `ObjectService::set_wire_nodes`.
    pub fn set_wire_nodes(&self, id: u64, inputs: Vec<WireNodeState>, outputs: Vec<WireNodeState>) -> Result<bool> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get_mut(&id).with_context(|| format!("unknown container {id}"))?;
        let changed = wiring::connections_differ(&state.input_wire_nodes, &inputs)
            || wiring::connections_differ(&state.output_wire_nodes, &outputs);
        state.input_wire_nodes = inputs;
        state.output_wire_nodes = outputs;
        if changed { state.revision = state.revision.wrapping_add(1); }
        Ok(changed)
    }

    /// Fold ContainerObject script state (`entity.uniqueId`, `storage`) into
    /// the persisted container. Returns true when it changed.
    pub fn apply_script_state(&self, id: u64, unique_id: Option<Arc<str>>, storage: Option<JsonValue>) -> Result<bool> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let inner = &mut *inner;
        let state = inner.containers.get_mut(&id).with_context(|| format!("unknown container {id}"))?;
        let mut changed = false;
        if state.unique_id != unique_id {
            if let Some(unique) = &unique_id {
                if inner.by_unique_id.get(unique).is_some_and(|owner| *owner != id) {
                    bail!("container uniqueId '{unique}' is already in use");
                }
            }
            if let Some(previous) = state.unique_id.take() { inner.by_unique_id.remove(&previous); }
            if let Some(unique) = unique_id.clone() { inner.by_unique_id.insert(unique, id); }
            state.unique_id = unique_id;
            changed = true;
        }
        if let Some(storage) = storage {
            if state.script_storage.as_ref() != Some(&storage) {
                state.script_storage = Some(storage);
                changed = true;
            }
        }
        if changed { state.revision = state.revision.wrapping_add(1); }
        Ok(changed)
    }

    /// Current encodings of the four NetElements ContainerObject registers
    /// after Object's: opened, crafting, craftingProgress, itemsNetState
    /// (the same values `container_delta` writes).
    pub fn net_elements(&self, id: u64) -> Result<[Vec<u8>; 4]> {
        let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get(&id).with_context(|| format!("unknown container {id}"))?;
        let mut opened = DataWriter::new();
        opened.write_vlq_i64(if state.opened_by.is_empty() { 0 } else { state.open_frame_index });
        let mut crafting = DataWriter::new();
        crafting.write_bool(state.craft.active);
        let mut progress = DataWriter::new();
        progress.write_f32(state.craft.progress.clamp(0.0, 1.0));
        let mut bag_writer = DataWriter::new();
        write_item_bag(&mut bag_writer, &state.bag)?;
        let mut items = DataWriter::new();
        items.write_bytes(&bag_writer.into_inner());
        Ok([opened.into_inner(), crafting.into_inner(), progress.into_inner(), items.into_inner()])
    }

    pub fn open(&self, id: u64, player_uuid: &str) -> Result<ContainerSnapshot> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get_mut(&id).with_context(|| format!("unknown container {id}"))?;
        state.opened_by.insert(Arc::from(player_uuid));
        state.auto_close_remaining_seconds = state.auto_close_cooldown_seconds;
        state.revision = state.revision.wrapping_add(1);
        Ok(snapshot(state))
    }

    pub fn close(&self, id: u64, player_uuid: &str) -> Result<()> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get_mut(&id).with_context(|| format!("unknown container {id}"))?;
        if state.opened_by.remove(player_uuid) {
            if state.opened_by.is_empty() { state.auto_close_remaining_seconds = 0.0; }
            state.revision = state.revision.wrapping_add(1);
        }
        Ok(())
    }

    /// Execute the exact public `ContainerObject::receiveMessage` item verbs.
    /// Player-facing transfers are mirrored into the persistent ledger so a
    /// later Player NetElement delta can synchronize without duplicating them.
    /// Messages `ContainerObject::receiveMessage` answers itself; anything
    /// else falls through to `Object::receiveMessage` (its script).
    pub fn is_builtin_message(message: &str) -> bool {
        matches!(message.to_ascii_lowercase().as_str(),
            "startcrafting" | "stopcrafting" | "burncontainercontents" | "additems" | "putitems"
            | "takeitems" | "swapitems" | "applyaugment" | "consumeitems" | "consumeitemsat"
            | "clearcontainer")
    }

    pub fn handle_entity_message(
        &self,
        id: u64,
        player_uuid: &str,
        message: &str,
        arguments: &JsonValue,
    ) -> Result<JsonValue> {
        let args = arguments.as_array().context("container EntityMessage arguments must be an array")?;
        match message.to_ascii_lowercase().as_str() {
            "startcrafting" => {
                self.start_crafting(id)?;
                Ok(JsonValue::Null)
            }
            "stopcrafting" => {
                self.stop_crafting(id)?;
                Ok(JsonValue::Null)
            }
            "burncontainercontents" => bail!("burnContainerContents needs the World's ship.fuel properties (handled by the World owner)"),
            "additems" => {
                let descriptor = parse_descriptor_arg(args, 0, "addItems")?;
                Ok(self.add_from_player(id, player_uuid, &descriptor)?.to_json())
            }
            "putitems" => {
                let slot = parse_usize_arg(args, 0, "putItems slot")?;
                let descriptor = parse_descriptor_arg(args, 1, "putItems")?;
                Ok(self.put_from_player_slot(id, slot, player_uuid, &descriptor)?.to_json())
            }
            "takeitems" => {
                let slot = parse_usize_arg(args, 0, "takeItems slot")?;
                let count = parse_u64_arg(args, 1, "takeItems count")?;
                Ok(self.take_to_player_optional(id, slot, count, player_uuid)?.to_json())
            }
            "swapitems" => {
                let slot = parse_usize_arg(args, 0, "swapItems slot")?;
                let descriptor = parse_descriptor_arg(args, 1, "swapItems")?;
                let try_combine = args.get(2).and_then(JsonValue::as_bool).unwrap_or(true);
                Ok(self.swap_with_player(id, slot, player_uuid, &descriptor, try_combine)?.to_json())
            }
            "applyaugment" => bail!("applyAugment is rejected until AugmentItem transformation semantics are authoritative"),
            "consumeitems" => {
                let descriptor = parse_descriptor_arg(args, 0, "consumeItems")?;
                Ok(JsonValue::Bool(self.consume_descriptor(id, &descriptor)?))
            }
            "consumeitemsat" => {
                let slot = parse_usize_arg(args, 0, "consumeItemsAt slot")?;
                let count = parse_u64_arg(args, 1, "consumeItemsAt count")?;
                Ok(JsonValue::Bool(self.consume_at(id, slot, count)?))
            }
            "clearcontainer" => Ok(JsonValue::Array(self.clear_to_player(id, player_uuid)?
                .into_iter().map(|descriptor| descriptor.to_json()).collect())),
            other => bail!("unsupported ContainerObject message '{other}'"),
        }
    }

    pub fn put_from_player(&self, id: u64, player_uuid: &str, descriptor: &ItemDescriptor) -> Result<ContainerSnapshot> {
        let overflow = self.add_from_player(id, player_uuid, descriptor)?;
        if !overflow.is_empty() { bail!("container {id} cannot fit {} x{}", overflow.name(), overflow.count()); }
        self.snapshot(id)
    }

    pub fn add_from_player(&self, id: u64, player_uuid: &str, descriptor: &ItemDescriptor) -> Result<ItemDescriptor> {
        if descriptor.is_empty() { return Ok(ItemDescriptor::empty()); }
        let stacks = self.items.create_stacks(descriptor)?;
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let mut staged = inner.containers.get(&id).with_context(|| format!("unknown container {id}"))?.clone();
        let mut overflow_count = 0u64;
        for stack in stacks {
            if let Some(overflow) = staged.bag.add_items(stack) {
                overflow_count = overflow_count.saturating_add(overflow.count());
            }
        }
        let accepted = descriptor.count().saturating_sub(overflow_count);
        if accepted != 0 {
            self.inventories.with_transaction(player_uuid, |inventory| {
                let accepted = descriptor.with_count(accepted);
                if !inventory.consume_descriptor(&accepted, true) {
                    bail!("Player inventory does not contain {} x{}", accepted.name(), accepted.count());
                }
                Ok(())
            })?;
        }
        staged.revision = staged.revision.wrapping_add(1);
        inner.containers.insert(id, staged);
        drop(inner);
        self.persist()?;
        Ok(if overflow_count == 0 { ItemDescriptor::empty() } else { descriptor.with_count(overflow_count) })
    }

    pub fn put_from_player_slot(&self, id: u64, slot: usize, player_uuid: &str, descriptor: &ItemDescriptor) -> Result<ItemDescriptor> {
        if descriptor.is_empty() { return Ok(ItemDescriptor::empty()); }
        let mut stacks = self.items.create_stacks(descriptor)?;
        if stacks.len() != 1 { bail!("putItems accepts one legal Item stack"); }
        let incoming = stacks.pop().expect("one stack checked");
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let mut staged = inner.containers.get(&id).with_context(|| format!("unknown container {id}"))?.clone();
        let overflow = staged.bag.put_items(slot, incoming)?;
        let accepted = descriptor.count().saturating_sub(overflow.as_ref().map_or(0, ItemStack::count));
        if accepted != 0 {
            self.inventories.with_transaction(player_uuid, |inventory| {
                if !inventory.consume_descriptor(&descriptor.with_count(accepted), true) {
                    bail!("Player inventory does not contain {} x{}", descriptor.name(), accepted);
                }
                Ok(())
            })?;
        }
        staged.revision = staged.revision.wrapping_add(1);
        inner.containers.insert(id, staged);
        drop(inner);
        self.persist()?;
        Ok(overflow.map_or_else(ItemDescriptor::empty, |item| item.descriptor()))
    }

    pub fn take_to_player(&self, id: u64, slot: usize, count: u64, player_uuid: &str) -> Result<ItemDescriptor> {
        let descriptor = self.take_to_player_optional(id, slot, count, player_uuid)?;
        if descriptor.is_empty() { bail!("container slot is empty"); }
        Ok(descriptor)
    }

    pub fn take_to_player_optional(&self, id: u64, slot: usize, count: u64, player_uuid: &str) -> Result<ItemDescriptor> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let mut staged = inner.containers.get(&id).with_context(|| format!("unknown container {id}"))?.clone();
        let Some(item) = staged.bag.take_slot(slot, count)? else { return Ok(ItemDescriptor::empty()); };
        let descriptor = item.descriptor();
        self.inventories.with_transaction(player_uuid, |inventory| {
            if let Some(overflow) = inventory.add_stack(item.clone())? {
                bail!("Player inventory cannot fit {} x{}", overflow.name(), overflow.count());
            }
            Ok(())
        })?;
        staged.revision = staged.revision.wrapping_add(1);
        inner.containers.insert(id, staged);
        drop(inner);
        self.persist()?;
        Ok(descriptor)
    }

    pub fn swap_with_player(
        &self,
        id: u64,
        slot: usize,
        player_uuid: &str,
        descriptor: &ItemDescriptor,
        try_combine: bool,
    ) -> Result<ItemDescriptor> {
        let incoming = if descriptor.is_empty() {
            None
        } else {
            let mut stacks = self.items.create_stacks(descriptor)?;
            if stacks.len() != 1 { bail!("swapItems accepts one legal Item stack"); }
            Some(stacks.pop().expect("one stack checked"))
        };
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let mut staged = inner.containers.get(&id).with_context(|| format!("unknown container {id}"))?.clone();
        let outgoing = staged.bag.swap_items(slot, incoming, try_combine)?;
        let remaining_incoming = outgoing.as_ref()
            .filter(|item| descriptor.matches(&item.descriptor(), true))
            .map_or(0, ItemStack::count);
        let accepted = descriptor.count().saturating_sub(remaining_incoming);
        let outgoing_for_player = outgoing.as_ref()
            .filter(|item| !descriptor.matches(&item.descriptor(), true))
            .cloned();
        self.inventories.with_transaction(player_uuid, |inventory| {
            if accepted != 0 && !inventory.consume_descriptor(&descriptor.with_count(accepted), true) {
                bail!("Player inventory does not contain {} x{}", descriptor.name(), accepted);
            }
            if let Some(item) = outgoing_for_player.clone() {
                if let Some(overflow) = inventory.add_stack(item)? {
                    bail!("Player inventory cannot fit {} x{}", overflow.name(), overflow.count());
                }
            }
            Ok(())
        })?;
        staged.revision = staged.revision.wrapping_add(1);
        inner.containers.insert(id, staged);
        drop(inner);
        self.persist()?;
        Ok(outgoing.map_or_else(ItemDescriptor::empty, |item| item.descriptor()))
    }

    pub fn consume_descriptor(&self, id: u64, descriptor: &ItemDescriptor) -> Result<bool> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get_mut(&id).with_context(|| format!("unknown container {id}"))?;
        let consumed = state.bag.consume_descriptor(descriptor, true);
        if consumed { state.revision = state.revision.wrapping_add(1); }
        drop(inner);
        if consumed { self.persist()?; }
        Ok(consumed)
    }

    /// `ContainerObject::burnContainerContents` on the master: stops
    /// crafting, then burns stacks in slot order (`fuelAmount` per item,
    /// rounding the last stack up) until `max_level`. Returns the new level.
    pub fn burn_contents(&self, id: u64, mut level: u64, max_level: u64) -> Result<u64> {
        self.stop_crafting(id)?;
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get_mut(&id).with_context(|| format!("unknown container {id}"))?;
        let mut changed = false;
        for slot in 0..state.bag.size() {
            level = level.min(max_level);
            if level == max_level { break; }
            let left_to_fill = max_level - level;
            let Some(item) = state.bag.at(slot)? else { continue };
            let fuel_single = item.raw_instance_value("fuelAmount").and_then(JsonValue::as_u64).unwrap_or(0);
            if fuel_single == 0 { continue; }
            let to_consume = left_to_fill.div_ceil(fuel_single).min(item.count);
            level = max_level.min(level + fuel_single * to_consume);
            if state.bag.consume_slot(slot, to_consume)? { changed = true; }
        }
        if changed { state.revision = state.revision.wrapping_add(1); }
        drop(inner);
        if changed { self.persist()?; }
        Ok(level)
    }

    pub fn consume_at(&self, id: u64, slot: usize, count: u64) -> Result<bool> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get_mut(&id).with_context(|| format!("unknown container {id}"))?;
        let consumed = state.bag.consume_slot(slot, count)?;
        if consumed { state.revision = state.revision.wrapping_add(1); }
        drop(inner);
        if consumed { self.persist()?; }
        Ok(consumed)
    }

    pub fn clear_to_player(&self, id: u64, player_uuid: &str) -> Result<Vec<ItemDescriptor>> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let mut staged = inner.containers.get(&id).with_context(|| format!("unknown container {id}"))?.clone();
        let items = staged.bag.take_all();
        self.inventories.with_transaction(player_uuid, |inventory| {
            for item in items.iter().cloned() {
                if let Some(overflow) = inventory.add_stack(item)? {
                    bail!("Player inventory cannot fit {} x{}", overflow.name(), overflow.count());
                }
            }
            Ok(())
        })?;
        let descriptors = items.iter().map(ItemStack::descriptor).collect();
        staged.revision = staged.revision.wrapping_add(1);
        inner.containers.insert(id, staged);
        drop(inner);
        self.persist()?;
        Ok(descriptors)
    }

    /// Vanilla `world.containerPutItems` RPC: the client already removed
    /// the items; the overflow (as JSON descriptors) goes back to it.
    pub fn put_items_json(&self, id: u64, items: &[JsonValue]) -> Result<Vec<JsonValue>> {
        self.with_bag(id, |bag, database| {
            let mut overflow = Vec::new();
            let mut changed = false;
            for value in items {
                let descriptor = ItemDescriptor::parse(value)?;
                if descriptor.is_empty() { continue; }
                let before = descriptor.count();
                let left = bag.add_items(database.create(&descriptor)?);
                let left_count = left.as_ref().map_or(0, ItemStack::count);
                changed |= left_count != before;
                if let Some(left) = left { overflow.push(left.descriptor().to_json()); }
            }
            Ok((overflow, changed))
        })
    }

    /// Run `f` on a container's item bag (script container callbacks).
    /// `f` returns its result and whether the bag changed.
    pub fn with_bag<R>(&self, id: u64, f: impl FnOnce(&mut ItemBag, &ItemDatabase) -> Result<(R, bool)>) -> Result<R> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get_mut(&id).with_context(|| format!("unknown container {id}"))?;
        let (result, changed) = f(&mut state.bag, self.items.as_ref())?;
        if changed { state.revision = state.revision.wrapping_add(1); }
        drop(inner);
        if changed { self.persist()?; }
        Ok(result)
    }

    /// `ContainerObject::clearContainer` for scripts: the items leave the
    /// container and are returned to the caller.
    pub fn take_all(&self, id: u64) -> Result<Vec<ItemDescriptor>> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get_mut(&id).with_context(|| format!("unknown container {id}"))?;
        let items = state.bag.take_all();
        if !items.is_empty() { state.revision = state.revision.wrapping_add(1); }
        drop(inner);
        if !items.is_empty() { self.persist()?; }
        Ok(items.iter().map(ItemStack::descriptor).collect())
    }

    pub fn remove(&self, id: u64) -> Result<Vec<ItemDescriptor>> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.remove(&id);
        let Some(state) = state else { return Ok(Vec::new()); };
        let generated_key = (state.object_name.clone(), state.position);
        let remove_generated_key = if let Some(ids) = inner.by_generated_position.get_mut(&generated_key) {
            ids.retain(|candidate| *candidate != id);
            ids.is_empty()
        } else { false };
        if remove_generated_key { inner.by_generated_position.remove(&generated_key); }
        inner.removed_generated.insert(generated_key);
        if let Some(entity_id) = state.entity_id { inner.by_entity.remove(&entity_id); }
        if let Some(unique) = &state.unique_id { inner.by_unique_id.remove(unique); }
        let drops = state.bag.iter().flatten().map(ItemStack::descriptor).collect();
        drop(inner);
        self.persist()?;
        Ok(drops)
    }

    pub fn start_crafting(&self, id: u64) -> Result<ContainerSnapshot> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get_mut(&id).with_context(|| format!("unknown container {id}"))?;
        if state.recipe_group.is_none() { bail!("container {id} is not a recipeGroup crafting station"); }
        let recipe = precise_recipe(self.items.recipes().all(), state)?;
        state.craft = ContainerCraftState {
            recipe: recipe.as_ref().map(|recipe| recipe.output.clone()),
            progress: 0.0,
            active: true,
        };
        state.revision = state.revision.wrapping_add(1);
        let result = snapshot(state);
        drop(inner);
        self.persist()?;
        Ok(result)
    }

    pub fn stop_crafting(&self, id: u64) -> Result<ContainerSnapshot> {
        self.set_craft_state(id, None, 0.0, false)
    }

    pub fn set_craft_state(&self, id: u64, recipe: Option<ItemDescriptor>, progress: f32, active: bool) -> Result<ContainerSnapshot> {
        if !progress.is_finite() || progress < 0.0 { bail!("container crafting progress must be finite and non-negative"); }
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get_mut(&id).with_context(|| format!("unknown container {id}"))?;
        state.craft = ContainerCraftState { recipe, progress, active };
        state.revision = state.revision.wrapping_add(1);
        let result = snapshot(state);
        drop(inner);
        self.persist()?;
        Ok(result)
    }

    /// Advance container auto-close state and recipeGroup crafting, returning
    /// one exact Object top-level delta per container whose public state changed.
    /// `epoch_time` and `age_config` (object name + instance parameters -> `ageItemsEvery`,
    /// `itemAgeMultiplier`) drive `ContainerObject` item aging.
    pub fn tick(&self, dt: f32, epoch_time: f64, age_config: &mut dyn FnMut(&str, &JsonValue) -> Result<(f64, f64)>) -> Result<Vec<ContainerWireUpdate>> {
        if !dt.is_finite() || dt < 0.0 { bail!("container tick delta must be finite and non-negative"); }
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let mut updates = Vec::new();
        let mut dirty = false;
        let recipes = self.items.recipes().all();

        for state in inner.containers.values_mut() {
            let mut changed = false;

            if !state.opened_by.is_empty() && state.auto_close_cooldown_seconds > 0.0 {
                state.auto_close_remaining_seconds = (state.auto_close_remaining_seconds - dt).max(0.0);
                if state.auto_close_remaining_seconds <= 0.0 {
                    state.opened_by.clear();
                    changed = true;
                }
            }

            if state.craft.active {
                let recipe = precise_recipe(recipes, state)?;
                if let Some(recipe) = recipe {
                    let output_slot = state.bag.size().checked_sub(1).context("crafting container has no output slot")?;
                    let output = self.items.create(&recipe.output)?;
                    let output_valid = match state.bag.at(output_slot)? {
                        None => true,
                        Some(existing) => existing.matches_descriptor(&recipe.output, true)
                            && existing.count().saturating_add(output.count()) <= existing.max_stack(),
                    };
                    let goal_unchanged = state.craft.recipe.as_ref().is_none_or(|goal| *goal == recipe.output);
                    if output_valid && goal_unchanged {
                        state.craft.recipe = Some(recipe.output.clone());
                        state.craft.progress += if recipe.duration > 0.0 { dt / recipe.duration } else { 1.0 };
                        if state.craft.progress >= 1.0 {
                            state.craft.progress = 0.0;
                            for input in &recipe.inputs {
                                if !state.bag.consume_descriptor(input, recipe.match_input_parameters) {
                                    bail!("crafting inputs changed after recipe validation in container {}", state.id);
                                }
                            }
                            let overflow = state.bag.put_items(output_slot, output)?;
                            debug_assert!(overflow.is_none(), "crafting output was prevalidated against output slot");
                            if overflow.is_some() {
                                bail!("crafting output overflowed after prevalidation in container {}", state.id);
                            }
                        }
                    } else {
                        state.craft = ContainerCraftState { recipe: None, progress: 0.0, active: false };
                    }
                } else {
                    state.craft = ContainerCraftState { recipe: None, progress: 0.0, active: false };
                }
                changed = true;
            }

            // ContainerObject::update: age the items every `ageItemsEvery`
            // seconds of World time, including time spent unloaded.
            state.age_items_timer.update(epoch_time);
            let (every, multiplier) = match state.age_settings {
                Some(settings) => settings,
                None => {
                    let settings = age_config(state.object_name.as_ref(), &state.parameters)?;
                    state.age_settings = Some(settings);
                    settings
                }
            };
            // Vanilla updates the timer even while empty and resets only at
            // the interval boundary. Newly inserted food shares that cadence.
            if state.age_items_timer.elapsed_time > every {
                let aging = state.age_items_timer.elapsed_time * multiplier;
                state.age_items_timer.elapsed_time = 0.0;
                match state.bag.age_items(&self.items, aging) {
                    Ok(aged) => changed |= aged,
                    Err(error) => tracing::warn!(container = state.id, error = %format!("{error:#}"), "container items could not be aged"),
                }
                // Only the timer moved: nothing to save. From its stored
                // `lastEpochTime` it catches up when the World loads.
            }

            if changed {
                state.revision = state.revision.wrapping_add(1);
                dirty = true;
                if let Some(entity_id) = state.entity_id {
                    updates.push(ContainerWireUpdate { entity_id, delta: container_delta(state)? });
                }
            }
        }
        drop(inner);
        if dirty { self.persist_later()?; }
        Ok(updates)
    }

    pub fn wire_snapshot_delta(&self, id: u64) -> Result<Vec<u8>> {
        let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get(&id).with_context(|| format!("unknown container {id}"))?;
        container_delta(state)
    }

    pub fn wire_delta(&self, id: u64) -> Result<Option<ContainerWireUpdate>> {
        let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let state = inner.containers.get(&id).with_context(|| format!("unknown container {id}"))?;
        let Some(entity_id) = state.entity_id else { return Ok(None); };
        Ok(Some(ContainerWireUpdate { entity_id, delta: container_delta(state)? }))
    }

    /// Save now.
    pub fn flush(&self) -> Result<()> { self.persist() }

    /// The World's periodic storage checkpoint.
    pub fn stage(&self) -> Result<()> { self.staged.stage(|| self.write_registry()) }

    /// A change of the World tick (item aging, scripts): the next checkpoint
    /// saves it. Changes that move items to or from a player are saved at
    /// once (`persist`), together with the inventory.
    pub fn persist_later(&self) -> Result<()> {
        if self.writeback.get().is_none() { return self.persist(); }
        self.staged.mark();
        Ok(())
    }

    pub fn persist(&self) -> Result<()> { self.staged.save(|| self.write_registry()) }

    fn write_registry(&self) -> Result<()> {
        let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let value = serde_json::json!({
            "formatVersion": 3,
            "nextId": inner.next_id,
            "containers": inner.containers.values().map(ContainerState::to_json).collect::<Vec<_>>(),
            "removedGenerated": crate::item::object::removed_generated_json(&inner.removed_generated)
        });
        crate::world::writeback::save_json(self.writeback.get().map(Arc::as_ref), self.path.as_ref(), serde_json::to_vec(&value)?)
    }

    fn load(&self) -> Result<()> {
        let Some(bytes) = crate::world::writeback::load_json(self.writeback.get().map(Arc::as_ref), self.path.as_ref())
            .with_context(|| format!("read Container store {}", self.path.display()))? else { return Ok(()); };
        let value: JsonValue = serde_json::from_slice(&bytes).with_context(|| format!("parse Container store {}", self.path.display()))?;
        let object = value.as_object().context("Container store must be an object")?;
        let mut containers = BTreeMap::new();
        let mut by_entity = BTreeMap::new();
        let mut by_generated_position = BTreeMap::<(Arc<str>, [i32; 2]), Vec<u64>>::new();
        let mut by_unique_id = BTreeMap::<Arc<str>, u64>::new();
        for (index, value) in object.get("containers").and_then(JsonValue::as_array).into_iter().flatten().enumerate() {
            let mut state = parse_state(value, self.items.as_ref()).with_context(|| format!("load Container store entry {index}"))?;
            if let Some(unique) = state.unique_id.clone() {
                if by_unique_id.contains_key(&unique) {
                    tracing::warn!(container_id = state.id, unique_id = %unique, "duplicate persisted container uniqueId ignored");
                    state.unique_id = None;
                } else {
                    by_unique_id.insert(unique, state.id);
                }
            }
            if let Some(entity_id) = state.entity_id {
                if by_entity.insert(entity_id, state.id).is_some() { bail!("duplicate persisted container entity id {entity_id}"); }
            }
            by_generated_position
                .entry((state.object_name.clone(), state.position))
                .or_default()
                .push(state.id);
            containers.insert(state.id, state);
        }
        let next_id = object.get("nextId").and_then(JsonValue::as_u64).unwrap_or(1).max(1);
        *self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))? = ContainerInner {
            next_id,
            containers,
            by_entity,
            by_generated_position,
            by_unique_id,
            removed_generated: crate::item::object::removed_generated_from_json(object.get("removedGenerated")),
        };
        Ok(())
    }
}

impl ContainerService {
    fn prepare_initial_bag(
        &self,
        slots: usize,
        initial_items: &[ItemDescriptor],
        treasure_pools: &[String],
        threat_level: f32,
        treasure_seed: u64,
    ) -> Result<(ItemBag, Vec<ItemDescriptor>)> {
        let mut bag = ItemBag::new(slots);
        let mut overflow = Vec::<ItemDescriptor>::new();
        let mut seed = treasure_seed;
        // Vanilla increments the seed for each initial item and once again for
        // treasure generation. Preserve that sequence rather than giving all
        // initialItems the same seed.
        for descriptor in initial_items {
            seed = seed.wrapping_add(1);
            if descriptor.is_empty() { continue; }
            // One stack: a count above the item's maxStack is cut off.
            let item = self.items.create_with_context(descriptor, Some(f64::from(threat_level)), Some(seed))?;
            if let Some(item) = bag.add_items(item) { overflow.push(item.descriptor()); }
        }
        if let Some(pool) = choose_treasure_pool(treasure_pools, treasure_seed) {
            seed = seed.wrapping_add(1);
            overflow.extend(self.treasure.fill_with_treasure(&mut bag, pool, threat_level, seed)?
                .into_iter().map(|item| item.descriptor()));
        }
        Ok((bag, overflow))
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_prepared(
        &self,
        object_name: &str,
        position: [i32; 2],
        bag: ItemBag,
        overflow: Vec<ItemDescriptor>,
        treasure_seed: u64,
        recipe_group: Option<&str>,
        open_frame_index: i64,
        auto_close_cooldown_seconds: f32,
        input_nodes: usize,
        output_nodes: usize,
        wire_store_data: Vec<u8>,
        wire_first_net_state: Vec<u8>,
    ) -> Result<ContainerCreateResult> {
        self.insert_prepared_impl(
            object_name,
            position,
            bag,
            overflow,
            treasure_seed,
            recipe_group,
            open_frame_index,
            auto_close_cooldown_seconds,
            input_nodes,
            output_nodes,
            wire_store_data,
            wire_first_net_state,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_prepared_impl(
        &self,
        object_name: &str,
        position: [i32; 2],
        bag: ItemBag,
        overflow: Vec<ItemDescriptor>,
        treasure_seed: u64,
        recipe_group: Option<&str>,
        open_frame_index: i64,
        auto_close_cooldown_seconds: f32,
        input_nodes: usize,
        output_nodes: usize,
        wire_store_data: Vec<u8>,
        wire_first_net_state: Vec<u8>,
        persist: bool,
    ) -> Result<ContainerCreateResult> {
        if !overflow.is_empty() {
            tracing::warn!(object = object_name, position = ?position, overflow_items = overflow.len(), "container initialization produced explicit overflow items");
        }
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Container registry poisoned"))?;
        let id = inner.next_id.max(1);
        inner.next_id = id.checked_add(1).context("Container id space exhausted")?;
        let state = ContainerState {
            id,
            entity_id: None,
            object_name: Arc::from(object_name),
            parameters: parameters_from_wire(&wire_store_data)?,
            position,
            bag,
            initialized: true,
            treasure_seed,
            opened_by: BTreeSet::new(),
            age_items_timer: Default::default(),
            age_settings: None,
            open_frame_index,
            auto_close_cooldown_seconds,
            auto_close_remaining_seconds: 0.0,
            craft: ContainerCraftState { recipe: None, progress: 0.0, active: false },
            recipe_group: recipe_group.filter(|value| !value.trim().is_empty()).map(Arc::from),
            input_nodes,
            output_nodes,
            input_wire_nodes: vec![WireNodeState::default(); input_nodes],
            output_wire_nodes: vec![WireNodeState::default(); output_nodes],
            wire_store_data,
            wire_first_net_state,
            revision: 1,
            unique_id: None,
            script_storage: None,
        };
        let mut state = state;
        state.unique_id = configured_unique_id(&state.parameters);
        if let Some(unique) = state.unique_id.clone() {
            if inner.by_unique_id.contains_key(&unique) {
                tracing::warn!(object = object_name, unique_id = %unique, "duplicate container uniqueId ignored");
                state.unique_id = None;
            } else {
                inner.by_unique_id.insert(unique, id);
            }
        }
        let snapshot = snapshot(&state);
        inner.by_generated_position
            .entry((state.object_name.clone(), state.position))
            .or_default()
            .push(id);
        inner.containers.insert(id, state);
        drop(inner);
        if persist { self.persist()?; }
        Ok(ContainerCreateResult { container: snapshot, overflow })
    }
}

fn parameters_from_wire(store: &[u8]) -> Result<JsonValue> {
    if store.is_empty() { return Ok(serde_json::json!({})); }
    let mut reader = DataReader::new(store);
    reader.read_string().context("read Container Object name")?;
    let parameters = reader.read_json().context("read Container Object parameters")?;
    if !parameters.is_object() { bail!("Container Object parameters must be an object"); }
    Ok(parameters)
}

/// Vanilla Object::configValue checks instance parameters before ObjectConfig.
pub(crate) fn resolve_age_config(root: &crate::root::RustRoot, object: &str, parameters: &JsonValue) -> Result<(f64, f64)> {
    let resolved = root.object_database().resolve_config(object, parameters.clone())?;
    let number = |key: &str, default: f64| -> Result<f64> {
        match generated_value(&resolved, key) {
            None => Ok(default),
            Some(value) => value.as_f64().with_context(|| format!("Container '{object}' {key} must be numeric")),
        }
    };
    Ok((number("ageItemsEvery", 10.0)?, number("itemAgeMultiplier", 1.0)?))
}

pub(crate) fn cached_age_config(root: &crate::root::RustRoot, cache: &mut BTreeMap<String, (f64, f64)>, object: &str, parameters: &JsonValue) -> Result<(f64, f64)> {
    // Missing and explicit null remain distinct: configValue rejects a null
    // number rather than silently applying a previously cached default.
    let mut overrides = serde_json::Map::new();
    for key in ["ageItemsEvery", "itemAgeMultiplier"] {
        if let Some(value) = parameters.get(key) { overrides.insert(key.to_owned(), value.clone()); }
    }
    let key = serde_json::to_string(&(object, overrides))?;
    if let Some(config) = cache.get(&key) { return Ok(*config); }
    let config = resolve_age_config(root, object, parameters)?;
    cache.insert(key, config);
    Ok(config)
}

fn generated_value<'a>(resolved: &'a ResolvedItemConfig, key: &str) -> Option<&'a JsonValue> {
    resolved.parameters.get(key).or_else(|| resolved.config.get(key))
}

fn generated_usize_value(resolved: &ResolvedItemConfig, key: &str) -> Result<Option<usize>> {
    generated_u64_value(resolved, key)?.map(usize::try_from).transpose()
        .with_context(|| format!("generated Container {key} does not fit usize"))
}

fn generated_u64_value(resolved: &ResolvedItemConfig, key: &str) -> Result<Option<u64>> {
    match generated_value(resolved, key) {
        None | Some(JsonValue::Null) => Ok(None),
        // Json::toUInt: Vanilla stores a u64 seed as a signed number.
        Some(value) => value.as_u64().or_else(|| value.as_i64().map(|value| value as u64)).map(Some)
            .with_context(|| format!("generated Container {key} must be an integer")),
    }
}

fn generated_f32_value(resolved: &ResolvedItemConfig, key: &str) -> Result<Option<f32>> {
    match generated_value(resolved, key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => {
            let number = value.as_f64().with_context(|| format!("generated Container {key} must be numeric"))? as f32;
            if !number.is_finite() { bail!("generated Container {key} must be finite"); }
            Ok(Some(number))
        }
    }
}

fn generated_string_value(resolved: &ResolvedItemConfig, key: &str) -> Option<String> {
    generated_value(resolved, key).and_then(JsonValue::as_str)
        .filter(|value| !value.is_empty()).map(str::to_owned)
}

fn generated_array_len(resolved: &ResolvedItemConfig, key: &str) -> Result<usize> {
    match generated_value(resolved, key) {
        None | Some(JsonValue::Null) => Ok(0),
        Some(value) => value.as_array().map(Vec::len)
            .with_context(|| format!("generated Container {key} must be an array")),
    }
}

fn generated_string_array(resolved: &ResolvedItemConfig, key: &str) -> Result<Vec<String>> {
    let Some(value) = generated_value(resolved, key) else { return Ok(Vec::new()); };
    if value.is_null() { return Ok(Vec::new()); }
    value.as_array().with_context(|| format!("generated Container {key} must be an array"))?
        .iter().enumerate().map(|(index, value)| value.as_str().map(str::to_owned)
            .with_context(|| format!("generated Container {key}[{index}] must be a string"))).collect()
}

fn generated_descriptor_array(resolved: &ResolvedItemConfig, key: &str) -> Result<Vec<ItemDescriptor>> {
    let Some(value) = generated_value(resolved, key) else { return Ok(Vec::new()); };
    if value.is_null() { return Ok(Vec::new()); }
    value.as_array().with_context(|| format!("generated Container {key} must be an array"))?
        .iter().enumerate().map(|(index, value)| ItemDescriptor::parse(value)
            .with_context(|| format!("generated Container {key}[{index}] is invalid"))).collect()
}

fn snapshot(state: &ContainerState) -> ContainerSnapshot {
    ContainerSnapshot {
        id: state.id,
        entity_id: state.entity_id,
        object_name: state.object_name.to_string(),
        position: state.position,
        slots: state.bag.to_json(),
        opened_by: state.opened_by.iter().map(ToString::to_string).collect(),
        craft: state.craft.clone(),
        recipe_group: state.recipe_group.as_deref().map(str::to_owned),
        wire_backed: !state.wire_store_data.is_empty() && !state.wire_first_net_state.is_empty(),
        revision: state.revision,
    }
}

fn parse_state(value: &JsonValue, items: &ItemDatabase) -> Result<ContainerState> {
    let object = value.as_object().context("Container state must be an object")?;
    let id = object.get("id").and_then(JsonValue::as_u64).context("Container.id must be u64")?;
    let entity_id = object.get("entityId").and_then(JsonValue::as_i64)
        .map(i32::try_from).transpose().context("Container.entityId does not fit i32")?;
    if entity_id.is_some_and(|value| value <= 0) { bail!("Container.entityId must be positive"); }
    let object_name = object.get("objectName").and_then(JsonValue::as_str).context("Container.objectName must be string")?;
    let position = object.get("position").and_then(JsonValue::as_array).context("Container.position must be array")?;
    if position.len() != 2 { bail!("Container.position must contain two integers"); }
    let position = [
        i32::try_from(position[0].as_i64().context("Container.position[0] must be integer")?).context("Container.position[0] does not fit i32")?,
        i32::try_from(position[1].as_i64().context("Container.position[1] must be integer")?).context("Container.position[1] does not fit i32")?,
    ];
    let bag = ItemBag::from_json(object.get("itemBag").context("Container.itemBag is missing")?, items)?;
    let initialized = object.get("initialized").and_then(JsonValue::as_bool).unwrap_or(true);
    let treasure_seed = object.get("treasureSeed").and_then(|seed| seed.as_u64().or_else(|| seed.as_i64().map(|seed| seed as u64))).unwrap_or(0);
    let open_frame_index = object.get("openFrameIndex").and_then(JsonValue::as_i64).unwrap_or(2);
    if open_frame_index < 0 { bail!("Container.openFrameIndex must be non-negative"); }
    let auto_close_cooldown_seconds = object.get("autoCloseCooldownSeconds").and_then(JsonValue::as_f64).unwrap_or(0.5) as f32;
    if !auto_close_cooldown_seconds.is_finite() || auto_close_cooldown_seconds < 0.0 {
        bail!("Container.autoCloseCooldownSeconds must be finite and non-negative");
    }
    let craft = match object.get("craft") {
        Some(value) => {
            let craft = value.as_object().context("Container.craft must be object")?;
            ContainerCraftState {
                recipe: craft.get("recipe").map(ItemDescriptor::parse).transpose()?.filter(|value| !value.is_empty()),
                progress: craft.get("progress").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32,
                active: craft.get("active").and_then(JsonValue::as_bool).unwrap_or(false),
            }
        }
        None => ContainerCraftState { recipe: None, progress: 0.0, active: false },
    };
    if !craft.progress.is_finite() || craft.progress < 0.0 { bail!("Container.craft.progress must be finite and non-negative"); }
    let recipe_group = object.get("recipeGroup").and_then(JsonValue::as_str).filter(|value| !value.is_empty()).map(Arc::from);
    let input_nodes = parse_usize_field(object.get("inputNodes"), "Container.inputNodes")?.unwrap_or(0);
    let output_nodes = parse_usize_field(object.get("outputNodes"), "Container.outputNodes")?.unwrap_or(0);
    let wire_store_data = parse_byte_array(object.get("wireStoreData"), "Container.wireStoreData")?;
    let wire_first_net_state = parse_byte_array(object.get("wireFirstNetState"), "Container.wireFirstNetState")?;
    let revision = object.get("revision").and_then(JsonValue::as_u64).unwrap_or(0);
    let parameters = match object.get("parameters") {
        Some(parameters) if parameters.is_object() => parameters.clone(),
        Some(_) => bail!("Container.parameters must be an object"),
        None => parameters_from_wire(&wire_store_data)?,
    };
    let unique_id = match object.get("uniqueId") {
        Some(JsonValue::String(unique)) => Some(Arc::from(unique.as_str())),
        Some(JsonValue::Null) | None => configured_unique_id(&parameters),
        Some(_) => bail!("Container.uniqueId must be a string or null"),
    };
    let script_storage = object.get("scriptStorage").filter(|value| !value.is_null()).cloned();
    Ok(ContainerState {
        id, entity_id, object_name: Arc::from(object_name),
        parameters,
        position, bag, initialized, treasure_seed,
        opened_by: BTreeSet::new(), open_frame_index, auto_close_cooldown_seconds,
        age_items_timer: object.get("ageItemsTimer").and_then(|timer| serde_json::from_value(timer.clone()).ok()).unwrap_or_default(),
        age_settings: None,
        auto_close_remaining_seconds: 0.0, craft, recipe_group, input_nodes, output_nodes,
        input_wire_nodes: parse_wire_nodes(object.get("inputWireNodes"), input_nodes)?,
        output_wire_nodes: parse_wire_nodes(object.get("outputWireNodes"), output_nodes)?,
        wire_store_data, wire_first_net_state, revision, unique_id, script_storage,
    })
}

/// Stores written before containers kept their wires have none.
fn parse_wire_nodes(value: Option<&JsonValue>, count: usize) -> Result<Vec<WireNodeState>> {
    match value {
        Some(nodes) => serde_json::from_value(nodes.clone()).context("Container wire nodes"),
        None => Ok(vec![WireNodeState::default(); count]),
    }
}

/// `Object::init`: a configured `uniqueId` parameter becomes the entity's.
fn configured_unique_id(parameters: &JsonValue) -> Option<Arc<str>> {
    parameters.get("uniqueId").and_then(JsonValue::as_str).filter(|value| !value.is_empty()).map(Arc::from)
}

fn precise_recipe(recipes: &[Arc<ItemRecipe>], state: &ContainerState) -> Result<Option<Arc<ItemRecipe>>> {
    let Some(group) = state.recipe_group.as_deref() else { return Ok(None); };
    if state.bag.size() < 1 { return Ok(None); }
    let material_slots = &state.bag.slots()[..state.bag.size() - 1];
    let mut candidates = recipes.iter().filter(|recipe| recipe.groups.contains(group));
    Ok(candidates.find(|recipe| precise_material_match(recipe, material_slots)).cloned())
}

fn precise_material_match(recipe: &ItemRecipe, slots: &[Option<ItemStack>]) -> bool {
    let present = slots.iter().flatten().map(ItemStack::descriptor).collect::<Vec<_>>();
    if present.len() != recipe.inputs.len() { return false; }
    let mut matched = vec![false; present.len()];
    'inputs: for required in &recipe.inputs {
        for (index, candidate) in present.iter().enumerate() {
            if !matched[index]
                && required.matches(candidate, recipe.match_input_parameters)
                && required.count() == candidate.count()
            {
                matched[index] = true;
                continue 'inputs;
            }
        }
        return false;
    }
    true
}

fn container_delta(state: &ContainerState) -> Result<Vec<u8>> {
    let mut writer = DataWriter::new();
    writer.write_bool(false);
    // opened, crafting, craftingProgress, itemsNetState. Emit all four so an
    // interaction/craft mutation cannot leave dependent client UI state stale.
    let base = state.item_net_element_index().saturating_sub(3);
    write_group_index(&mut writer, base);
    writer.write_vlq_i64(if state.opened_by.is_empty() { 0 } else { state.open_frame_index });
    write_group_index(&mut writer, base + 1);
    writer.write_bool(state.craft.active);
    write_group_index(&mut writer, base + 2);
    writer.write_f32(state.craft.progress.clamp(0.0, 1.0));
    write_group_index(&mut writer, base + 3);
    let mut bag_writer = DataWriter::new();
    write_item_bag(&mut bag_writer, &state.bag)?;
    writer.write_bytes(&bag_writer.into_inner());
    writer.write_vlq_u64(0);
    Ok(writer.into_inner())
}

fn write_item_bag(writer: &mut DataWriter, bag: &ItemBag) -> Result<()> {
    writer.write_vlq_u64(u64::try_from(bag.size()).context("container bag size does not fit u64")?);
    let set_size = bag.slots().iter().rposition(Option::is_some).map_or(0, |index| index + 1);
    writer.write_vlq_u64(u64::try_from(set_size).context("container populated bag size does not fit u64")?);
    for slot in &bag.slots()[..set_size] {
        match slot {
            Some(item) => item.descriptor().write(writer)?,
            None => ItemDescriptor::empty().write(writer)?,
        }
    }
    Ok(())
}

fn write_group_index(writer: &mut DataWriter, zero_based: u64) { writer.write_vlq_u64(zero_based + 1); }

fn choose_treasure_pool<'a>(pools: &'a [String], seed: u64) -> Option<&'a str> {
    if pools.is_empty() { return None; }
    Some(pools[(splitmix64(seed) as usize) % pools.len()].as_str())
}

fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

fn parse_descriptor_arg(args: &[JsonValue], index: usize, context: &str) -> Result<ItemDescriptor> {
    ItemDescriptor::parse(args.get(index).with_context(|| format!("{context} is missing argument {index}"))?)
        .with_context(|| format!("parse {context} item descriptor"))
}

fn parse_usize_arg(args: &[JsonValue], index: usize, context: &str) -> Result<usize> {
    usize::try_from(parse_u64_arg(args, index, context)?).with_context(|| format!("{context} does not fit usize"))
}

/// ContainerObject::receiveMessage reads slots and counts with Json::toUInt:
/// a signed integer is cast (the stock client sends NPos for "take all",
/// which a Star Json int stores as -1) and a float is truncated.
fn parse_u64_arg(args: &[JsonValue], index: usize, context: &str) -> Result<u64> {
    let value = args.get(index).with_context(|| format!("{context} is missing"))?;
    crate::assets::star_json::star_uint_cast(value).with_context(|| format!("{context} must be a number"))
}

fn parse_usize_field(value: Option<&JsonValue>, context: &str) -> Result<Option<usize>> {
    value.map(|value| value.as_u64().with_context(|| format!("{context} must be a non-negative integer"))
        .and_then(|value| usize::try_from(value).with_context(|| format!("{context} does not fit usize")))).transpose()
}

fn parse_byte_array(value: Option<&JsonValue>, context: &str) -> Result<Vec<u8>> {
    let Some(values) = value.and_then(JsonValue::as_array) else { return Ok(Vec::new()); };
    values.iter().enumerate().map(|(index, value)| {
        let byte = value.as_u64().with_context(|| format!("{context}[{index}] must be an integer"))?;
        u8::try_from(byte).with_context(|| format!("{context}[{index}] exceeds u8"))
    }).collect()
}

#[cfg(test)]
mod message_arg_tests {
    use super::parse_u64_arg;
    use serde_json::json;

    #[test]
    fn take_all_count_from_stock_client_is_npos() {
        // UniverseClient takeItems(slot) sends {slot, NPos}; Star Json keeps
        // it as the signed int -1, which toUInt casts back to NPos.
        let args = [json!(0), json!(-1)];
        assert_eq!(parse_u64_arg(&args, 1, "takeItems count").unwrap(), u64::MAX);
        assert_eq!(parse_u64_arg(&args, 0, "takeItems slot").unwrap(), 0);
        assert_eq!(parse_u64_arg(&[json!(3.9)], 0, "slot").unwrap(), 3);
        assert!(parse_u64_arg(&[json!("1")], 0, "slot").is_err());
        assert!(parse_u64_arg(&[], 0, "slot").is_err());
    }
}
