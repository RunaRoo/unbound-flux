//! Persistent generic Object and FarmableObject authority.
//!
//! Flux retains the exact Object netStore/firstNetState supplied by the stock
//! client while owning placement metadata, support anchors, FarmableObject
//! growth, harvest drops and crash-safe disk state.  The wire delta layout is
//! the bundled Vanilla Object NetElement group: interactive at element 2 and
//! image keys at element 9.

use crate::{
    assets::{image_metadata, AssetDatabase, AssetReference},
    entity::{
        farming::{
            enter_stage as enter_farming_stage, immersion_sample_due, random_stage_duration,
            record_immersion_sample, splitmix64,
        },
        BaseObjectRuntime, EntityInteractionAction, EntityModApiDescriptor, EntityModCallback,
        FarmableAdvanceCandidate, FarmableConfigSpec, FarmableState,
        ObjectAnchor, ObjectAnimationRuntime, VanillaInteractAction, compile_farmable_state,
    },
    game::TilePos,
    item::{ObjectDatabase, ResolvedItemConfig, TreasureDatabase},
    network::protocol::data_stream::DataWriter,
    root::{GameplayDatabases, ItemDescriptor},
    world::tile_protocol::{TileDamage, TileDamageType, TileLayer},
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};

const MAX_OBJECTS: usize = 1_000_000;
const OBJECT_INTERACTIVE_ELEMENT: u64 = 2;
const OBJECT_HEALTH_ELEMENT: u64 = 7;
const OBJECT_IMAGE_KEYS_ELEMENT: u64 = 9;
const OBJECT_SOUND_EFFECT_ENABLED_ELEMENT: u64 = 10;
const OBJECT_LIGHT_COLOR_ELEMENT: u64 = 11;


#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ObjectAuthorityKind {
    Generic,
    Farmable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectOrientationAuthority {
    pub spaces: Vec<[i32; 2]>,
    pub anchors: Vec<ObjectAnchor>,
    pub anchor_any: bool,
}

/// One fully compiled `ObjectConfig::orientations` entry used while selecting
/// the authoritative placement orientation.  This is intentionally transient:
/// persisted Object state stores only the orientation that Vanilla selected.
#[derive(Debug, Clone)]
pub struct ObjectPlacementOrientation {
    pub index: usize,
    /// `None` matches Vanilla orientations with no explicit `direction`.
    /// `Some(0)` is Left and `Some(1)` is Right.
    pub direction_affinity: Option<u8>,
    pub orientation: ObjectOrientationAuthority,
    pub material_spaces: Vec<([i32; 2], u16)>,
    pub animation: ObjectAnimationRuntime,
}

/// Direct Rust representation of Vanilla `ObjectConfig::tileDamageParameters`.
/// These values are persisted with the Object so restart/offline loading does
/// not need to guess which damage table produced the live instance.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectTileDamageParameters {
    pub damage_factors: [f32; 7],
    pub recovery_per_second: f32,
    pub maximum_effect_time: f32,
    pub total_health: f32,
    pub required_harvest_level: u32,
}

impl Default for ObjectTileDamageParameters {
    fn default() -> Self {
        Self {
            damage_factors: [0.0; 7],
            recovery_per_second: 0.0,
            maximum_effect_time: 0.0,
            total_health: 1.0,
            required_harvest_level: 1,
        }
    }
}

/// `EntityTileDamageStatus` semantic state.  The stock client receives the
/// healthy initial NetElement state from its SpawnEntity payload; Flux owns
/// subsequent authority and destruction even while cracking-animation delta
/// qualification remains a separate network milestone.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectTileDamageState {
    pub damage_percentage: f32,
    pub damage_effect_time_factor: f32,
    pub harvested: bool,
    pub damage_type: TileDamageType,
}

impl Default for ObjectTileDamageState {
    fn default() -> Self {
        Self {
            damage_percentage: 0.0,
            damage_effect_time_factor: 0.0,
            harvested: false,
            damage_type: TileDamageType::Protected,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ObjectTileDamageResult {
    pub changed: bool,
    pub broken: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectState {
    pub id: u64,
    #[serde(skip, default)]
    pub entity_id: Option<i32>,
    pub object_name: Arc<str>,
    pub parameters: JsonValue,
    pub position: [i32; 2],
    pub kind: ObjectAuthorityKind,
    pub orientation: ObjectOrientationAuthority,
    pub material_spaces: Vec<([i32; 2], u16)>,
    pub interactive: bool,
    pub image_keys: BTreeMap<Arc<str>, Arc<str>>,
    /// Config-derived `Object::update` / interaction / ModAPI metadata. Vanilla
    /// reconstructs this from ObjectConfig rather than storing it on disk.
    #[serde(skip, default)]
    pub base_runtime: BaseObjectRuntime,
    /// Master `Object::init()` resolves the selected color key into the
    /// configured light color. Stored as Vanilla Color::toRgbaF channels.
    #[serde(default)]
    pub light_source_color: [f32; 4],
    pub unique_id: Option<Arc<str>>,
    /// Vanilla `ObjectConfig::rooting`. When true, current orientation anchors
    /// are registered as ServerTile::rootSource entries.
    #[serde(default)]
    pub rooting: bool,
    pub unbreakable: bool,
    #[serde(default)]
    pub tile_damage_parameters: ObjectTileDamageParameters,
    /// Vanilla Object diskStore does not persist EntityTileDamageStatus;
    /// partial cracking resets when the entity is reconstructed.
    #[serde(skip, default)]
    pub tile_damage_state: ObjectTileDamageState,
    pub smash_on_break: bool,
    pub has_object_item: bool,
    pub retain_object_parameters_in_item: bool,
    pub break_drop_pool: Option<Arc<str>>,
    pub smash_drop_pool: Option<Arc<str>>,
    pub break_drop_options: Vec<Vec<ItemDescriptor>>,
    pub smash_drop_options: Vec<Vec<ItemDescriptor>>,
    pub farmable: Option<FarmableState>,
    pub wire_store_data: Vec<u8>,
    pub wire_first_net_state: Vec<u8>,
    pub revision: u64,
    /// Object Lua `storage` (Vanilla diskStore `scriptStorage`).
    #[serde(default, skip_serializing_if = "JsonValue::is_null")]
    pub script_storage: JsonValue,
    /// Vanilla diskStore `inputWireNodes` / `outputWireNodes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_wire_nodes: Vec<crate::world::wiring::WireNodeState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_wire_nodes: Vec<crate::world::wiring::WireNodeState>,
}

impl ObjectState {
    /// Object::destroy drops: smash/break pool, then options, then the
    /// Object item. `seed` picks the pool roll / option deterministically.
    pub fn destruction_drops(&self, treasure: &TreasureDatabase, smash: bool, threat_level: f32, seed: u64) -> Result<Vec<ItemDescriptor>> {
        let state = self;
        let use_smash = smash || state.smash_on_break;
        let pool = if use_smash { state.smash_drop_pool.as_deref() } else { state.break_drop_pool.as_deref() };
        if let Some(pool) = pool {
            return Ok(treasure.create_treasure(pool, threat_level, seed)?
                .into_iter().map(|item| item.descriptor()).collect());
        }
        let options = if use_smash { &state.smash_drop_options } else { &state.break_drop_options };
        if !options.is_empty() {
            let index = (seed as usize) % options.len();
            return Ok(options[index].clone());
        }
        if !use_smash && state.has_object_item {
            let parameters = if state.retain_object_parameters_in_item {
                let mut parameters = state.parameters.as_object().cloned().unwrap_or_default();
                parameters.remove("owner");
                JsonValue::Object(parameters)
            } else {
                JsonValue::Object(Default::default())
            };
            return Ok(vec![ItemDescriptor::new(state.object_name.as_ref(), 1, parameters)?]);
        }
        Ok(Vec::new())
    }

    /// Vanilla `Object::damageTiles` / `EntityTileDamageStatus::damage`.
    pub fn damage_tiles(&mut self, damage: TileDamage) -> Result<ObjectTileDamageResult> {
        if !damage.amount.is_finite() || damage.amount < 0.0 {
            bail!("Object TileDamage amount must be finite and non-negative");
        }
        let state = self;
        if state.unbreakable {
            return Ok(ObjectTileDamageResult { changed: false, broken: false });
        }
        let parameters = state.tile_damage_parameters;
        // Vanilla EntityTileDamageStatus does not reject zero totalHealth.
        // Preserve the same IEEE division semantics as TileDamage.
        let factor = parameters.damage_factors[damage.damage_type as usize];
        let percentage_delta = factor * damage.amount / parameters.total_health;
        let previous = state.tile_damage_state;
        state.tile_damage_state.damage_percentage =
            (state.tile_damage_state.damage_percentage + percentage_delta).min(1.0);
        state.tile_damage_state.harvested = damage.harvest_level >= parameters.required_harvest_level;
        state.tile_damage_state.damage_type = damage.damage_type;
        if percentage_delta > 0.0 {
            state.tile_damage_state.damage_effect_time_factor = parameters.maximum_effect_time;
        }
        let changed = state.tile_damage_state.damage_percentage != previous.damage_percentage
            || state.tile_damage_state.damage_effect_time_factor != previous.damage_effect_time_factor
            || state.tile_damage_state.harvested != previous.harvested
            || state.tile_damage_state.damage_type != previous.damage_type;
        let broken = state.tile_damage_state.damage_percentage >= 1.0
            && state.tile_damage_state.damage_type != TileDamageType::Protected;
        Ok(ObjectTileDamageResult { changed, broken })
    }


    /// Vanilla `EntityTileDamageStatus::recover`. Returns whether the Object
    /// still has non-zero damage after this update.
    pub fn recover_tile_damage(&mut self, dt: f32) -> Result<bool> {
        if !dt.is_finite() || dt < 0.0 { bail!("Object damage recovery dt must be finite and non-negative"); }
        let state = self;
        let parameters = state.tile_damage_parameters;
        let damage = &mut state.tile_damage_state;
        let dead = damage.damage_percentage >= 1.0 && damage.damage_type != TileDamageType::Protected;
        if damage.damage_percentage <= 0.0 || dead {
            return Ok(damage.damage_percentage > 0.0);
        }
        let previous = *damage;
        damage.damage_percentage -= parameters.recovery_per_second * dt / parameters.total_health;
        damage.damage_effect_time_factor -= dt;
        if damage.damage_percentage <= 0.0 {
            damage.damage_percentage = 0.0;
            damage.damage_effect_time_factor = 0.0;
            damage.damage_type = TileDamageType::Protected;
        }
        let changed = *damage != previous;
        let remains_damaged = damage.damage_percentage > 0.0;
        let _ = changed;
        Ok(remains_damaged)
    }

    pub fn occupied_tiles(&self) -> impl Iterator<Item = TilePos> + '_ {
        self.orientation.spaces.iter().map(|space| {
            TilePos::new(self.position[0].saturating_add(space[0]), self.position[1].saturating_add(space[1]))
        })
    }

    pub fn root_tiles(&self) -> impl Iterator<Item = TilePos> + '_ {
        self.orientation.anchors.iter().filter(move |_| self.rooting).map(|anchor| {
            TilePos::new(
                self.position[0].saturating_add(anchor.position[0]),
                self.position[1].saturating_add(anchor.position[1]),
            )
        })
    }

    pub fn anchor_tiles(&self) -> impl Iterator<Item = (TilePos, &ObjectAnchor)> + '_ {
        self.orientation.anchors.iter().map(|anchor| (
            TilePos::new(
                self.position[0].saturating_add(anchor.position[0]),
                self.position[1].saturating_add(anchor.position[1]),
            ),
            anchor,
        ))
    }
}

#[derive(Debug, Clone)]
pub struct PersistedObjectWire {
    pub object_id: u64,
    pub entity_id: Option<i32>,
    pub position: [i32; 2],
    pub store_data: Vec<u8>,
    pub first_net_state: Vec<u8>,
}

/// One `Object::queryHit` candidate (see `ObjectService::smashable_targets`).
#[derive(Debug, Clone, Copy)]
pub struct SmashableTarget {
    pub object_id: u64,
    pub entity_id: i32,
    pub position: [i32; 2],
    pub volume: [f32; 4],
    pub health: f32,
    pub team: crate::combat::EntityDamageTeam,
}

#[derive(Debug, Clone)]
pub struct ObjectWireUpdate {
    pub entity_id: i32,
    pub delta: Vec<u8>,
}

pub type ObjectAdvanceCandidate = FarmableAdvanceCandidate;
pub type FarmableTreeTransition = crate::entity::FarmableTreeTransition;

pub struct ObjectAdvanceResult {
    pub update: Option<ObjectWireUpdate>,
    pub changed: bool,
    pub advanced_stage: bool,
    pub moisture_blocked: bool,
    pub tree_transition: Option<FarmableTreeTransition>,
}

#[derive(Debug, Clone)]
pub struct ObjectHarvestResult {
    pub drops: Vec<ItemDescriptor>,
    pub update: Option<ObjectWireUpdate>,
    pub destroy: bool,
}

#[derive(Clone)]
pub struct ObjectService {
    writeback: Arc<std::sync::OnceLock<Arc<crate::world::writeback::WriteBackStore>>>,
    staged: Arc<crate::world::writeback::StagedRegistry>,
    object_database: Arc<ObjectDatabase>,
    treasure: Arc<TreasureDatabase>,
    gameplay: Arc<GameplayDatabases>,
    assets: Arc<AssetDatabase>,
    wet_to_dry_mods: Arc<BTreeMap<u16, u16>>,
    immersion_sample_interval: f32,
    immersion_resolution: usize,
    path: Arc<PathBuf>,
    inner: Arc<Mutex<ObjectInner>>,
}

#[derive(Default)]
struct ObjectInner {
    next_id: u64,
    objects: BTreeMap<u64, ObjectState>,
    by_entity: BTreeMap<i32, u64>,
    by_unique_id: BTreeMap<Arc<str>, u64>,
    /// Fast restart/materialization lookup. Generated world population is
    /// identified by Object name + position first, then parameters are checked
    /// for exact equality inside the (normally one-element) candidate list.
    /// This preserves the old matching semantics without an O(N) registry scan
    /// for every deterministic Generation.json descriptor.
    by_generated_position: BTreeMap<(Arc<str>, [i32; 2]), Vec<u64>>,
    /// Name + position of removed Objects; see `RemovedGenerated`.
    removed_generated: RemovedGenerated,
    /// The World's Generation.json dungeon wire groups were connected once
    /// (DungeonGeneratorWorld::connectWireGroup); later wiring is the
    /// players' and must not be redone on load.
    generation_wires_connected: bool,
    animated_objects: BTreeSet<u64>,
    /// `merged_config_shared` cache: (parameters, orientation index, merge).
    merged_configs: BTreeMap<u64, (JsonValue, Option<usize>, Arc<JsonValue>)>,
    /// FarmableObject hot set. Vanilla's base Object update does not poll every
    /// Object for crop timers/immersion, and W2 support loss is event-driven by
    /// TileEntity break checks. Keeping this set avoids cloning/scanning generic
    /// Objects on the world tick.
    farmable_objects: BTreeSet<u64>,
    /// `ObjectConfig::smashable` Objects: the DamageManager queryHit targets.
    smashable_objects: BTreeSet<u64>,
}

impl ObjectService {
    pub fn new(
        object_database: Arc<ObjectDatabase>,
        treasure: Arc<TreasureDatabase>,
        gameplay: Arc<GameplayDatabases>,
        assets: Arc<AssetDatabase>,
        path: impl Into<PathBuf>,
    ) -> Result<Self> {
        Self::new_with_writeback(object_database, treasure, gameplay, assets, path, None)
    }

    pub fn new_with_writeback(
        object_database: Arc<ObjectDatabase>,
        treasure: Arc<TreasureDatabase>,
        gameplay: Arc<GameplayDatabases>,
        assets: Arc<AssetDatabase>,
        path: impl Into<PathBuf>,
        storage: Option<Arc<crate::world::writeback::WriteBackStore>>,
    ) -> Result<Self> {
        let farming = assets.read_json("/farming.config").context("read /farming.config for FarmableObject authority")?;
        let immersion_window = farming.get("immersionWindow").and_then(JsonValue::as_f64)
            .context("/farming.config.immersionWindow must be numeric")?;
        let immersion_resolution = farming.get("immersionResolution").and_then(JsonValue::as_u64)
            .context("/farming.config.immersionResolution must be a positive integer")?;
        let immersion_resolution = usize::try_from(immersion_resolution).context("immersionResolution exceeds usize")?;
        if !immersion_window.is_finite() || immersion_window <= 0.0 || immersion_resolution == 0 {
            bail!("FarmableObject immersion window and resolution must be positive");
        }
        let immersion_sample_interval = (immersion_window / immersion_resolution as f64) as f32;
        let mut wet_to_dry_mods = BTreeMap::new();
        for (wet, dry) in farming.get("wetToDryMods").and_then(JsonValue::as_object)
            .context("/farming.config.wetToDryMods must be an object")?
        {
            let dry = dry.as_str().with_context(|| format!("wetToDryMods.{wet} must be a mod name"))?;
            let wet_id = gameplay.mod_id(wet).with_context(|| format!("wetToDryMods references unknown wet mod '{wet}'"))?;
            let dry_id = gameplay.mod_id(dry).with_context(|| format!("wetToDryMods references unknown dry mod '{dry}'"))?;
            wet_to_dry_mods.insert(wet_id, dry_id);
        }
        let service = Self {
            writeback: Arc::new(std::sync::OnceLock::new()),
            staged: Arc::default(),
            object_database,
            treasure,
            gameplay,
            assets,
            wet_to_dry_mods: Arc::new(wet_to_dry_mods),
            immersion_sample_interval,
            immersion_resolution,
            path: Arc::new(path.into()),
            inner: Arc::new(Mutex::new(ObjectInner { next_id: 1, ..ObjectInner::default() })),
        };
        if let Some(storage) = storage {
            service.writeback.set(storage).map_err(|_| anyhow::anyhow!("storage already configured"))?;
        }
        service.load()?;
        Ok(service)
    }

    pub fn placement_orientations(&self, resolved: &ResolvedItemConfig) -> Result<Vec<ObjectPlacementOrientation>> {
        compile_object_placement_orientations(resolved, self.gameplay.as_ref(), self.assets.as_ref())
    }

    /// Server-side `ObjectDatabase::createForPlacement` path used by natural
    /// biome and dungeon population. Unlike player placement there is no
    /// client `SpawnEntity` packet to lend us an Object NetElement baseline,
    /// so Flux constructs the canonical Vanilla full state itself.
    ///
    /// The initial r1 admission deliberately accepts the overwhelmingly common
    /// static/Farmable Object form (including stock crops). Objects with a
    /// NetworkedAnimator `animation` config remain explicit generated
    /// descriptors until that config-dependent NetElement group is emitted.
    pub fn create_generated_object(
        &self,
        resolved: &ResolvedItemConfig,
        position: [i32; 2],
        direction: u8,
        selected_orientation_index: usize,
    ) -> Result<u64> {
        if direction > 1 {
            bail!("generated Object direction enum is outside Vanilla Direction: {direction}");
        }
        let orientations = compile_object_placement_orientations(
            resolved,
            self.gameplay.as_ref(),
            self.assets.as_ref(),
        )?;
        let selected = orientations.get(selected_orientation_index)
            .with_context(|| format!("generated Object orientation index {selected_orientation_index} exceeds configured orientations"))?;
        let animator = object_animator(resolved, self.assets.as_ref(), direction == 0)?;
        let unique_id = generated_unique_id(resolved);
        let (store_data, first_net_state) = build_generated_object_wire(
            resolved,
            position,
            direction,
            selected,
            None,
            animator.as_ref(),
            unique_id.clone(),
        )?;
        self.create_wire_object(
            resolved,
            position,
            selected.material_spaces.clone(),
            unique_id,
            false,
            store_data,
            first_net_state,
            selected_orientation_index,
        )
    }

    /// Same construction path as `create_generated_object`, but intentionally
    /// leaves disk persistence to the caller. World population materialization
    /// can create thousands of deterministic Objects at once; serializing and
    /// atomically replacing the complete Object store after each insertion is
    /// quadratic work and stalls the joining client. The generation manifest is
    /// the crash-safe source of truth until the caller performs one final flush.
    pub fn create_generated_object_batched(
        &self,
        resolved: &ResolvedItemConfig,
        position: [i32; 2],
        direction: u8,
        selected_orientation_index: usize,
    ) -> Result<u64> {
        if direction > 1 {
            bail!("generated Object direction enum is outside Vanilla Direction: {direction}");
        }
        let orientations = compile_object_placement_orientations(
            resolved,
            self.gameplay.as_ref(),
            self.assets.as_ref(),
        )?;
        let selected = orientations.get(selected_orientation_index)
            .with_context(|| format!("generated Object orientation index {selected_orientation_index} exceeds configured orientations"))?;
        let animator = object_animator(resolved, self.assets.as_ref(), direction == 0)?;
        let unique_id = generated_unique_id(resolved);
        let (store_data, first_net_state) = build_generated_object_wire(
            resolved,
            position,
            direction,
            selected,
            None,
            animator.as_ref(),
            unique_id.clone(),
        )?;
        self.create_wire_object_impl(
            resolved,
            position,
            selected.material_spaces.clone(),
            unique_id,
            false,
            store_data,
            first_net_state,
            selected_orientation_index,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_wire_object(
        &self,
        resolved: &ResolvedItemConfig,
        position: [i32; 2],
        client_material_spaces: Vec<([i32; 2], u16)>,
        unique_id: Option<Arc<str>>,
        initial_interactive: bool,
        store_data: Vec<u8>,
        first_net_state: Vec<u8>,
        selected_orientation_index: usize,
    ) -> Result<u64> {
        self.create_wire_object_impl(
            resolved,
            position,
            client_material_spaces,
            unique_id,
            initial_interactive,
            store_data,
            first_net_state,
            selected_orientation_index,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn create_wire_object_impl(
        &self,
        resolved: &ResolvedItemConfig,
        position: [i32; 2],
        client_material_spaces: Vec<([i32; 2], u16)>,
        unique_id: Option<Arc<str>>,
        initial_interactive: bool,
        store_data: Vec<u8>,
        first_net_state: Vec<u8>,
        selected_orientation_index: usize,
        persist: bool,
    ) -> Result<u64> {
        if store_data.is_empty() || first_net_state.is_empty() {
            bail!("wire-backed Object requires netStore and firstNetState bytes");
        }
        let mut state = compile_object_state(
            resolved,
            self.gameplay.as_ref(),
            self.assets.as_ref(),
            position,
            client_material_spaces,
            unique_id,
            initial_interactive,
            store_data,
            first_net_state,
            selected_orientation_index,
            self.immersion_resolution,
            self.immersion_sample_interval,
        )?;
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        if inner.objects.len() >= MAX_OBJECTS {
            bail!("Object registry exceeds one-million-object safety limit");
        }
        if let Some(unique_id) = state.unique_id.as_ref() {
            if inner.by_unique_id.contains_key(unique_id) {
                bail!("duplicate live Object uniqueId '{unique_id}'");
            }
        }
        let id = inner.next_id.max(1);
        inner.next_id = id.checked_add(1).context("Object id space exhausted")?;
        state.id = id;
        if let Some(farmable) = state.farmable.as_mut() {
            farmable.immersion_timer = staggered_immersion_timer(id, self.immersion_sample_interval);
        }
        if let Some(unique_id) = state.unique_id.clone() {
            inner.by_unique_id.insert(unique_id, id);
        }
        inner.by_generated_position
            .entry((state.object_name.clone(), state.position))
            .or_default()
            .push(id);
        inner.animated_objects.insert(id);
        if state.farmable.is_some() { inner.farmable_objects.insert(id); }
        if state.base_runtime.combat.smashable { inner.smashable_objects.insert(id); }
        inner.objects.insert(id, state);
        drop(inner);
        if persist { self.persist()?; }
        Ok(id)
    }

    pub fn remove(&self, id: u64) -> Result<Option<ObjectState>> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let Some(state) = inner.objects.remove(&id) else { return Ok(None); };
        inner.animated_objects.remove(&id);
        inner.farmable_objects.remove(&id);
        inner.smashable_objects.remove(&id);
        let generated_key = (state.object_name.clone(), state.position);
        let remove_generated_key = if let Some(ids) = inner.by_generated_position.get_mut(&generated_key) {
            ids.retain(|candidate| *candidate != id);
            ids.is_empty()
        } else { false };
        if remove_generated_key { inner.by_generated_position.remove(&generated_key); }
        inner.removed_generated.insert(generated_key);
        if let Some(entity_id) = state.entity_id { inner.by_entity.remove(&entity_id); }
        if let Some(unique_id) = state.unique_id.as_ref() { inner.by_unique_id.remove(unique_id); }
        drop(inner);
        self.persist()?;
        Ok(Some(state))
    }

    pub fn get(&self, id: u64) -> Option<ObjectState> {
        self.inner.lock().ok()?.objects.get(&id).cloned()
    }

    pub fn object_for_entity(&self, entity_id: i32) -> Option<u64> {
        self.inner.lock().ok()?.by_entity.get(&entity_id).copied()
    }

    pub fn object_for_unique_id(&self, unique_id: &str) -> Option<u64> {
        self.inner.lock().ok()?.by_unique_id.get(unique_id).copied()
    }

    /// Locate a previously materialized generation Object on restart. Generated
    /// population is deterministic, so position/name/parameters form a stable
    /// identity without injecting a non-Vanilla `uniqueId` into the Object.
    /// A Generation.json Object removed earlier must not be materialized again.
    pub fn removed_generated(&self, object_name: &str, position: [i32; 2]) -> bool {
        self.inner.lock().is_ok_and(|inner| inner.removed_generated.contains(&(Arc::<str>::from(object_name), position)))
    }

    /// Drops tombstones that match no Generation.json descriptor any more
    /// (Objects the player placed and removed), keeping the file bounded.
    pub fn retain_removed_generated(&self, keep: impl Fn(&str, [i32; 2]) -> bool) -> Result<()> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let before = inner.removed_generated.len();
        inner.removed_generated.retain(|(name, position)| keep(name, *position));
        let changed = inner.removed_generated.len() != before;
        drop(inner);
        if changed { self.persist()?; }
        Ok(())
    }

    pub fn generation_wires_connected(&self) -> bool {
        self.inner.lock().is_ok_and(|inner| inner.generation_wires_connected)
    }

    pub fn set_generation_wires_connected(&self) -> Result<()> {
        self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?.generation_wires_connected = true;
        self.persist()
    }

    pub fn find_generated_match(
        &self,
        object_name: &str,
        parameters: &JsonValue,
        position: [i32; 2],
    ) -> Option<u64> {
        let inner = self.inner.lock().ok()?;
        let key = (Arc::<str>::from(object_name), position);
        inner.by_generated_position.get(&key)?.iter().copied().find(|id| {
            inner.objects.get(id).is_some_and(|state| state.parameters == *parameters)
        })
    }

    pub fn list(&self) -> Vec<ObjectState> {
        self.inner.lock().map(|inner| inner.objects.values().cloned().collect()).unwrap_or_default()
    }

    pub fn persisted_wire_objects(&self) -> Vec<PersistedObjectWire> {
        self.inner.lock().map(|inner| inner.objects.values().map(|state| PersistedObjectWire {
            object_id: state.id,
            entity_id: state.entity_id,
            position: state.position,
            store_data: state.wire_store_data.clone(),
            first_net_state: state.wire_first_net_state.clone(),
        }).collect()).unwrap_or_default()
    }

    pub fn wire_object(&self, id: u64) -> Result<PersistedObjectWire> {
        let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get(&id).with_context(|| format!("unknown Object {id}"))?;
        Ok(PersistedObjectWire {
            object_id: id,
            entity_id: state.entity_id,
            position: state.position,
            store_data: state.wire_store_data.clone(),
            first_net_state: state.wire_first_net_state.clone(),
        })
    }

    /// EntityIds are per-World-load; drop stale bindings before re-registering.
    pub fn clear_entity_bindings(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.by_entity.clear();
            for state in inner.objects.values_mut() { state.entity_id = None; }
        }
    }

    pub fn bind_entity(&self, id: u64, entity_id: i32) -> Result<()> {
        if entity_id <= 0 { bail!("server Object entity id must be positive"); }
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        if let Some(bound) = inner.by_entity.get(&entity_id).copied() {
            if bound != id { bail!("Object entity id {entity_id} is already bound to Object {bound}"); }
        }
        let previous = inner.objects.get(&id)
            .with_context(|| format!("unknown Object {id}"))?
            .entity_id;
        if previous == Some(entity_id) { return Ok(()); }
        if let Some(previous) = previous { inner.by_entity.remove(&previous); }
        let state = inner.objects.get_mut(&id).expect("Object existence checked");
        state.entity_id = Some(entity_id);
        inner.by_entity.insert(entity_id, id);
        Ok(())
    }

    /// ObjectConfig + instance parameters, as `ObjectDatabase` resolves them.
    pub fn resolved_config(&self, id: u64) -> Result<ResolvedItemConfig> {
        let state = self.get(id).with_context(|| format!("unknown Object {id}"))?;
        self.object_database.resolve_config(state.object_name.as_ref(), state.parameters.clone())
            .with_context(|| format!("resolve ObjectConfig '{}'", state.object_name))
    }

    /// Fold master state changed by Object Lua back into the persisted
    /// Object. Returns true when something that goes to disk changed.
    pub fn apply_script_state(
        &self,
        id: u64,
        interactive: bool,
        light_source_color: [f32; 4],
        parameters: Option<JsonValue>,
        unique_id: Option<Option<Arc<str>>>,
        storage: Option<JsonValue>,
    ) -> Result<bool> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let inner = &mut *inner;
        let state = inner.objects.get_mut(&id).with_context(|| format!("unknown Object {id}"))?;
        state.interactive = interactive;
        state.light_source_color = light_source_color;
        let mut persist = false;
        if let Some(parameters) = parameters {
            if state.parameters != parameters { state.parameters = parameters; persist = true; }
        }
        if let Some(unique_id) = unique_id {
            if state.unique_id != unique_id {
                if let Some(old) = state.unique_id.take() { inner.by_unique_id.remove(&old); }
                if let Some(new) = unique_id.as_ref() { inner.by_unique_id.insert(new.clone(), id); }
                state.unique_id = unique_id;
                persist = true;
            }
        }
        if let Some(storage) = storage {
            if state.script_storage != storage { state.script_storage = storage; persist = true; }
        }
        Ok(persist)
    }

    /// Image keys and material spaces without cloning the whole Object.
    pub fn render_state(&self, id: u64) -> Option<(BTreeMap<Arc<str>, Arc<str>>, Vec<([i32; 2], u16)>)> {
        let inner = self.inner.lock().ok()?;
        let state = inner.objects.get(&id)?;
        Some((state.image_keys.clone(), state.material_spaces.clone()))
    }

    /// Store wire nodes. Returns true when connections changed (states alone
    /// change constantly and are written with the next flush).
    pub fn set_wire_nodes(
        &self,
        id: u64,
        inputs: Vec<crate::world::wiring::WireNodeState>,
        outputs: Vec<crate::world::wiring::WireNodeState>,
    ) -> Result<bool> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get_mut(&id).with_context(|| format!("unknown Object {id}"))?;
        let changed = crate::world::wiring::connections_differ(&state.input_wire_nodes, &inputs)
            || crate::world::wiring::connections_differ(&state.output_wire_nodes, &outputs);
        state.input_wire_nodes = inputs;
        state.output_wire_nodes = outputs;
        Ok(changed)
    }

    /// `Object::configValue` source: config, then the selected orientation,
    /// then instance parameters (later layers win).
    pub fn merged_config(&self, id: u64) -> Result<JsonValue> {
        self.merged_config_shared(id).map(|config| config.as_ref().clone())
    }

    /// `merged_config` without the copy. The merge is cached per Object and
    /// redone when its parameters or orientation change.
    pub fn merged_config_shared(&self, id: u64) -> Result<Arc<JsonValue>> {
        let (name, parameters, orientation_index) = {
            let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
            let state = inner.objects.get(&id).with_context(|| format!("unknown Object {id}"))?;
            let orientation_index = crate::item::ObjectInitialHeader::decode(&state.wire_first_net_state).ok()
                .and_then(|header| header.orientation_index);
            if let Some((cached_parameters, cached_orientation, merged)) = inner.merged_configs.get(&id) {
                if *cached_orientation == orientation_index && *cached_parameters == state.parameters { return Ok(merged.clone()); }
            }
            (state.object_name.clone(), state.parameters.clone(), orientation_index)
        };
        let resolved = self.object_database.resolve_config(name.as_ref(), parameters.clone())
            .with_context(|| format!("resolve ObjectConfig '{name}'"))?;
        let merged = Arc::new(merged_object_config(&resolved, orientation_index));
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        if inner.merged_configs.len() > inner.objects.len() + 64 {
            let inner = &mut *inner;
            inner.merged_configs.retain(|id, _| inner.objects.contains_key(id));
        }
        inner.merged_configs.insert(id, (parameters, orientation_index, merged.clone()));
        Ok(merged)
    }

    /// `Object::lightSources` without the animator lights and flicker: the
    /// `lightColor` source at the orientation's `lightPosition`.
    pub fn light_source(&self, id: u64) -> Option<crate::gameplay_lua::types::TileLightSource> {
        let (color, position) = {
            let inner = self.inner.lock().ok()?;
            let state = inner.objects.get(&id)?;
            (state.light_source_color, state.position)
        };
        // Color::isClear.
        if color[3] == 0.0 { return None; }
        let config = self.merged_config_shared(id).ok()?;
        let number = |key: &str| config.get(key).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
        let offset = config.get("lightPosition").and_then(JsonValue::as_array)
            .map(|p| [p.first().and_then(JsonValue::as_f64).unwrap_or(0.0) as f32, p.get(1).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32])
            .unwrap_or([0.0; 2]);
        // Color::toRgb bytes, then v3bToFloat(color).sum() / 3.
        let level = color[..3].iter().map(|channel| (channel.clamp(0.0, 1.0) * 255.0).round() / 255.0).sum::<f32>() / 3.0;
        Some(crate::gameplay_lua::types::TileLightSource {
            position: [position[0] as f32 + offset[0] + 0.5, position[1] as f32 + offset[1] + 0.5],
            level,
            point_light: config.get("pointLight").and_then(JsonValue::as_bool).unwrap_or(false),
            point_beam: number("pointBeam"),
            beam_angle: number("beamAngle").to_radians(),
            beam_ambience: number("beamAmbience"),
        })
    }

    /// Read one Object by its entity id without cloning it.
    pub fn with_entity<R>(&self, entity_id: i32, f: impl FnOnce(&ObjectState) -> R) -> Option<R> {
        let inner = self.inner.lock().ok()?;
        let id = inner.by_entity.get(&entity_id)?;
        inner.objects.get(id).map(f)
    }

    /// Entity id of the Object occupying `tile` (`findEntityAtTile`).
    /// `world_width` wraps x like the World geometry does.
    pub fn entity_at_tile(&self, tile: [i32; 2], world_width: i32) -> Option<i32> {
        let inner = self.inner.lock().ok()?;
        let wrap = |x: i32| if world_width > 0 { x.rem_euclid(world_width) } else { x };
        let target = [wrap(tile[0]), tile[1]];
        inner.objects.values()
            .filter(|state| state.entity_id.is_some())
            .find(|state| state.occupied_tiles().any(|space| [wrap(space.x), space.y] == target))
            .and_then(|state| state.entity_id)
    }

    /// `object.setMaterialSpaces`; returns the previous spaces.
    pub fn set_material_spaces(&self, id: u64, spaces: Vec<([i32; 2], u16)>) -> Result<Vec<([i32; 2], u16)>> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get_mut(&id).with_context(|| format!("unknown Object {id}"))?;
        Ok(std::mem::replace(&mut state.material_spaces, spaces))
    }

    pub fn wire_snapshot_delta(&self, id: u64) -> Result<Vec<u8>> {
        let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get(&id).with_context(|| format!("unknown Object {id}"))?;
        object_delta(state)
    }

    pub fn farmable_states(&self) -> Vec<ObjectState> {
        let Ok(inner) = self.inner.lock() else { return Vec::new(); };
        inner.farmable_objects.iter()
            .filter_map(|id| inner.objects.get(id).cloned())
            .collect()
    }

    /// Advance every Farmable immersion timer under one registry lock and
    /// clone only the Objects that actually need a liquid sample this tick.
    /// This replaces the old clone-all + lock-per-object hot path.
    /// Farmables whose immersion sample is due. Only Objects for which
    /// `loaded` holds update (Vanilla: Objects of unloaded sectors are not in
    /// the World).
    /// Of the Objects in `loaded`.
    pub fn due_farmable_immersion_states(&self, dt: f32, loaded: &[u64]) -> Result<Vec<ObjectState>> {
        if !dt.is_finite() || dt < 0.0 { bail!("FarmableObject immersion dt must be finite and non-negative"); }
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let mut due = Vec::new();
        for id in loaded {
            if !inner.farmable_objects.contains(id) { continue; }
            let Some(state) = inner.objects.get_mut(id) else { continue; };
            let Some(farmable) = state.farmable.as_mut() else { continue; };
            if immersion_sample_due(farmable, dt, self.immersion_sample_interval)? {
                due.push(state.clone());
            }
        }
        Ok(due)
    }

    pub fn due_farmables(&self, epoch_time: f64) -> Result<Vec<ObjectAdvanceCandidate>> {
        if !epoch_time.is_finite() { bail!("World epoch time must be finite"); }
        let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        Ok(inner.farmable_objects.iter().filter_map(|id| {
            let state = inner.objects.get(id)?;
            let farmable = state.farmable.as_ref()?;
            (!farmable.final_stage && (farmable.next_stage_time == 0.0 || epoch_time >= farmable.next_stage_time)).then(|| ObjectAdvanceCandidate {
                object_id: state.id,
                position: state.position,
                anchors: state.orientation.anchors.clone(),
                consume_soil_moisture: farmable.consume_soil_moisture && farmable.next_stage_time != 0.0,
            })
        }).collect())
    }

    pub fn advance_farmable(
        &self,
        id: u64,
        epoch_time: f64,
        moisture_available: bool,
    ) -> Result<ObjectAdvanceResult> {
        self.advance_farmable_impl(id, epoch_time, moisture_available, true)
    }

    /// World tick batching variant. Persistent stage state is still changed
    /// immediately in memory, but the caller can commit many Farmables with one
    /// Object-store write at the end of the tick.
    pub fn advance_farmable_batched(
        &self,
        id: u64,
        epoch_time: f64,
        moisture_available: bool,
    ) -> Result<ObjectAdvanceResult> {
        self.advance_farmable_impl(id, epoch_time, moisture_available, false)
    }

    fn advance_farmable_impl(
        &self,
        id: u64,
        epoch_time: f64,
        moisture_available: bool,
        persist: bool,
    ) -> Result<ObjectAdvanceResult> {
        if !epoch_time.is_finite() { bail!("World epoch time must be finite"); }
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get_mut(&id).with_context(|| format!("unknown Object {id}"))?;
        if state.farmable.is_none() { bail!("Object {id} is not FarmableObject"); }

        let initialize = state
            .farmable
            .as_ref()
            .is_some_and(|farmable| farmable.next_stage_time == 0.0);
        let mut changed = false;
        let mut advanced_stage = false;
        let mut moisture_blocked = false;
        let mut tree_transition = None;
        if initialize {
            let current_stage = state.farmable.as_ref().expect("farmable checked").stage;
            if let Some(farmable) = state.farmable.as_mut() {
                farmable.next_stage_time = epoch_time;
            }
            enter_farm_stage(state, current_stage, epoch_time, true)?;
            changed = true;
        }

        let (final_stage, due, consume_soil_moisture, current_stage, duration, last_stage) = {
            let farmable = state.farmable.as_ref().expect("farmable checked");
            (
                farmable.final_stage,
                epoch_time >= farmable.next_stage_time,
                farmable.consume_soil_moisture,
                farmable.stage,
                farmable.stages[farmable.stage].duration,
                farmable.stages.len().saturating_sub(1),
            )
        };
        if !final_stage && due {
            if consume_soil_moisture && !moisture_available {
                let delay = random_stage_duration(duration);
                state.farmable.as_mut().expect("farmable checked").next_stage_time = epoch_time + delay;
                moisture_blocked = true;
                changed = true;
            } else {
                let target_stage = current_stage.saturating_add(1).min(last_stage);
                let is_tree = state.farmable.as_ref()
                    .and_then(|farmable| farmable.stages.get(target_stage))
                    .is_some_and(|stage| stage.tree);
                if is_tree {
                    // StarFarmableObject::enterStage(tree): the World validates
                    // Plant roots/spaces before breaking the Farmable, then schedules
                    // Plant insertion two World steps later. Keep the Farmable
                    // unchanged until that immediate validation succeeds.
                    let farmable = state.farmable.as_ref().expect("farmable checked");
                    let stem_name = farmable.tree_stem_name.clone()
                        .context("FarmableObject tree stage requires stemName")?;
                    tree_transition = Some(FarmableTreeTransition {
                        object_id: state.id,
                        position: state.position,
                        stem_name,
                        stem_hue_shift: farmable.tree_stem_hue_shift,
                        foliage_name: farmable.tree_foliage_name.clone().unwrap_or_else(|| Arc::from("")),
                        foliage_hue_shift: farmable.tree_foliage_hue_shift,
                    });
                } else {
                    enter_farm_stage(state, target_stage, epoch_time, false)?;
                    advanced_stage = true;
                    changed = true;
                }
            }
        }


        let update = if changed {
            state.revision = state.revision.wrapping_add(1);
            match state.entity_id {
                Some(entity_id) => Some(ObjectWireUpdate { entity_id, delta: object_delta(state)? }),
                None => None,
            }
        } else {
            None
        };
        drop(inner);
        if changed && persist { self.persist()?; }
        Ok(ObjectAdvanceResult { update, changed, advanced_stage, moisture_blocked, tree_transition })
    }

    /// FarmableObject::enterStage(tree) resets to stage zero when the Plant
    /// cannot fit or its roots are unsupported. World owns that spatial test,
    /// so the service exposes the exact state transition rather than guessing.
    pub fn reset_farmable_after_failed_tree(&self, id: u64, epoch_time: f64) -> Result<Option<ObjectWireUpdate>> {
        if !epoch_time.is_finite() { bail!("World epoch time must be finite"); }
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get_mut(&id).with_context(|| format!("unknown Object {id}"))?;
        state.farmable.as_ref().with_context(|| format!("Object {id} is not FarmableObject"))?;
        // Invalid tree placement stays inside the current enterStage call in
        // Vanilla: newStage becomes zero while m_nextStageTime keeps the prior
        // schedule.  Do not restart the clock at `epoch_time` here.
        enter_farm_stage(state, 0, epoch_time, false)?;
        state.revision = state.revision.wrapping_add(1);
        let update = match state.entity_id {
            Some(entity_id) => Some(ObjectWireUpdate { entity_id, delta: object_delta(state)? }),
            None => None,
        };
        drop(inner);
        self.persist()?;
        Ok(update)
    }

    pub fn harvest(&self, id: u64, epoch_time: f64, threat_level: f32) -> Result<ObjectHarvestResult> {
        if !epoch_time.is_finite() { bail!("World epoch time must be finite"); }
        if !threat_level.is_finite() || threat_level < 0.0 { bail!("World threat level must be finite and non-negative"); }
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get_mut(&id).with_context(|| format!("unknown Object {id}"))?;
        let stage = {
            let farmable = state.farmable.as_ref().with_context(|| format!("Object {id} is not FarmableObject"))?;
            farmable.stages.get(farmable.stage).context("FarmableObject stage disappeared")?.clone()
        };
        let Some(pool) = stage.harvest_pool.as_deref() else {
            return Ok(ObjectHarvestResult { drops: Vec::new(), update: None, destroy: false });
        };
        // StarFarmableObject::harvest calls the unseeded TreasureDatabase
        // overload, which draws one seed from Star::Random for each harvest.
        let drops = self.treasure.create_treasure_random(pool, threat_level)?
            .into_iter().map(|item| item.descriptor()).collect::<Vec<_>>();
        if let Some(reset) = stage.reset_to_stage {
            let last_stage = state.farmable.as_ref().expect("farmable checked").stages.len().saturating_sub(1);
            let last_stage_i32 = i32::try_from(last_stage).context("FarmableObject stages length exceeds i32")?;
            let reset = reset.clamp(0, last_stage_i32) as usize;
            state.farmable.as_mut().expect("farmable checked").next_stage_time = epoch_time;
            enter_farm_stage(state, reset, epoch_time, true)?;
            state.revision = state.revision.wrapping_add(1);
            let update = match state.entity_id {
                Some(entity_id) => Some(ObjectWireUpdate { entity_id, delta: object_delta(state)? }),
                None => None,
            };
            drop(inner);
            self.persist()?;
            Ok(ObjectHarvestResult { drops, update, destroy: false })
        } else {
            drop(inner);
            Ok(ObjectHarvestResult { drops, update: None, destroy: true })
        }
    }

    pub fn destruction_drops(&self, id: u64, smash: bool, threat_level: f32) -> Result<Vec<ItemDescriptor>> {
        let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get(&id).with_context(|| format!("unknown Object {id}"))?;
        state.destruction_drops(&self.treasure, smash, threat_level, splitmix64(id ^ state.revision))
    }

    /// Vanilla `Object::damageTiles` / `EntityTileDamageStatus::damage`.
    /// Object ignores the intersecting tile list itself; WorldServer has
    /// already resolved which TileEntity receives this damage invocation.
    pub fn damage_tiles(&self, id: u64, damage: TileDamage) -> Result<ObjectTileDamageResult> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get_mut(&id).with_context(|| format!("unknown Object {id}"))?;
        state.damage_tiles(damage)
    }

    /// `Object::applyDamage` on the master. Returns
    /// None when the Object is not smashable or already at zero health, else
    /// the result plus the `m_health` delta for clients.
    pub fn apply_damage(&self, id: u64, damage: f32) -> Result<Option<(crate::entity::object_runtime::ObjectDamageResult, Option<ObjectWireUpdate>)>> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get_mut(&id).with_context(|| format!("unknown Object {id}"))?;
        let Some(result) = state.base_runtime.combat.apply_damage(damage) else { return Ok(None); };
        let update = state.entity_id.map(|entity_id| ObjectWireUpdate { entity_id, delta: object_health_delta(result.health) });
        Ok(Some((result, update)))
    }

    /// Smashable, breakable Objects (`Object::queryHit` candidates), with
    /// their tile-relative `Object::volume` and current `m_health`.
    /// Only those in `loaded`.
    pub fn smashable_targets(&self, loaded: &[u64]) -> Vec<SmashableTarget> {
        let Ok(inner) = self.inner.lock() else { return Vec::new(); };
        loaded.iter().filter(|id| inner.smashable_objects.contains(id)).filter_map(|id| {
            let state = inner.objects.get(id)?;
            if state.unbreakable { return None; }
            Some(SmashableTarget {
                object_id: *id,
                entity_id: state.entity_id?,
                position: state.position,
                volume: crate::entity::object_runtime::object_volume(&state.orientation.spaces),
                health: state.base_runtime.combat.health,
                team: state.base_runtime.combat.team,
            })
        }).collect()
    }

    /// Vanilla `EntityTileDamageStatus::recover`. Returns whether the Object
    /// still has non-zero damage after this update.
    pub fn recover_tile_damage(&self, id: u64, dt: f32) -> Result<bool> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get_mut(&id).with_context(|| format!("unknown Object {id}"))?;
        state.recover_tile_damage(dt)
    }


    pub fn dry_mod_for(&self, wet_mod: u16) -> Option<u16> {
        self.wet_to_dry_mods.get(&wet_mod).copied()
    }

    /// Advance only the Farmable SlidingWindow timer.  The World must not query
    /// liquid fill until this returns true; Vanilla passes `liquidFillLevel` as
    /// a lazy callback to `SlidingWindow::update` for exactly this reason.
    pub fn farmable_immersion_sample_due(&self, id: u64, dt: f32) -> Result<bool> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get_mut(&id).with_context(|| format!("unknown Object {id}"))?;
        let farmable = state.farmable.as_mut().with_context(|| format!("Object {id} is not FarmableObject"))?;
        immersion_sample_due(farmable, dt, self.immersion_sample_interval)
    }

    /// Commit a due immersion sample and evaluate the rolling average.
    pub fn record_farmable_immersion(&self, id: u64, fill_level: f32) -> Result<bool> {
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get_mut(&id).with_context(|| format!("unknown Object {id}"))?;
        let farmable = state.farmable.as_mut().with_context(|| format!("Object {id} is not FarmableObject"))?;
        record_immersion_sample(farmable, fill_level)
    }

    /// Tick only Objects whose Vanilla base animation still needs work.
    /// One-frame Objects remain in the set until their first `frame=0` key is
    /// published, then retire from the hot set.
    /// Object::update runs for the entities of loaded sectors: the ones in `loaded`.
    pub fn tick_animations(&self, dt: f32, loaded: &[u64]) -> Result<Vec<ObjectWireUpdate>> {
        if !dt.is_finite() || dt < 0.0 { bail!("Object animation dt must be finite and non-negative"); }
        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let ids = loaded.iter().copied().filter(|id| inner.animated_objects.contains(id)).collect::<Vec<_>>();
        let mut updates = Vec::new();
        let mut retire = Vec::new();
        for id in ids {
            let Some(state) = inner.objects.get_mut(&id) else {
                retire.push(id);
                continue;
            };
            if let Some((key, value)) = state.base_runtime.tick_animation(dt, &mut state.image_keys)? {
                if let Some(entity_id) = state.entity_id {
                    // Cumulative snapshot delta (all server-owned fields),
                    // not just `frame`: the arena keeps only the latest delta
                    // for late joiners, so a partial one would drop e.g. a
                    // crop stage set earlier.
                    let _ = (key, value);
                    updates.push(ObjectWireUpdate {
                        entity_id,
                        delta: object_delta(state)?,
                    });
                }
            }
            if !state.base_runtime.animation.needs_continuous_tick()
                && state.base_runtime.animation.current_frame >= 0
            {
                retire.push(id);
            }
        }
        for id in retire { inner.animated_objects.remove(&id); }
        Ok(updates)
    }

    /// Rebuild config-derived Object runtime state on restart. Vanilla does not
    /// persist animation/interact/script configuration in Object::diskStore; it
    /// reconstructs it from ObjectConfig. Doing the same also upgrades Objects
    /// written by pre-r3 Flux stores without leaving them permanently static.
    fn rehydrate_object_runtime(&self, state: &mut ObjectState) -> Result<()> {
        let resolved = self.object_database.resolve_config(state.object_name.as_ref(), state.parameters.clone())
            .with_context(|| format!("resolve persisted ObjectConfig '{}'", state.object_name))?;
        let orientations = compile_object_placement_orientations(&resolved, self.gameplay.as_ref(), self.assets.as_ref())?;
        // Object Lua may have replaced the material spaces
        // (object.setMaterialSpaces, e.g. an open door), so fall back to the
        // orientation alone.
        let selected = orientations.iter().find(|candidate| {
            candidate.orientation == state.orientation && candidate.material_spaces == state.material_spaces
        }).or_else(|| orientations.iter().find(|candidate| candidate.orientation == state.orientation))
            .with_context(|| format!("persisted Object '{}' orientation no longer exists in ObjectConfig", state.object_name))?;

        let mod_api = compile_object_mod_api(&resolved, self.assets.as_ref(), state.object_name.as_ref())?;
        // StarObject::init always admits ObjectConfig::scripts and initializes a
        // ScriptComponent on the master. Script presence is capability metadata,
        // not an admission predicate. Flux keeps the exact script/callback
        // descriptor for the future Object ModAPI dispatcher while allowing the
        // non-script base Object state to reconstruct normally today.
        let interaction = compile_object_interaction(&resolved, state.object_name.as_ref())?;
        state.base_runtime = BaseObjectRuntime {
            animation: selected.animation.clone(),
            interaction: interaction.clone(),
            mod_api,
            // Object(): m_health.set(m_config->health) -- not persisted.
            combat: parse_object_combat(&resolved)?,
        };
        if state.kind == ObjectAuthorityKind::Generic {
            // Base Object constructor derives interactivity from a non-null
            // interactAction. Dynamic script/quest changes are not admitted yet.
            state.interactive = interaction.is_some() || object_type_interactive(&resolved);
        } else {
            // Vanilla constructs FarmableObject from current ObjectConfig first,
            // then readStoredData restores only stage/stageAlt/timestamps. Rebuild
            // stages, immersion window, moisture settings, and tree components
            // from the asset instead of trusting config-derived data from disk.
            let persisted = state.farmable.take()
                .with_context(|| format!("persisted FarmableObject '{}' is missing farmable state", state.object_name))?;
            let mut farmable = parse_farmable(
                &resolved,
                &mut state.image_keys,
                self.immersion_resolution,
                self.immersion_sample_interval,
            )?;
            if persisted.stage >= farmable.stages.len() {
                bail!(
                    "persisted FarmableObject '{}' stage {} exceeds current stages array",
                    state.object_name, persisted.stage
                );
            }
            farmable.stage = persisted.stage;
            farmable.stage_alt = persisted.stage_alt;
            farmable.stage_enter_time = persisted.stage_enter_time;
            farmable.next_stage_time = persisted.next_stage_time;
            farmable.final_stage = farmable.stage == farmable.stages.len().saturating_sub(1);
            farmable.immersion_timer = staggered_immersion_timer(state.id, self.immersion_sample_interval);
            state.image_keys.insert(Arc::from("stage"), Arc::from(farmable.stage.to_string()));
            state.image_keys.insert(Arc::from("alt"), Arc::from(farmable.stage_alt.to_string()));
            state.interactive = farmable.stages[farmable.stage].harvest_pool.is_some();
            state.farmable = Some(farmable);
        }
        Ok(())
    }

    pub fn occupied_tiles_except(&self, excluded: Option<u64>) -> BTreeSet<TilePos> {
        self.inner.lock().map(|inner| inner.objects.values()
            .filter(|state| Some(state.id) != excluded)
            .flat_map(ObjectState::occupied_tiles)
            .collect()).unwrap_or_default()
    }

    /// Save now.
    pub fn flush(&self) -> Result<()> { self.staged.save(|| self.write_registry()) }

    /// The World's periodic storage checkpoint.
    pub fn stage(&self) -> Result<()> { self.staged.stage(|| self.write_registry()) }

    /// `Object::diskStore` (with `FarmableObject::writeStoredData`) of one
    /// Object: what Vanilla keeps in a World's entity sectors.
    pub fn vanilla_disk_store(&self, id: u64) -> Result<JsonValue> {
        let state = self.get(id).with_context(|| format!("no Object {id}"))?;
        vanilla_object_disk_store(&state)
    }

    /// `Object(config, diskStore)` + `readStoredData`: rebuilds an Object
    /// from its Vanilla diskStore. The caller persists.
    pub fn restore_vanilla_disk_store(&self, store: &JsonValue) -> Result<u64> {
        let name = store.get("name").and_then(JsonValue::as_str).context("Object diskStore name")?;
        let parameters = store.get("parameters").cloned().unwrap_or_else(|| serde_json::json!({}));
        let resolved = self.object_database.resolve_config(name, parameters)
            .with_context(|| format!("resolve ObjectConfig '{name}'"))?;
        let position = json_vec2i(store.get("tilePosition")).context("Object diskStore tilePosition")?;
        let direction = match store.get("direction").and_then(JsonValue::as_str) { Some("right") => 1u8, _ => 0u8 };
        let orientations = compile_object_placement_orientations(&resolved, self.gameplay.as_ref(), self.assets.as_ref())?;
        // jsonToSize: null is NPos (no orientation yet); Object::init then
        // picks one, which a stored ship never needs.
        let index = store.get("orientationIndex").and_then(JsonValue::as_u64).unwrap_or(0) as usize;
        let selected = orientations.get(index)
            .with_context(|| format!("Object '{name}' orientation {index} does not exist"))?;
        let interactive = store.get("interactive").and_then(JsonValue::as_bool);
        let unique_id = store.get("uniqueId").and_then(JsonValue::as_str).map(Arc::<str>::from);
        let animator = object_animator(&resolved, self.assets.as_ref(), direction == 0)?;
        let (store_data, first_net_state) = build_generated_object_wire(
            &resolved, position, direction, selected, interactive, animator.as_ref(), unique_id.clone())?;
        let id = self.create_wire_object_impl(
            &resolved, position, selected.material_spaces.clone(), unique_id,
            interactive.unwrap_or(false), store_data, first_net_state, index, false)?;

        let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let state = inner.objects.get_mut(&id).context("restored Object vanished")?;
        state.script_storage = match store.get("scriptStorage") {
            Some(JsonValue::Object(map)) if !map.is_empty() => JsonValue::Object(map.clone()),
            _ => JsonValue::Null,
        };
        state.input_wire_nodes = crate::world::wiring::nodes_from_vanilla(store.get("inputWireNodes"));
        state.output_wire_nodes = crate::world::wiring::nodes_from_vanilla(store.get("outputWireNodes"));
        if let Some(interactive) = interactive { state.interactive = interactive; }
        if let Some(farmable) = state.farmable.as_mut() {
            let stage = store.get("stage").and_then(JsonValue::as_u64).unwrap_or(0) as usize;
            if stage >= farmable.stages.len() { bail!("Object '{name}' stage {stage} exceeds its stages"); }
            farmable.stage = stage;
            farmable.stage_alt = store.get("stageAlt").and_then(JsonValue::as_i64).unwrap_or(0) as i32;
            farmable.stage_enter_time = store.get("stageEnterTime").and_then(JsonValue::as_f64).unwrap_or(0.0);
            farmable.next_stage_time = store.get("nextStageTime").and_then(JsonValue::as_f64).unwrap_or(0.0);
            farmable.final_stage = farmable.stage == farmable.stages.len().saturating_sub(1);
            let (stage, alt) = (farmable.stage, farmable.stage_alt);
            state.image_keys.insert(Arc::from("stage"), Arc::from(stage.to_string()));
            state.image_keys.insert(Arc::from("alt"), Arc::from(alt.to_string()));
        }
        Ok(id)
    }

    /// Something changed: the next checkpoint saves it (at once without a
    /// write-back store).
    pub fn persist(&self) -> Result<()> {
        if self.writeback.get().is_none() { return self.flush(); }
        self.staged.mark();
        Ok(())
    }

    fn write_registry(&self) -> Result<()> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Registry<'a> {
            format_version: u32,
            next_id: u64,
            objects: Vec<&'a ObjectState>,
            removed_generated: JsonValue,
            generation_wires_connected: bool,
        }
        let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))?;
        let value = Registry {
            format_version: 1,
            next_id: inner.next_id,
            objects: inner.objects.values().collect(),
            removed_generated: removed_generated_json(&inner.removed_generated),
            generation_wires_connected: inner.generation_wires_connected,
        };
        // Serialize while holding the registry lock so older snapshots cannot
        // overwrite a newer staged revision from a concurrent mutation.
        crate::world::writeback::save_json(self.writeback.get().map(Arc::as_ref), self.path.as_ref(), serde_json::to_vec(&value)?)
    }

    fn load(&self) -> Result<()> {
        let Some(bytes) = crate::world::writeback::load_json(self.writeback.get().map(Arc::as_ref), self.path.as_ref())
            .with_context(|| format!("read Object store {}", self.path.display()))? else { return Ok(()); };
        let value: JsonValue = serde_json::from_slice(&bytes).with_context(|| format!("parse Object store {}", self.path.display()))?;
        let object = value.as_object().context("Object store must be an object")?;
        let mut inner = ObjectInner {
            next_id: object.get("nextId").and_then(JsonValue::as_u64).unwrap_or(1).max(1),
            removed_generated: removed_generated_from_json(object.get("removedGenerated")),
            generation_wires_connected: object.get("generationWiresConnected").and_then(JsonValue::as_bool).unwrap_or(false),
            ..ObjectInner::default()
        };
        let entries = object.get("objects").and_then(JsonValue::as_array).context("Object store objects must be an array")?;
        if entries.len() > MAX_OBJECTS { bail!("Object store exceeds one-million-object safety limit"); }
        for (index, entry) in entries.iter().enumerate() {
            let mut state: ObjectState = serde_json::from_value(entry.clone()).with_context(|| format!("parse Object store entry {index}"))?;
            if state.id == 0 { bail!("Object store entry {index} has id 0"); }
            self.rehydrate_object_runtime(&mut state)
                .with_context(|| format!("rehydrate Object store entry {index} '{}' from source ObjectConfig", state.object_name))?;
            if let Some(unique_id) = state.unique_id.clone() {
                if inner.by_unique_id.insert(unique_id.clone(), state.id).is_some() { bail!("duplicate persisted Object uniqueId '{unique_id}'"); }
            }
            inner.by_generated_position
                .entry((state.object_name.clone(), state.position))
                .or_default()
                .push(state.id);
            inner.animated_objects.insert(state.id);
            if state.farmable.is_some() { inner.farmable_objects.insert(state.id); }
            if state.base_runtime.combat.smashable { inner.smashable_objects.insert(state.id); }
            if inner.objects.insert(state.id, state).is_some() { bail!("duplicate persisted Object id"); }
        }
        if let Some(maximum) = inner.objects.keys().next_back().copied() {
            inner.next_id = inner.next_id.max(maximum.saturating_add(1));
        }
        *self.inner.lock().map_err(|_| anyhow::anyhow!("Object registry poisoned"))? = inner;
        Ok(())
    }
}


fn json_vec2i(value: Option<&JsonValue>) -> Option<[i32; 2]> {
    let a = value?.as_array()?;
    Some([a.first()?.as_i64()? as i32, a.get(1)?.as_i64()? as i32])
}

/// `Object::diskStore`: name, parameters and `writeStoredData`
/// (uniqueId, tilePosition, orientationIndex, direction, scriptStorage,
/// interactive, wire nodes; FarmableObject adds its stage).
pub fn vanilla_object_disk_store(state: &ObjectState) -> Result<JsonValue> {
    let header = crate::item::ObjectInitialHeader::decode(&state.wire_first_net_state)
        .with_context(|| format!("Object '{}' net state", state.object_name))?;
    let mut store = serde_json::json!({
        "name": state.object_name.as_ref(),
        "parameters": state.parameters,
        "uniqueId": state.unique_id.as_deref(),
        "tilePosition": state.position,
        "orientationIndex": header.orientation_index,
        "direction": if header.direction == 1 { "right" } else { "left" },
        "scriptStorage": if state.script_storage.is_object() { state.script_storage.clone() } else { serde_json::json!({}) },
        "interactive": state.interactive,
        "inputWireNodes": crate::world::wiring::nodes_to_vanilla(&state.input_wire_nodes),
        "outputWireNodes": crate::world::wiring::nodes_to_vanilla(&state.output_wire_nodes),
    });
    if let Some(farmable) = state.farmable.as_ref() {
        store["stage"] = serde_json::json!(farmable.stage);
        store["stageAlt"] = serde_json::json!(farmable.stage_alt);
        store["stageEnterTime"] = serde_json::json!(farmable.stage_enter_time);
        store["nextStageTime"] = serde_json::json!(farmable.next_stage_time);
    }
    Ok(store)
}

/// Generated Objects removed from a World (broken, picked up, or taken away
/// by a ship upgrade's removeCentralStructure). Generation.json is replayed on
/// every World load to materialize its Objects; Vanilla has no such replay
/// (Objects live in the sectors once placed), so a removed one must not come
/// back. Stored as `[name, x, y]` in the registry file.
pub type RemovedGenerated = BTreeSet<(Arc<str>, [i32; 2])>;

pub(crate) fn removed_generated_json(set: &RemovedGenerated) -> JsonValue {
    JsonValue::Array(set.iter().map(|(name, p)| serde_json::json!([name.as_ref(), p[0], p[1]])).collect())
}

pub(crate) fn removed_generated_from_json(value: Option<&JsonValue>) -> RemovedGenerated {
    value.and_then(JsonValue::as_array).into_iter().flatten().filter_map(|entry| {
        let entry = entry.as_array()?;
        Some((Arc::<str>::from(entry.first()?.as_str()?), [i32::try_from(entry.get(1)?.as_i64()?).ok()?, i32::try_from(entry.get(2)?.as_i64()?).ok()?]))
    }).collect()
}

fn compile_object_interaction(resolved: &ResolvedItemConfig, object_name: &str) -> Result<Option<EntityInteractionAction>> {
    match instance_value(resolved, "interactAction") {
        Some(value) if !value.is_null() => {
            let name = value.as_str().with_context(|| format!("Object '{object_name}' interactAction must be a string"))?;
            Ok(Some(EntityInteractionAction {
                action: VanillaInteractAction::parse(name)
                    .with_context(|| format!("Object '{object_name}' interactAction"))?,
                data: instance_value(resolved, "interactData").cloned().unwrap_or(JsonValue::Null),
            }))
        }
        _ => Ok(None),
    }
}

fn compile_object_mod_api(
    resolved: &ResolvedItemConfig,
    assets: &AssetDatabase,
    object_name: &str,
) -> Result<EntityModApiDescriptor> {
    // ItemDatabase strips Object server scripts from the generated ObjectItem
    // config so they are not mistaken for Item builder scripts. Recover the
    // authoritative ObjectConfig script list from the source .object asset,
    // exactly where StarObjectDatabase compiles it, and resolve every path
    // relative to the Object directory. This is metadata only: no Lua is run.
    let source_object_config = match resolved.definition.assets_config() {
        Some(path) => Some(assets.read_json(path)
            .with_context(|| format!("load source Object config '{path}' for ModAPI metadata"))?),
        None => None,
    };
    let scripts_value = source_object_config.as_deref()
        .and_then(|config| config.get("scripts"))
        .or_else(|| resolved.config.get("scripts"));
    let scripts = scripts_value.and_then(JsonValue::as_array)
        .map(|values| values.iter().enumerate().map(|(index, value)| {
            let script = value.as_str()
                .with_context(|| format!("Object '{object_name}' scripts[{index}] must be a string"))?;
            let reference = AssetReference::relative_to(resolved.directory.as_ref(), script)
                .with_context(|| format!("resolve Object '{object_name}' scripts[{index}] '{script}'"))?;
            Ok(Arc::<str>::from(reference.join()))
        }).collect::<Result<Vec<_>>>())
        .transpose()?.unwrap_or_default();
    let script_delta = instance_value(resolved, "scriptDelta").and_then(JsonValue::as_u64).unwrap_or(5);
    let callbacks = if scripts.is_empty() {
        Vec::new()
    } else {
        vec![
            EntityModCallback::Init,
            EntityModCallback::Update,
            EntityModCallback::Uninit,
            EntityModCallback::OnInteraction,
            EntityModCallback::OnInputNodeChange,
            EntityModCallback::OnNodeConnectionChange,
        ]
    };
    Ok(EntityModApiDescriptor { scripts, update_delta: script_delta, callbacks })
}

/// ContainerObject TileEntity authority (spaces, anchors, tile damage and
/// Object::destroy drops). The container itself stays ContainerService-owned;
/// this state never enters the Object registry.
/// `Object::configValue` source: instance parameters over the selected
/// orientation over the ObjectConfig.
pub(crate) fn merged_object_config(resolved: &ResolvedItemConfig, orientation_index: Option<usize>) -> JsonValue {
    use crate::starbound_lua::host::json_merge;
    let orientation = orientation_index
        .and_then(|index| object_orientation(&resolved.config, index))
        .unwrap_or(JsonValue::Null);
    json_merge(json_merge(resolved.config.as_ref().clone(), orientation), resolved.parameters.as_ref().clone())
}

/// The settings of one orientation of an ObjectConfig. The index counts them
/// as ObjectDatabase::parseOrientations expands them: a `dualImage` is two.
pub(crate) fn object_orientation(config: &JsonValue, index: usize) -> Option<JsonValue> {
    preprocess_orientations(config.get("orientations")?.as_array()?).ok()?.into_iter().nth(index)
}

/// `Object::metaBoundBox`: the orientation's own box, else the bounds of its
/// spaces grown by one block. `config` is the merged Object config.
pub(crate) fn object_meta_bound_box(config: &JsonValue, spaces: &[[i32; 2]]) -> [f32; 4] {
    if let Some(own) = config.get("metaBoundBox").and_then(JsonValue::as_array).filter(|own| own.len() == 4) {
        let mut rect = [0.0; 4];
        for (slot, value) in rect.iter_mut().zip(own) { *slot = value.as_f64().unwrap_or(0.0) as f32; }
        return rect;
    }
    let range = |axis: usize| Some((spaces.iter().map(|s| s[axis]).min()?, spaces.iter().map(|s| s[axis]).max()?));
    match (range(0), range(1)) {
        (Some((x0, x1)), Some((y0, y1))) => [x0 as f32 - 1.0, y0 as f32 - 1.0, x1 as f32 + 2.0, y1 as f32 + 2.0],
        _ => [-1.0, -1.0, 1.0, 1.0],
    }
}

/// `ObjectConfig::damageTeam`: the type defaults to "environment".
pub(crate) fn object_damage_team(config: &JsonValue) -> Result<crate::combat::EntityDamageTeam> {
    use crate::combat::{EntityDamageTeam, TeamType};
    let mut team = EntityDamageTeam { team_type: TeamType::Environment, team: 0 };
    if let Some(own) = config.get("damageTeam").filter(|own| own.is_object()) {
        let kind = TeamType::from_name(own.get("type").and_then(JsonValue::as_str).unwrap_or("environment"))?;
        if kind != TeamType::Null {
            team = EntityDamageTeam { team_type: kind, team: own.get("team").and_then(JsonValue::as_u64).unwrap_or(0) as u16 };
        }
    }
    Ok(team)
}

pub(crate) fn compile_container_tile_state(
    resolved: &ResolvedItemConfig,
    gameplay: &GameplayDatabases,
    assets: &AssetDatabase,
    position: [i32; 2],
    unique_id: Option<Arc<str>>,
    selected_orientation_index: usize,
) -> Result<ObjectState> {
    compile_object_state_impl(resolved, gameplay, assets, position, Vec::new(), unique_id, true,
        Vec::new(), Vec::new(), selected_orientation_index, 1, 1.0, true)
}

#[allow(clippy::too_many_arguments)]
fn compile_object_state(
    resolved: &ResolvedItemConfig,
    gameplay: &GameplayDatabases,
    assets: &AssetDatabase,
    position: [i32; 2],
    client_material_spaces: Vec<([i32; 2], u16)>,
    unique_id: Option<Arc<str>>,
    initial_interactive: bool,
    wire_store_data: Vec<u8>,
    wire_first_net_state: Vec<u8>,
    selected_orientation_index: usize,
    immersion_resolution: usize,
    immersion_sample_interval: f32,
) -> Result<ObjectState> {
    compile_object_state_impl(resolved, gameplay, assets, position, client_material_spaces, unique_id,
        initial_interactive, wire_store_data, wire_first_net_state, selected_orientation_index,
        immersion_resolution, immersion_sample_interval, false)
}

#[allow(clippy::too_many_arguments)]
fn compile_object_state_impl(
    resolved: &ResolvedItemConfig,
    gameplay: &GameplayDatabases,
    assets: &AssetDatabase,
    position: [i32; 2],
    _client_material_spaces: Vec<([i32; 2], u16)>,
    unique_id: Option<Arc<str>>,
    _initial_interactive: bool,
    wire_store_data: Vec<u8>,
    wire_first_net_state: Vec<u8>,
    selected_orientation_index: usize,
    immersion_resolution: usize,
    immersion_sample_interval: f32,
    container_tile_entity: bool,
) -> Result<ObjectState> {
    let object_name = resolved.config.get("objectName").and_then(JsonValue::as_str)
        .unwrap_or_else(|| resolved.definition.name());
    let object_type = resolved.config.get("objectType").and_then(JsonValue::as_str).unwrap_or("object");
    let kind = match object_type.to_ascii_lowercase().as_str() {
        "farmable" => ObjectAuthorityKind::Farmable,
        // LoungeableObject adds no NetElements; it only forces interactive
        // and answers interact with SitDown (World runtime loungeable_sit).
        // TeleporterObject only sets a uniqueId (generated_unique_id);
        // PhysicsObject appends its NetElements after the Object group.
        "object" | "loungeable" | "teleporter" | "physics" => ObjectAuthorityKind::Generic,
        "container" if container_tile_entity => ObjectAuthorityKind::Generic,
        "container" => bail!("Object '{object_name}' must use ContainerService authority"),
        other => bail!("Object '{object_name}' has gameplay objectType '{other}' that is not owned by generic Object authority"),
    };
    let mod_api = compile_object_mod_api(resolved, assets, object_name)?;
    // StarObject::init installs m_config->scripts for every master Object. The
    // existence of scripts is therefore normal Object capability metadata and
    // must never make placement invalid. Until the Rust Object ScriptComponent
    // dispatcher is connected, static/base semantics continue to run and the
    // descriptor remains attached so Lua can be wired without changing the
    // Object/network layout later.
    // Vanilla Object construction always admits declared input/output nodes.
    // WireCoordinator authority is only required when connections are actually
    // evaluated or mutated; an unconnected torch is a perfectly ordinary
    // Object and must not be rejected merely for exposing node definitions.
    // offeredQuests / turnInQuests are likewise capabilities of an otherwise
    // ordinary Object. They are not placement validation in Vanilla. Quest UI
    // and callbacks remain an explicit later subsystem, but their declaration
    // cannot make the Object itself inadmissible.
    let orientations = compile_object_placement_orientations(resolved, gameplay, assets)
        .with_context(|| format!("compile authority orientations for Object '{object_name}'"))?;
    let selected = orientations.get(selected_orientation_index)
        .with_context(|| format!("selected Object orientation index {selected_orientation_index} exceeds configured orientations"))?;
    if selected.index != selected_orientation_index {
        bail!("compiled Object orientation index mismatch");
    }
    let orientation = selected.orientation.clone();
    let material_spaces = selected.material_spaces.clone();
    let interaction = compile_object_interaction(resolved, object_name)?;
    let mut image_keys = BTreeMap::new();
    let color_name = instance_value(resolved, "color").and_then(JsonValue::as_str).unwrap_or("default");
    image_keys.insert(Arc::from("color"), Arc::from(color_name));
    let light_source_color = object_light_source_color(resolved, color_name)
        .with_context(|| format!("compile Object '{object_name}' light color"))?;
    let farmable = if kind == ObjectAuthorityKind::Farmable {
        Some(parse_farmable(resolved, &mut image_keys, immersion_resolution, immersion_sample_interval)?)
    } else { None };
    let interactive = farmable.as_ref().map(|farm| farm.stages[farm.stage].harvest_pool.is_some())
        .unwrap_or(interaction.is_some() || object_type_interactive(resolved) || declares_quests(resolved));
    let base_runtime = BaseObjectRuntime {
        animation: selected.animation.clone(),
        interaction,
        mod_api,
        combat: parse_object_combat(resolved)?,
    };
    let tile_damage_parameters = parse_object_tile_damage_parameters(resolved, assets)
        .with_context(|| format!("compile Object '{object_name}' tileDamageParameters"))?;
    Ok(ObjectState {
        id: 0,
        entity_id: None,
        object_name: Arc::from(object_name),
        parameters: resolved.parameters.as_ref().clone(),
        position,
        kind,
        orientation,
        material_spaces,
        interactive,
        image_keys,
        base_runtime,
        light_source_color,
        unique_id,
        // ObjectConfig fields are parsed from the .object config.  Only the
        // runtime values that Vanilla reads through configValue() are allowed
        // to be overridden by instance parameters.
        rooting: resolved.config.get("rooting").and_then(JsonValue::as_bool).unwrap_or(false),
        unbreakable: resolved.config.get("unbreakable").and_then(JsonValue::as_bool).unwrap_or(false)
            || resolved.parameters.get("unbreakable").and_then(JsonValue::as_bool).unwrap_or(false),
        tile_damage_parameters,
        tile_damage_state: ObjectTileDamageState::default(),
        smash_on_break: resolved.parameters.get("smashOnBreak").and_then(JsonValue::as_bool)
            .unwrap_or_else(|| resolved.config.get("smashOnBreak").and_then(JsonValue::as_bool)
                .unwrap_or_else(|| resolved.config.get("smashable").and_then(JsonValue::as_bool).unwrap_or(false))),
        has_object_item: resolved.config.get("hasObjectItem").and_then(JsonValue::as_bool).unwrap_or(true),
        retain_object_parameters_in_item: resolved.config.get("retainObjectParametersInItem").and_then(JsonValue::as_bool).unwrap_or(false),
        break_drop_pool: optional_string(instance_value(resolved, "breakDropPool")),
        smash_drop_pool: optional_string(instance_value(resolved, "smashDropPool")),
        break_drop_options: parse_drop_options(resolved.config.get("breakDropOptions"), true)?,
        smash_drop_options: parse_drop_options(resolved.config.get("smashDropOptions"), false)?,
        farmable,
        wire_store_data,
        wire_first_net_state,
        revision: 0,
        script_storage: JsonValue::Null,
        input_wire_nodes: Vec::new(),
        output_wire_nodes: Vec::new(),
    })
}

pub(crate) fn generated_unique_id(resolved: &ResolvedItemConfig) -> Option<Arc<str>> {
    let configured = instance_value(resolved, "uniqueId")
        .and_then(JsonValue::as_str)
        .filter(|value| !value.is_empty())
        .map(Arc::from);
    if configured.is_some() { return configured; }
    // TeleporterObject: setUniqueId(configValue("uniqueId", Uuid().hex())).
    if resolved.config.get("objectType").and_then(JsonValue::as_str) == Some("teleporter") {
        let mut bytes = [0u8; 16];
        if getrandom::fill(&mut bytes).is_ok() {
            return Some(Arc::from(bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>()));
        }
    }
    None
}

/// `LoungeableObject` / quest givers are interactive regardless of
/// `interactAction`.
fn object_type_interactive(resolved: &ResolvedItemConfig) -> bool {
    resolved.config.get("objectType").and_then(JsonValue::as_str) == Some("loungeable")
}

/// `Object()`: non-empty offeredQuests / turnInQuests make it interactive.
fn declares_quests(resolved: &ResolvedItemConfig) -> bool {
    ["offeredQuests", "turnInQuests"].iter().any(|key| instance_value(resolved, key)
        .and_then(JsonValue::as_array).is_some_and(|v| !v.is_empty()))
}

/// Deterministically spread Farmable SlidingWindow samples across the full
/// interval. The sample window itself is transient, so changing only its phase
/// preserves gameplay semantics while avoiding a planet-wide thundering herd
/// every N world steps.
fn staggered_immersion_timer(object_id: u64, interval: f32) -> f32 {
    debug_assert!(interval.is_finite() && interval > 0.0);
    let bucket = (splitmix64(object_id ^ 0xA11C_E5ED_1A1E_2510u64) & 0xFFFF) as f32 + 1.0;
    interval * (bucket / 65_536.0)
}

/// Build the exact top-level Object `netStore` plus a canonical full
/// NetElement state for the static Object/Farmable configuration used by
/// Vanilla biome ObjectPools. The default NetworkedAnimator has six fields;
/// config-dependent animator layouts are intentionally rejected here rather
/// than emitting a subtly corrupt Object stream.
/// `ObjectDatabase`: `animation` (+ `animationCustom`) fetched relative to
/// the Object's directory, and the NetworkedAnimator built from it.
pub(crate) fn object_animator(
    resolved: &ResolvedItemConfig,
    assets: &crate::assets::AssetDatabase,
    facing_left: bool,
) -> Result<Option<crate::entity::animator::Animator>> {
    // Nothing here depends on the single Object: compile once per ObjectConfig
    // (Vanilla keeps `animationConfig` in its shared ObjectConfig too).
    let mut kept = resolved.definition.animator.0.lock().map_err(|_| anyhow::anyhow!("Object animator cache poisoned"))?;
    if !kept.as_ref().is_some_and(|(config, _)| Arc::ptr_eq(config, &resolved.config)) {
        *kept = Some((Arc::clone(&resolved.config), compile_object_animator(resolved, assets)?));
    }
    let Some((_, Some((animator, center_line)))) = kept.as_ref() else { return Ok(None); };
    let mut animator = animator.clone();
    // An Object facing left is mirrored about the middle of its images.
    animator.set_flipped_about(facing_left, *center_line);
    Ok(Some(animator))
}

/// The animator of an ObjectConfig and the middle of its images.
fn compile_object_animator(
    resolved: &ResolvedItemConfig,
    assets: &crate::assets::AssetDatabase,
) -> Result<Option<(crate::entity::animator::Animator, f32)>> {
    let Some(animation) = resolved.config.get("animation").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let directory = format!("{}/", resolved.directory.trim_end_matches('/'));
    let fetch = |value: &JsonValue| -> Result<Arc<JsonValue>> {
        match value {
            JsonValue::String(path) => {
                let path = crate::assets::AssetReference::relative_to(&directory, path)?.join();
                assets.read_json(&path).with_context(|| format!("read Object animation '{path}'"))
            }
            other => Ok(Arc::new(other.clone())),
        }
    };
    let mut config = fetch(animation)?;
    if let Some(custom) = resolved.config.get("animationCustom").filter(|value| !value.is_null()) {
        config = Arc::new(crate::item::builder::json_merge(config.as_ref().clone(), fetch(custom)?.as_ref().clone()));
    }
    let mut animator = crate::entity::animator::Animator::new(&config, &directory)?;
    for (part, image) in resolved.config.get("animationParts").and_then(JsonValue::as_object).into_iter().flatten() {
        let Some(image) = image.as_str() else { continue };
        if let Err(error) = animator.set_tag(Some(part), "partImage", Some(image)) {
            tracing::debug!(object = %resolved.definition.name, %part, %error, "animationParts entry without animator part");
        }
    }
    let center_line = match resolved.config.get("animationCenterLine").and_then(JsonValue::as_f64) {
        Some(line) => line as f32,
        None => {
            let drawables = animator.drawables(assets).unwrap_or_default();
            crate::entity::animator::ImageDrawable::bound_box_all(assets, &drawables, false).ok().flatten()
                .map_or(0.0, |bounds| (bounds[0] + bounds[2]) / 2.0)
        }
    };
    Ok(Some((animator, center_line)))
}

pub(crate) fn build_generated_object_wire(
    resolved: &ResolvedItemConfig,
    position: [i32; 2],
    direction: u8,
    selected: &ObjectPlacementOrientation,
    interactive_override: Option<bool>,
    animator: Option<&crate::entity::animator::Animator>,
    unique_id: Option<Arc<str>>,
) -> Result<(Vec<u8>, Vec<u8>)> {
    if animator.is_none() && resolved.config.get("animation").is_some_and(|value| !value.is_null()) {
        bail!("generated Object with NetworkedAnimator animation config needs its animator built from assets");
    }
    // Object(): m_offeredQuests from QuestArcDescriptor::fromJson.
    let offered_quests_value = instance_value(resolved, "offeredQuests");
    let has_offered_quests = offered_quests_value.and_then(JsonValue::as_array).is_some_and(|v| !v.is_empty());
    let offered_quests = crate::entity::quest_wire::encode_offered_quests(offered_quests_value)
        .context("generated Object offeredQuests")?;

    let object_name = resolved.config.get("objectName").and_then(JsonValue::as_str)
        .unwrap_or_else(|| resolved.definition.name());
    let parameters = resolved.parameters.as_object()
        .context("generated Object parameters must be a JSON object")?;

    let mut store = DataWriter::new();
    store.write_string(object_name);
    store.write_json(resolved.parameters.as_ref())?;

    let has_interact_action = instance_value(resolved, "interactAction")
        .is_some_and(|value| !value.is_null());
    let has_turn_in_quests = instance_value(resolved, "turnInQuests")
        .and_then(JsonValue::as_array)
        .is_some_and(|values| !values.is_empty());
    let interactive = interactive_override.unwrap_or(has_interact_action || has_turn_in_quests || has_offered_quests || object_type_interactive(resolved));
    let health = resolved.config.get("health").and_then(JsonValue::as_f64).unwrap_or(1.0) as f32;
    if !health.is_finite() { bail!("generated Object health must be finite"); }

    let color_name = instance_value(resolved, "color")
        .and_then(JsonValue::as_str)
        .unwrap_or("default");
    let light_color = object_light_source_color(resolved, color_name)?;

    let input_nodes = instance_value(resolved, "inputNodes")
        .and_then(JsonValue::as_array)
        .map_or(0usize, Vec::len);
    let output_nodes = instance_value(resolved, "outputNodes")
        .and_then(JsonValue::as_array)
        .map_or(0usize, Vec::len);

    let mut state = DataWriter::new();
    // NetElementTopGroup::writeNetState(full state).
    state.write_bool(true);
    crate::network::protocol::net_element::write_string_json_map(
        &mut state,
        parameters.iter().map(|(key, value)| (key.as_str(), value)),
    )?;
    state.write_bool(unique_id.is_some());
    if let Some(unique_id) = &unique_id { state.write_string(unique_id); }
    state.write_bool(interactive);
    state.write_vlq_u64(selected.material_spaces.len() as u64);
    for (relative, material) in &selected.material_spaces {
        state.write_i32(relative[0]);
        state.write_i32(relative[1]);
        state.write_u16(*material);
    }
    state.write_vlq_i64(i64::from(position[0]));
    state.write_vlq_i64(i64::from(position[1]));
    state.write_u8(direction);
    state.write_f32(health);
    state.write_vlq_u64(u64::try_from(selected.index).context("Object orientation index exceeds u64")?.saturating_add(1));

    // m_netImageKeys: Object::init(Master) always installs the selected color.
    write_string_string_map_store(&mut state, [("color", color_name)]);
    state.write_bool(true); // m_soundEffectEnabled
    for channel in light_color { state.write_f32(channel); }
    state.write_vlq_u64(0); // m_newChatMessageEvent
    state.write_string(""); // m_chatMessage
    state.write_string(""); // m_chatPortrait
    state.write_json(&JsonValue::Null)?; // m_chatConfig

    // Every declared wire node owns an empty connection list and false state
    // at construction time. Node positions live in ObjectConfig, not NetState.
    for _ in 0..input_nodes {
        state.write_vlq_u64(0);
        state.write_bool(false);
    }
    for _ in 0..output_nodes {
        state.write_vlq_u64(0);
        state.write_bool(false);
    }

    state.write_raw(&offered_quests); // m_offeredQuests (List<QuestArcDescriptor>)
    write_string_set_store(&mut state, instance_value(resolved, "turnInQuests"))?;
    state.write_vlq_u64(0); // m_damageSources
    write_empty_map_store(&mut state); // m_scriptedAnimationParameters

    // EntityTileDamageStatus: two 0.001 fixed-point floats, harvested bool,
    // TileDamageType::Protected enum.
    state.write_vlq_i64(0);
    state.write_vlq_i64(0);
    state.write_bool(false);
    state.write_u8(0);

    if let Some(animator) = animator {
        // NetworkedAnimator built from the Object's animation config, at its
        // constructor defaults (Object::init runs later on each side).
        state.write_raw(&animator.net_state().store());
    } else {
        // Default NetworkedAnimator::setupNetStates() when ObjectConfig has no
        // `animation`: processingDirectives, zoom, flip, center line, rate, tags.
        state.write_string("");
        state.write_f32(1.0);
        state.write_bool(false);
        state.write_f32(0.0);
        state.write_f32(1.0);
        write_empty_map_store(&mut state);
    }
    if let Some(physics) = PhysicsObjectNet::from_config(&resolved.config, &resolved.parameters)? {
        physics.write(&mut state);
    }

    Ok((store.into_inner(), state.into_inner()))
}

fn write_empty_map_store(writer: &mut DataWriter) {
    writer.write_vlq_u64(0);
}

fn write_string_string_map_store<'a>(
    writer: &mut DataWriter,
    values: impl IntoIterator<Item = (&'a str, &'a str)>,
) {
    let values = values.into_iter().collect::<Vec<_>>();
    writer.write_vlq_u64(values.len() as u64);
    for (key, value) in values {
        writer.write_u8(0); // NetElementMap SetChange
        writer.write_string(key);
        writer.write_string(value);
    }
}

fn write_string_set_store(writer: &mut DataWriter, value: Option<&JsonValue>) -> Result<()> {
    let values = value.and_then(JsonValue::as_array).cloned().unwrap_or_default();
    writer.write_vlq_u64(values.len() as u64);
    for (index, value) in values.iter().enumerate() {
        let value = value.as_str().with_context(|| format!("turnInQuests[{index}] must be a string"))?;
        writer.write_string(value);
    }
    Ok(())
}

fn parse_farmable(
    resolved: &ResolvedItemConfig,
    _image_keys: &mut BTreeMap<Arc<str>, Arc<str>>,
    immersion_resolution: usize,
    immersion_sample_interval: f32,
) -> Result<FarmableState> {
    let spec = FarmableConfigSpec {
        stages: instance_value(resolved, "stages").cloned().unwrap_or_else(|| serde_json::json!([{}])),
        starting_stage: instance_value(resolved, "startingStage").and_then(JsonValue::as_i64).unwrap_or(0),
        consume_soil_moisture: instance_value(resolved, "consumeSoilMoisture").and_then(JsonValue::as_bool).unwrap_or(true),
        min_immersion: parse_f32(instance_value(resolved, "minImmersion"), 0.0, "FarmableObject minImmersion")?,
        max_immersion: parse_f32(instance_value(resolved, "maxImmersion"), 2.0, "FarmableObject maxImmersion")?,
        tree_stem_name: optional_string(instance_value(resolved, "stemName")),
        tree_stem_hue_shift: parse_f32(instance_value(resolved, "stemHueShift"), 0.0, "FarmableObject stemHueShift")?,
        tree_foliage_name: optional_string(instance_value(resolved, "foliageName")),
        tree_foliage_hue_shift: parse_f32(instance_value(resolved, "foliageHueShift"), 0.0, "FarmableObject foliageHueShift")?,
    };
    compile_farmable_state(spec, immersion_resolution, immersion_sample_interval)
}

fn preprocess_orientations(values: &[JsonValue]) -> Result<Vec<JsonValue>> {
    let mut output = Vec::new();
    for (index, value) in values.iter().enumerate() {
        let object = value.as_object().with_context(|| format!("orientations[{index}] must be an object"))?;
        if let Some(dual_image) = object.get("dualImage") {
            let mut left = object.clone();
            left.insert("image".into(), dual_image.clone());
            left.insert("flipImages".into(), JsonValue::Bool(true));
            left.insert("direction".into(), JsonValue::String("left".into()));
            output.push(JsonValue::Object(left));
            let mut right = object.clone();
            right.insert("image".into(), dual_image.clone());
            right.insert("direction".into(), JsonValue::String("right".into()));
            output.push(JsonValue::Object(right));
        } else if let Some(left_image) = object.get("leftImage") {
            let right_image = object.get("rightImage").context("orientation with leftImage requires rightImage")?;
            let mut left = object.clone();
            left.insert("image".into(), left_image.clone());
            left.insert("direction".into(), JsonValue::String("left".into()));
            output.push(JsonValue::Object(left));
            let mut right = object.clone();
            right.insert("image".into(), right_image.clone());
            right.insert("direction".into(), JsonValue::String("right".into()));
            output.push(JsonValue::Object(right));
        } else {
            output.push(value.clone());
        }
    }
    Ok(output)
}

/// Compile `ObjectDatabase::parseOrientations` output without consulting the
/// world.  `ObjectConfig::findValidOrientation` is intentionally implemented
/// by the world actor, because Vanilla evaluates placement/anchors against the
/// authoritative World during `Object::init()`.
pub(crate) fn compile_object_placement_orientations(
    resolved: &ResolvedItemConfig,
    gameplay: &GameplayDatabases,
    assets: &AssetDatabase,
) -> Result<Vec<ObjectPlacementOrientation>> {
    let orientation_values = resolved.config.get("orientations").and_then(JsonValue::as_array)
        .context("Object orientations must be an array")?;
    if orientation_values.is_empty() {
        bail!("Object has no orientations");
    }
    let orientations = preprocess_orientations(orientation_values)?;
    orientations.iter().enumerate().map(|(index, value)| {
        let object = value.as_object().with_context(|| format!("orientations[{index}] must be an object"))?;
        let spaces = parse_orientation_spaces(resolved, object, assets)
            .with_context(|| format!("orientations[{index}] occupied spaces"))?;
        let material_spaces = parse_material_spaces(object, &spaces, gameplay)
            .with_context(|| format!("orientations[{index}].materialSpaces"))?;
        let direction_affinity = match object.get("direction").and_then(JsonValue::as_str).map(str::to_ascii_lowercase).as_deref() {
            None => None,
            Some("left") => Some(0),
            Some("right") => Some(1),
            Some(other) => bail!("orientations[{index}].direction has unknown value '{other}'"),
        };
        let frames = object.get("frames").and_then(JsonValue::as_u64).unwrap_or(1);
        let frames = u32::try_from(frames).with_context(|| format!("orientations[{index}].frames exceeds u32"))?;
        let animation_cycle = object.get("animationCycle").and_then(JsonValue::as_f64).unwrap_or(1.0);
        let animation = ObjectAnimationRuntime::new(frames, animation_cycle as f32)
            .with_context(|| format!("orientations[{index}] animation"))?;
        Ok(ObjectPlacementOrientation {
            index,
            direction_affinity,
            orientation: ObjectOrientationAuthority {
                anchors: parse_anchors(object, &spaces, gameplay)
                    .with_context(|| format!("orientations[{index}].anchors"))?,
                spaces,
                anchor_any: object.get("anchorAny").and_then(JsonValue::as_bool).unwrap_or(false),
            },
            material_spaces,
            animation,
        })
    }).collect()
}

fn parse_orientation_spaces(
    resolved: &ResolvedItemConfig,
    orientation: &serde_json::Map<String, JsonValue>,
    assets: &AssetDatabase,
) -> Result<Vec<[i32; 2]>> {
    let mut spaces = parse_vec2_list(orientation.get("spaces"), vec![[0, 0]], "orientation.spaces")?;
    let Some(scan_value) = orientation.get("spaceScan") else { return Ok(spaces); };
    let fill_limit = scan_value.as_f64().context("spaceScan must be numeric")? as f32;
    let image_position = parse_vec2_f32(orientation.get("imagePosition"), [0.0, 0.0], "imagePosition")?;
    let flip_images = orientation.get("flipImages").and_then(JsonValue::as_bool).unwrap_or(false);

    let mut images = Vec::<String>::new();
    if let Some(layers) = orientation.get("imageLayers") {
        for (layer_index, layer) in layers.as_array().context("imageLayers must be an array")?.iter().enumerate() {
            let image = if let Some(image) = layer.as_str() {
                image
            } else {
                layer.get("image").and_then(JsonValue::as_str)
                    .with_context(|| format!("imageLayers[{layer_index}].image must be a string"))?
            };
            images.push(resolve_object_image(resolved, image)?);
        }
    } else {
        let image = orientation.get("image").and_then(JsonValue::as_str).context("Object orientation image must be a string")?;
        images.push(resolve_object_image(resolved, image)?);
    }

    let mut unique = spaces.iter().copied().collect::<BTreeSet<_>>();
    for image in images {
        // Vanilla substitutes unresolved image tags with "default" before the
        // metadata scan. Runtime image keys are irrelevant to occupancy.
        let image = image_metadata::replace_unresolved_tags_with_default(&image);
        for tile in image_metadata::image_spaces(assets, &image, image_position, fill_limit, flip_images)? {
            unique.insert([tile.x, tile.y]);
        }
    }
    spaces = unique.into_iter().collect();
    Ok(spaces)
}

fn resolve_object_image(resolved: &ResolvedItemConfig, image: &str) -> Result<String> {
    if image.starts_with('/') {
        return AssetReference::parse(image).map(|reference| reference.join());
    }
    AssetReference::relative_to(resolved.directory.as_ref(), image).map(|reference| reference.join())
}

pub(crate) fn parse_vec2_f32(value: Option<&JsonValue>, default: [f32; 2], field: &str) -> Result<[f32; 2]> {
    let Some(value) = value else { return Ok(default); };
    let array = value.as_array().with_context(|| format!("{field} must be [x,y]"))?;
    if array.len() != 2 { bail!("{field} must contain two numeric entries"); }
    let x = array[0].as_f64().with_context(|| format!("{field}[0] must be numeric"))? as f32;
    let y = array[1].as_f64().with_context(|| format!("{field}[1] must be numeric"))? as f32;
    if !x.is_finite() || !y.is_finite() { bail!("{field} entries must be finite"); }
    Ok([x, y])
}

fn parse_material_spaces(
    orientation: &serde_json::Map<String, JsonValue>,
    spaces: &[[i32; 2]],
    gameplay: &GameplayDatabases,
) -> Result<Vec<([i32; 2], u16)>> {
    if let Some(values) = orientation.get("materialSpaces") {
        return values.as_array().context("materialSpaces must be an array")?.iter().enumerate().map(|(index, value)| {
            let pair = value.as_array().with_context(|| format!("materialSpaces[{index}] must be [position, material]"))?;
            if pair.len() != 2 { bail!("materialSpaces[{index}] must contain two entries"); }
            let position = parse_vec2(pair.first(), &format!("materialSpaces[{index}][0]"))?;
            // Vanilla calls Json::toString() here rather than requiring a JSON
            // string. Some stock/fork assets therefore legitimately carry a
            // scalar material token that must be stringified before lookup.
            let material_name = match &pair[1] {
                JsonValue::String(value) => value.clone(),
                JsonValue::Number(value) => value.to_string(),
                JsonValue::Bool(value) => value.to_string(),
                other => bail!("materialSpaces[{index}][1] cannot be converted to a material name: {other}"),
            };
            let material = gameplay.material_id(&material_name)
                .with_context(|| format!("unknown material '{material_name}' at materialSpaces[{index}][1]"))?;
            Ok((position, material))
        }).collect();
    }
    match orientation.get("collision").and_then(JsonValue::as_str).unwrap_or("none") {
        "solid" => {
            let collision_spaces = parse_vec2_list(orientation.get("collisionSpaces"), spaces.to_vec(), "collisionSpaces")?;
            Ok(collision_spaces.into_iter().map(|position| (position, crate::root::gameplay::OBJECT_SOLID_MATERIAL_ID)).collect())
        }
        "platform" => {
            let collision_spaces = if orientation.contains_key("collisionSpaces") {
                parse_vec2_list(orientation.get("collisionSpaces"), Vec::new(), "collisionSpaces")?
            } else {
                let maximum_y = spaces.iter().map(|space| space[1]).max().unwrap_or(0);
                spaces.iter().copied().filter(|space| space[1] == maximum_y).collect()
            };
            Ok(collision_spaces.into_iter().map(|position| (position, crate::root::gameplay::OBJECT_PLATFORM_MATERIAL_ID)).collect())
        }
        "none" => Ok(Vec::new()),
        other => bail!("unknown Object collision type '{other}'"),
    }
}

fn parse_anchors(
    orientation: &serde_json::Map<String, JsonValue>,
    spaces: &[[i32; 2]],
    gameplay: &GameplayDatabases,
) -> Result<Vec<ObjectAnchor>> {
    let require_tilled = orientation.get("requireTilledAnchors").and_then(JsonValue::as_bool).unwrap_or(false);
    let require_soil = orientation.get("requireSoilAnchors").and_then(JsonValue::as_bool).unwrap_or(false);
    let material = orientation.get("anchorMaterial").map(|value| {
        let name = value.as_str().context("anchorMaterial must be a string")?;
        gameplay.material_id(name).with_context(|| format!("unknown anchor material '{name}'"))
    }).transpose()?;
    let minimum_x = spaces.iter().map(|space| space[0]).min().unwrap_or(0);
    let maximum_x = spaces.iter().map(|space| space[0]).max().unwrap_or(0);
    let minimum_y = spaces.iter().map(|space| space[1]).min().unwrap_or(0);
    let maximum_y = spaces.iter().map(|space| space[1]).max().unwrap_or(0);
    let mut anchors = Vec::new();
    for value in orientation.get("anchors").and_then(JsonValue::as_array).into_iter().flatten() {
        let kind = value.as_str().context("Object anchor type must be a string")?;
        match kind {
            "left" => anchors.extend(spaces.iter().filter(|space| space[0] == minimum_x).map(|space| [space[0] - 1, space[1]]).map(|position| ObjectAnchor { layer: TileLayer::Foreground, position, require_tilled, require_soil, material })),
            "right" => anchors.extend(spaces.iter().filter(|space| space[0] == maximum_x).map(|space| [space[0] + 1, space[1]]).map(|position| ObjectAnchor { layer: TileLayer::Foreground, position, require_tilled, require_soil, material })),
            "bottom" => anchors.extend(spaces.iter().filter(|space| space[1] == minimum_y).map(|space| [space[0], space[1] - 1]).map(|position| ObjectAnchor { layer: TileLayer::Foreground, position, require_tilled, require_soil, material })),
            "top" => anchors.extend(spaces.iter().filter(|space| space[1] == maximum_y).map(|space| [space[0], space[1] + 1]).map(|position| ObjectAnchor { layer: TileLayer::Foreground, position, require_tilled, require_soil, material })),
            "background" => anchors.extend(spaces.iter().copied().map(|position| ObjectAnchor { layer: TileLayer::Background, position, require_tilled, require_soil, material })),
            other => bail!("unknown Object anchor type '{other}'"),
        }
    }
    for (key, layer) in [("fgAnchors", TileLayer::Foreground), ("bgAnchors", TileLayer::Background)] {
        for position in parse_vec2_list(orientation.get(key), Vec::new(), key)? {
            anchors.push(ObjectAnchor { layer, position, require_tilled, require_soil, material });
        }
    }
    Ok(anchors)
}

fn enter_farm_stage(state: &mut ObjectState, new_stage: usize, epoch_time: f64, reset_clock: bool) -> Result<()> {
    let id = state.id;
    let revision = state.revision;
    let interactive = {
        let farmable = state.farmable.as_mut().context("Object is not FarmableObject")?;
        enter_farming_stage(
            farmable, id, revision, new_stage, epoch_time, reset_clock, &mut state.image_keys,
        )?
    };
    state.interactive = interactive;
    Ok(())
}

fn object_delta(state: &ObjectState) -> Result<Vec<u8>> {
    let mut writer = DataWriter::new();
    writer.write_bool(false);
    write_group_index(&mut writer, OBJECT_INTERACTIVE_ELEMENT);
    writer.write_bool(state.interactive);
    write_group_index(&mut writer, OBJECT_IMAGE_KEYS_ELEMENT);
    for (key, value) in &state.image_keys {
        writer.write_vlq_u64(2);
        writer.write_u8(0);
        writer.write_string(key);
        writer.write_string(value);
    }
    writer.write_vlq_u64(0);
    // Object::init(World, Master) sets these after resolving orientation.
    // The client SpawnEntity state was written before init, so send the
    // canonical Master values in the first server snapshot delta.
    write_group_index(&mut writer, OBJECT_SOUND_EFFECT_ENABLED_ELEMENT);
    writer.write_bool(true);
    write_group_index(&mut writer, OBJECT_LIGHT_COLOR_ELEMENT);
    for channel in state.light_source_color { writer.write_f32(channel); }
    writer.write_vlq_u64(0);
    Ok(writer.into_inner())
}

/// `PhysicsObject` NetElements: one `enabled` per
/// `physicsForces` entry, then `xPosition`, `yPosition`, `enabled` per
/// `physicsCollisions` entry, each list sorted by name (`sortByKey`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PhysicsObjectNet {
    pub forces: BTreeMap<String, bool>,
    pub collisions: BTreeMap<String, ([f32; 2], bool)>,
}

impl PhysicsObjectNet {
    /// None unless `objectType` is "physics". Values are `configValue`
    /// (instance parameters over the config).
    pub fn from_config(config: &JsonValue, parameters: &JsonValue) -> Result<Option<Self>> {
        if config.get("objectType").and_then(JsonValue::as_str) != Some("physics") { return Ok(None); }
        let value = |key: &str| parameters.get(key).filter(|v| !v.is_null()).or_else(|| config.get(key));
        let enabled = |entry: &JsonValue| entry.get("enabled").and_then(JsonValue::as_bool).unwrap_or(true);
        let mut net = Self::default();
        if let Some(forces) = value("physicsForces").and_then(JsonValue::as_object) {
            for (name, entry) in forces { net.forces.insert(name.clone(), enabled(entry)); }
        }
        if let Some(collisions) = value("physicsCollisions").and_then(JsonValue::as_object) {
            for (name, entry) in collisions {
                let position = match entry.get("position") {
                    None | Some(JsonValue::Null) => [0.0, 0.0],
                    Some(p) => {
                        let n = |i: usize| p.get(i).and_then(JsonValue::as_f64).map(|v| v as f32)
                            .with_context(|| format!("physicsCollisions.{name}.position"));
                        [n(0)?, n(1)?]
                    }
                };
                net.collisions.insert(name.clone(), (position, enabled(entry)));
            }
        }
        Ok(Some(net))
    }

    pub fn write(&self, w: &mut DataWriter) {
        for enabled in self.forces.values() { w.write_bool(*enabled); }
        for (position, enabled) in self.collisions.values() {
            w.write_f32(position[0]);
            w.write_f32(position[1]);
            w.write_bool(*enabled);
        }
    }
}

fn write_group_index(writer: &mut DataWriter, zero_based: u64) { writer.write_vlq_u64(zero_based + 1); }

/// ObjectDatabase::readConfig: `smashable` (false when `unbreakable`),
/// `health` (default 1), `damageMaterialKind` (default "solid") and
/// `damageTeam` (type defaults to "environment"; Null becomes Environment in
/// the Object constructor). ObjectDatabase, Object.
pub(crate) fn parse_object_combat(resolved: &ResolvedItemConfig) -> Result<crate::entity::object_runtime::ObjectCombatRuntime> {
    use crate::combat::{EntityDamageTeam, TeamType};
    let config = &resolved.config;
    let unbreakable = config.get("unbreakable").and_then(JsonValue::as_bool).unwrap_or(false);
    let smashable = !unbreakable && config.get("smashable").and_then(JsonValue::as_bool).unwrap_or(false);
    let health = config.get("health").and_then(JsonValue::as_f64).unwrap_or(1.0) as f32;
    if !health.is_finite() { bail!("Object health must be finite"); }
    let damage_material_kind = Arc::from(config.get("damageMaterialKind").and_then(JsonValue::as_str).unwrap_or("solid"));
    let environment = EntityDamageTeam { team_type: TeamType::Environment, team: 0 };
    let team = match config.get("damageTeam") {
        Some(team) if team.is_object() => {
            let team_type = TeamType::from_name(team.get("type").and_then(JsonValue::as_str).unwrap_or("environment"))?;
            if team_type == TeamType::Null { environment } else {
                EntityDamageTeam { team_type, team: team.get("team").and_then(JsonValue::as_u64).unwrap_or(0) as u16 }
            }
        }
        _ => environment,
    };
    Ok(crate::entity::object_runtime::ObjectCombatRuntime { smashable, damage_material_kind, health, team })
}

/// Object NetElementTopGroup delta carrying only `m_health` (element 7).
fn object_health_delta(health: f32) -> Vec<u8> {
    let mut writer = DataWriter::new();
    writer.write_bool(false);
    write_group_index(&mut writer, OBJECT_HEALTH_ELEMENT);
    writer.write_f32(health);
    writer.write_vlq_u64(0);
    writer.into_inner()
}

fn instance_value<'a>(resolved: &'a ResolvedItemConfig, key: &str) -> Option<&'a JsonValue> {
    resolved.parameters.get(key).or_else(|| resolved.config.get(key))
}

fn optional_string(value: Option<&JsonValue>) -> Option<Arc<str>> {
    value.and_then(JsonValue::as_str).filter(|value| !value.is_empty()).map(Arc::from)
}

pub(crate) fn object_light_source_color(resolved: &ResolvedItemConfig, color_name: &str) -> Result<[f32; 4]> {
    let selected = if let Some(value) = resolved.config.get("lightColor") {
        (color_name == "default").then_some(value)
    } else {
        resolved.config.get("lightColors")
            .and_then(JsonValue::as_object)
            .and_then(|colors| colors.get(color_name))
    };
    let Some(value) = selected else { return Ok([0.0; 4]); };
    let rgba = parse_vanilla_color(value)?;
    Ok(rgba.map(|channel| f32::from(channel) / 255.0))
}

/// `Color(String)` or an [r, g, b(, a)] array.
pub(crate) fn parse_vanilla_color(value: &JsonValue) -> Result<[u8; 4]> {
    if let Some(values) = value.as_array() {
        if values.len() != 3 && values.len() != 4 {
            bail!("Object light color array must contain 3 or 4 channels");
        }
        let mut rgba = [0u8, 0, 0, 255];
        for (index, value) in values.iter().enumerate() {
            let channel = value.as_i64().with_context(|| format!("Object light color channel {index} must be an integer"))?;
            rgba[index] = u8::try_from(channel).with_context(|| format!("Object light color channel {index} is outside 0..255"))?;
        }
        return Ok(rgba);
    }
    let name = value.as_str().context("Object light color must be an RGB(A) array or Color string")?;
    if let Some(hex) = name.strip_prefix('#') {
        return parse_vanilla_hex_color(hex);
    }
    let rgba = match name.to_ascii_lowercase().as_str() {
        "red" => [255, 73, 66, 255],
        "orange" => [255, 180, 47, 255],
        "yellow" => [255, 239, 30, 255],
        "green" => [79, 230, 70, 255],
        "blue" => [38, 96, 255, 255],
        "indigo" => [75, 0, 130, 255],
        "violet" => [160, 119, 255, 255],
        "black" => [0, 0, 0, 255],
        "white" => [255, 255, 255, 255],
        "magenta" => [221, 92, 249, 255],
        "darkmagenta" => [142, 33, 144, 255],
        "cyan" => [0, 220, 233, 255],
        "darkcyan" => [0, 137, 165, 255],
        "cornflowerblue" => [100, 149, 237, 255],
        "gray" => [160, 160, 160, 255],
        "lightgray" => [192, 192, 192, 255],
        "darkgray" => [128, 128, 128, 255],
        "darkgreen" => [0, 128, 0, 255],
        "pink" => [255, 162, 187, 255],
        "clear" => [0, 0, 0, 0],
        other => bail!("unknown Vanilla named Color '{other}'"),
    };
    Ok(rgba)
}

pub(crate) fn parse_vanilla_hex_color(hex: &str) -> Result<[u8; 4]> {
    fn nibble(value: u8) -> Result<u8> {
        match value {
            b'0'..=b'9' => Ok(value - b'0'),
            b'a'..=b'f' => Ok(value - b'a' + 10),
            b'A'..=b'F' => Ok(value - b'A' + 10),
            _ => bail!("invalid hexadecimal Color digit"),
        }
    }
    fn pair(a: u8, b: u8) -> Result<u8> { Ok((nibble(a)? << 4) | nibble(b)?) }
    let bytes = hex.as_bytes();
    match bytes.len() {
        3 | 4 => {
            let mut rgba = [0u8, 0, 0, 255];
            for index in 0..bytes.len() {
                let value = nibble(bytes[index])?;
                rgba[index] = (value << 4) | value;
            }
            Ok(rgba)
        }
        6 | 8 => {
            let mut rgba = [0u8, 0, 0, 255];
            for index in 0..(bytes.len() / 2) {
                rgba[index] = pair(bytes[index * 2], bytes[index * 2 + 1])?;
            }
            Ok(rgba)
        }
        _ => bail!("Vanilla hexadecimal Color must contain 3, 4, 6, or 8 digits"),
    }
}

fn parse_object_tile_damage_parameters(
    resolved: &ResolvedItemConfig,
    assets: &AssetDatabase,
) -> Result<ObjectTileDamageParameters> {
    let default_damage_table = JsonValue::String("/objects/defaultParameters.config:damageTable".to_owned());
    // ObjectDatabase compiles TileDamageParameters into ObjectConfig;
    // Object instance parameters do not replace this table/health/harvest
    // tuple through configValue().
    let damage_table = resolved.config.get("damageTable").unwrap_or(&default_damage_table);
    let source_path = resolved.definition.assets_config().unwrap_or(resolved.directory.as_ref());
    let damage = assets.fetch_json(source_path, damage_table)
        .context("resolve Object damageTable through Assets::fetchJson semantics")?;
    let factors = damage.get("damageFactors").and_then(JsonValue::as_object)
        .context("Object damageTable is missing damageFactors")?;
    let mut damage_factors = [0.0f32; 7];
    for (index, name) in ["protected", "plantish", "blockish", "beamish", "explosive", "fire", "tilling"]
        .into_iter().enumerate()
    {
        damage_factors[index] = factors.get(name).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
    }
    let recovery_per_second = damage.get("damageRecovery").and_then(JsonValue::as_f64)
        .context("Object damageTable.damageRecovery must be numeric")? as f32;
    let maximum_effect_time = damage.get("maximumEffectTime").and_then(JsonValue::as_f64).unwrap_or(1.5) as f32;
    let total_health = resolved.config.get("health").and_then(JsonValue::as_f64)
        .or_else(|| damage.get("totalHealth").and_then(JsonValue::as_f64)).unwrap_or(1.0) as f32;
    let required_harvest_level = resolved.config.get("harvestLevel").and_then(JsonValue::as_u64)
        .or_else(|| damage.get("harvestLevel").and_then(JsonValue::as_u64)).unwrap_or(1)
        .try_into().context("Object harvestLevel exceeds u32")?;
    if damage_factors.iter().any(|value| !value.is_finite() || *value < 0.0)
        || !recovery_per_second.is_finite() || recovery_per_second < 0.0
        || !maximum_effect_time.is_finite() || maximum_effect_time < 0.0
        || !total_health.is_finite() || total_health <= 0.0
    {
        bail!("Object tileDamageParameters must be finite and non-negative with positive totalHealth");
    }
    Ok(ObjectTileDamageParameters {
        damage_factors,
        recovery_per_second,
        maximum_effect_time,
        total_health,
        required_harvest_level,
    })
}

fn parse_drop_options(value: Option<&JsonValue>, preserve_explicit_empty: bool) -> Result<Vec<Vec<ItemDescriptor>>> {
    let Some(value) = value else { return Ok(Vec::new()); };
    let entries = value.as_array().context("Object drop options must be an array")?;
    if entries.is_empty() && preserve_explicit_empty { return Ok(vec![Vec::new()]); }
    entries.iter().enumerate().map(|(group_index, group)| {
        group.as_array().with_context(|| format!("Object drop options[{group_index}] must be an array"))?
            .iter().enumerate().map(|(item_index, item)| ItemDescriptor::parse(item)
                .with_context(|| format!("Object drop options[{group_index}][{item_index}]"))).collect()
    }).collect()
}

fn parse_f32(value: Option<&JsonValue>, default: f32, context: &str) -> Result<f32> {
    let value = value.and_then(JsonValue::as_f64).unwrap_or(f64::from(default));
    if !value.is_finite() || value < f32::MIN as f64 || value > f32::MAX as f64 { bail!("{context} must fit finite f32"); }
    Ok(value as f32)
}

fn parse_vec2_list(value: Option<&JsonValue>, default: Vec<[i32; 2]>, context: &str) -> Result<Vec<[i32; 2]>> {
    let Some(value) = value else { return Ok(default); };
    value.as_array().with_context(|| format!("{context} must be an array"))?.iter().enumerate()
        .map(|(index, value)| parse_vec2(Some(value), &format!("{context}[{index}]"))).collect()
}

fn parse_vec2(value: Option<&JsonValue>, context: &str) -> Result<[i32; 2]> {
    let values = value.and_then(JsonValue::as_array).with_context(|| format!("{context} must be [x, y]"))?;
    if values.len() != 2 { bail!("{context} must contain two entries"); }
    // jsonToVec2I -> Json::toInt: floats are truncated (tombthing1 uses 1.5).
    let int = |v: &JsonValue| v.as_i64().or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64));
    let x = int(&values[0]).with_context(|| format!("{context}[0] must be a number"))?;
    let y = int(&values[1]).with_context(|| format!("{context}[1] must be a number"))?;
    Ok([i32::try_from(x).with_context(|| format!("{context}[0] exceeds i32"))?, i32::try_from(y).with_context(|| format!("{context}[1] exceeds i32"))?])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::protocol::data_stream::DataReader;

    #[test]
    fn both_sides_of_a_dual_image_keep_the_orientation_settings() {
        let config = serde_json::json!({"orientations": [
            {"dualImage": "01back.png", "metaBoundBox": [-10, -10, 70, 70]},
            {"image": "other.png"},
        ]});
        for (index, direction) in [(0, "left"), (1, "right")] {
            let orientation = object_orientation(&config, index).unwrap();
            assert_eq!(orientation["direction"], direction);
            assert_eq!(object_meta_bound_box(&orientation, &[]), [-10.0, -10.0, 70.0, 70.0]);
        }
        assert_eq!(object_orientation(&config, 2).unwrap()["image"], "other.png");
        assert!(object_orientation(&config, 3).is_none());
    }

    #[test]
    fn object_delta_targets_vanilla_interactive_and_image_keys() {
        let state = ObjectState {
            id: 1, entity_id: Some(2), object_name: Arc::from("crop"), parameters: serde_json::json!({}),
            position: [1, 2], kind: ObjectAuthorityKind::Farmable,
            orientation: ObjectOrientationAuthority { spaces: vec![[0, 0]], anchors: Vec::new(), anchor_any: false },
            material_spaces: Vec::new(), interactive: true,
            image_keys: BTreeMap::from([(Arc::from("stage"), Arc::from("2"))]),
            base_runtime: BaseObjectRuntime::default(),
            light_source_color: [1.0, 0.5, 0.25, 1.0], unique_id: None,
            rooting: false,
            unbreakable: false, smash_on_break: false, has_object_item: true,
            tile_damage_parameters: ObjectTileDamageParameters::default(),
            tile_damage_state: ObjectTileDamageState::default(),
            retain_object_parameters_in_item: false, break_drop_pool: None, smash_drop_pool: None,
            break_drop_options: Vec::new(), smash_drop_options: Vec::new(), farmable: None,
            wire_store_data: vec![1], wire_first_net_state: vec![1], revision: 0, script_storage: JsonValue::Null, input_wire_nodes: Vec::new(), output_wire_nodes: Vec::new(),
        };
        let delta = object_delta(&state).unwrap();
        let mut reader = DataReader::new(&delta);
        assert!(!reader.read_bool().unwrap()); // no interpolation timestamp
        assert_eq!(reader.read_vlq_u64().unwrap(), 3); // interactive element index 2 + 1
        assert!(reader.read_bool().unwrap());
        assert_eq!(reader.read_vlq_u64().unwrap(), 10); // imageKeys element index 9 + 1
        assert_eq!(reader.read_vlq_u64().unwrap(), 2); // NetElementMap change list
        assert_eq!(reader.read_u8().unwrap(), 0); // SetChange
        assert_eq!(reader.read_string().unwrap(), "stage");
        assert_eq!(reader.read_string().unwrap(), "2");
        assert_eq!(reader.read_vlq_u64().unwrap(), 0); // map change terminator
        assert_eq!(reader.read_vlq_u64().unwrap(), 11); // soundEffectEnabled index 10 + 1
        assert!(reader.read_bool().unwrap());
        assert_eq!(reader.read_vlq_u64().unwrap(), 12); // light color index 11 + 1
        assert_eq!(reader.read_f32().unwrap(), 1.0);
        assert_eq!(reader.read_f32().unwrap(), 0.5);
        assert_eq!(reader.read_f32().unwrap(), 0.25);
        assert_eq!(reader.read_f32().unwrap(), 1.0);
        assert_eq!(reader.read_vlq_u64().unwrap(), 0); // group terminator
        reader.finish().unwrap();
    }
}

#[cfg(test)]
mod physics_object_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn physics_elements_are_sorted_and_use_parameters() {
        let config = json!({"objectType": "physics",
            "physicsForces": {"b": {"enabled": false}, "a": {}},
            "physicsCollisions": {"z": {"position": [1.5, 2.0], "collision": []}, "m": {"collision": [], "enabled": false}}});
        let net = PhysicsObjectNet::from_config(&config, &json!({})).unwrap().unwrap();
        let mut w = DataWriter::new();
        net.write(&mut w);
        let mut expected = vec![1u8, 0];
        expected.extend(0f32.to_be_bytes()); expected.extend(0f32.to_be_bytes()); expected.push(0);
        expected.extend(1.5f32.to_be_bytes()); expected.extend(2f32.to_be_bytes()); expected.push(1);
        assert_eq!(w.into_inner(), expected);
        assert!(PhysicsObjectNet::from_config(&json!({"objectType": "object"}), &json!({})).unwrap().is_none());
    }
}
