//! Server entity persistence (Vanilla `Monster::diskStore` / `Npc::diskStore`
//! + WorldStorage entity sectors), stored per World in `ServerEntities.json`.
//!
//! Persistent Monsters and NPCs (dungeon NPCs, colony tenants, scripted
//! spawns with `persistent`) survive World unload with their status, script
//! storage, items and Lua-set state. `generationActorsSpawned` records that
//! the dungeon actors of Generation.json were created once, so killed
//! dungeon NPCs and monsters stay dead like in Vanilla.

use super::*;
use crate::entity::{EntityHandle, ServerEntity, ServerEntityClass};
use serde_json::{Value, json};

// Vanilla Json::toUInt preserves all bits of signed wire integers.
fn stored_seed(record: &Value) -> Result<u64> {
    crate::assets::star_json::star_uint_cast(record.get("seed").context("stored entity seed")?)
        .context("stored entity seed")
}

#[test]
fn imported_entity_seed_preserves_wire_bits() {
    for seed in [0, i64::MAX as u64, 1u64 << 63, 10905495094069499027, u64::MAX] {
        assert_eq!(stored_seed(&json!({"seed": seed as i64})).unwrap(), seed);
        assert_eq!(stored_seed(&json!({"seed": seed})).unwrap(), seed);
    }
    assert!(stored_seed(&json!({})).is_err());
    assert!(stored_seed(&json!({"seed": null})).is_err());
}

const STORE_FILE: &str = "ServerEntities.json";
const MAX_STORE_BYTES: usize = 32 * 1024 * 1024;

pub(super) struct StoredEntities {
    pub generation_actors_spawned: bool,
    pub entities: Vec<Value>,
}

fn store_path(repository: &RustWorldRepository, world_key: &str) -> PathBuf {
    repository.runtime_directory(world_key).join(STORE_FILE)
}

pub(super) fn read_store(repository: &RustWorldRepository, world_key: &str) -> Result<Option<StoredEntities>> {
    let path = store_path(repository, world_key);
    let Some(bytes) = crate::world::writeback::load_json(repository.writeback().map(Arc::as_ref), &path)? else { return Ok(None); };
    if bytes.len() > MAX_STORE_BYTES { bail!("server entity store {} exceeds the safety limit", path.display()); }
    let value: Value = serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    if value.get("formatVersion").and_then(Value::as_u64) != Some(1) {
        bail!("unsupported server entity store version in {}", path.display());
    }
    Ok(Some(StoredEntities {
        generation_actors_spawned: value.get("generationActorsSpawned").and_then(Value::as_bool).unwrap_or(true),
        entities: value.get("entities").and_then(Value::as_array).cloned().unwrap_or_default(),
    }))
}

/// `Monster::diskStore` / `Npc::diskStore` plus the spawn record Flux needs
/// to regenerate the variant (class, type, seed, parameters, transform).
pub(super) fn disk_store(entity: &ServerEntity) -> Option<Value> {
    if !entity.persistent || entity.death_event_emitted { return None; }
    if entity.class == ServerEntityClass::Vehicle {
        // VehicleDatabase::diskStore.
        let vehicle = entity.vehicle.as_ref()?;
        if vehicle.should_destroy { return None; }
        return Some(json!({"class": "vehicle", "vehicle": vehicle.disk_store(entity.persistent, &entity.script_storage)}));
    }
    if entity.class == ServerEntityClass::Stagehand {
        // Stagehand::diskStore (config with position/uniqueId/scriptStorage).
        return Some(json!({"class": "stagehand", "config": crate::entity::stagehand::disk_store(entity)}));
    }
    if !matches!(entity.class, ServerEntityClass::Monster | ServerEntityClass::Critter | ServerEntityClass::Npc) { return None; }
    let c = entity.creature.as_ref()?;
    if c.combat.knocked_out || entity.status.stats.resource("health") <= 0.0 { return None; }
    let p = entity.transform.position;
    let v = entity.transform.velocity;
    let team = crate::combat::EntityDamageTeam::from_wire(c.team_type, c.team).ok()?;
    let mut record = json!({
        "class": match entity.class { ServerEntityClass::Npc => "npc", ServerEntityClass::Critter => "critter", _ => "monster" },
        "archetype": entity.archetype.as_ref(),
        "seed": entity.seed,
        "parameters": entity.parameters.as_ref(),
        "position": [p.x, p.y],
        "velocity": [v.x, v.y],
        "facing": entity.transform.facing,
        "uniqueId": entity.unique_id,
        "keepAlive": entity.keep_alive,
        "statusController": entity.status.disk_store(),
        "scriptStorage": entity.script_storage,
        "damageOnTouch": c.damage_on_touch,
        "aggressive": c.aggressive,
        "team": team.to_json(),
        "deathParticleBurst": c.death_particle,
        "deathSound": c.death_sound,
        "activeSkillName": c.active_skill_name,
        "dropPool": c.drop_pool,
        "name": c.name,
        "displayNametag": c.display_nametag,
        "isInteractive": c.interactive,
    });
    if entity.class != ServerEntityClass::Npc { record["monsterLevel"] = json!(c.level); }
    if let Some(npc) = c.npc.as_ref() {
        let hands: Vec<Value> = (0..2).map(|h| match &npc.active_items[h] {
            Some(item) => item.descriptor().to_json(),
            None => npc.hands[h].to_json(),
        }).collect();
        record["npc"] = json!({
            "aimPosition": npc.aim,
            "shifting": npc.shifting,
            "disableWornArmor": npc.disable_worn_armor,
            "deathParticleBurst": npc.death_particle,
            "dropPools": npc.drop_pools,
            "armor": npc.armor.iter().map(|d| d.to_json()).collect::<Vec<_>>(),
            "hands": hands,
            "statusText": npc.status_text,
        });
    }
    Some(record)
}

/// Monster(diskStore) / Npc(variant, diskStore): regenerate from the spawn
/// record, then apply the stored state before the wire entity is built.
pub(super) fn restore_one(
    runtime: &mut ServerEntityRuntime,
    arena: &mut EntityArena,
    root: &RustRoot,
    geometry: crate::game::WorldGeometry,
    world_level: f32,
    record: &Value,
) -> Result<EntityHandle> {
    let class = record.get("class").and_then(Value::as_str).context("stored entity class")?;
    if class == "vehicle" {
        let store = record.get("vehicle").context("stored vehicle")?;
        return spawn_vehicle_into(runtime, arena, root, geometry, VehicleSource::Stored(store), None).map(|(handle, _)| handle);
    }
    if class == "stagehand" {
        let config = record.get("config").cloned().context("stored stagehand config")?;
        return spawn_stagehand_into(runtime, arena, root, geometry, config, None).map(|(handle, _)| handle);
    }
    let archetype = record.get("archetype").and_then(Value::as_str).context("stored entity archetype")?;
    let seed = stored_seed(record)?;
    let parameters = record.get("parameters").cloned().unwrap_or_else(|| json!({}));
    let xy = |key: &str| record.get(key).and_then(Value::as_array)
        .map(|a| Vec2::new(a.first().and_then(Value::as_f64).unwrap_or(0.0) as f32, a.get(1).and_then(Value::as_f64).unwrap_or(0.0) as f32));
    let position = geometry.limit_f32(xy("position").context("stored entity position")?);
    let spec = match class {
        "npc" => root.entities().npc(archetype).with_context(|| format!("unknown NPC type '{archetype}'"))?
            .spawn_spec_with_parameters(seed, position, parameters),
        _ => root.entities().monster(archetype).with_context(|| format!("unknown monster type '{archetype}'"))?
            .spawn_spec_with_parameters(seed, position, parameters),
    };
    let (handle, _) = runtime.spawn(spec, crate::game::WorldStep(0), geometry)?;
    let result = (|| -> Result<()> {
        let entity = runtime.entity_mut(handle.id).context("restored entity disappeared")?;
        // Monster::m_monsterLevel overrides the World threat level.
        let level = record.get("monsterLevel").and_then(Value::as_f64).map_or(world_level, |l| l as f32);
        crate::entity::creature::prepare(entity, root, level)?;
        // NPC dungeon spawn shape applies the feet offset at prepare; the
        // stored position is already final.
        entity.transform.position = position;
        if let Some(v) = xy("velocity") { entity.transform.velocity = v; }
        if let Some(f) = record.get("facing").and_then(Value::as_i64) { entity.transform.facing = if f < 0 { -1 } else { 1 }; }
        entity.unique_id = record.get("uniqueId").and_then(Value::as_str).map(str::to_owned).or(entity.unique_id.take());
        entity.persistent = true;
        if let Some(k) = record.get("keepAlive").and_then(Value::as_bool) { entity.keep_alive = k; }
        entity.script_storage = record.get("scriptStorage").cloned().unwrap_or(Value::Null);
        if let Some(status) = record.get("statusController") {
            let database = root.entities().status_effects_arc();
            entity.status.disk_load(database.as_ref(), status)?;
        }
        entity.vitals.health = entity.status.stats.resource("health");
        let c = entity.creature.as_mut().context("restored entity has no actor state")?;
        let b = |key: &str| record.get(key).and_then(Value::as_bool);
        let s = |key: &str| record.get(key).and_then(Value::as_str).map(str::to_owned);
        if let Some(v) = b("damageOnTouch") { c.damage_on_touch = v; }
        if let Some(v) = b("aggressive") { c.aggressive = v; }
        if let Some(v) = b("displayNametag") { c.display_nametag = v; }
        if let Some(v) = b("isInteractive") { c.interactive = v; }
        if let Some(team) = record.get("team").and_then(|t| crate::combat::EntityDamageTeam::from_json(t).ok()) {
            c.team_type = team.team_type as u8;
            c.team = team.team;
        }
        if let Some(v) = s("deathParticleBurst") { c.death_particle = v; }
        if let Some(v) = s("deathSound") { c.death_sound = v; }
        if let Some(v) = s("activeSkillName") { c.active_skill_name = v; }
        if let Some(v) = record.get("dropPool").filter(|v| !v.is_null()) { c.drop_pool = v.clone(); }
        if let Some(name) = s("name") { c.name = Some(name); }
        if let (Some(npc), Some(stored)) = (c.npc.as_mut(), record.get("npc")) {
            if let Some(a) = stored.get("aimPosition").and_then(Value::as_array) {
                npc.aim = [a.first().and_then(Value::as_f64).unwrap_or(0.0) as f32, a.get(1).and_then(Value::as_f64).unwrap_or(0.0) as f32];
            }
            if let Some(v) = stored.get("shifting").and_then(Value::as_bool) { npc.shifting = v; }
            if let Some(v) = stored.get("disableWornArmor").and_then(Value::as_bool) { npc.disable_worn_armor = v; }
            npc.death_particle = stored.get("deathParticleBurst").and_then(Value::as_str).map(str::to_owned);
            npc.status_text = stored.get("statusText").and_then(Value::as_str).map(str::to_owned);
            if let Some(pools) = stored.get("dropPools").and_then(Value::as_array) {
                npc.drop_pools = pools.iter().filter_map(|p| p.as_str().map(str::to_owned)).collect();
            }
            // ArmorWearer / ToolUser diskLoad through setItemSlot.
            let armor = stored.get("armor").and_then(Value::as_array).cloned().unwrap_or_default();
            for (index, item) in armor.iter().enumerate().take(crate::entity::npc::ARMOR_SLOTS.len()) {
                let descriptor = crate::root::ItemDescriptor::parse(item).unwrap_or_else(|_| crate::root::ItemDescriptor::empty());
                npc.set_item_slot(root, crate::entity::npc::ARMOR_SLOTS[index], descriptor);
            }
            let hands = stored.get("hands").and_then(Value::as_array).cloned().unwrap_or_default();
            for (index, slot) in ["primary", "alt"].iter().enumerate() {
                let descriptor = hands.get(index).map(|d| crate::root::ItemDescriptor::parse(d).unwrap_or_else(|_| crate::root::ItemDescriptor::empty()))
                    .unwrap_or_else(crate::root::ItemDescriptor::empty);
                npc.set_item_slot(root, slot, descriptor);
            }
        }
        entity.mark_dirty();
        Ok(())
    })();
    if let Err(error) = result {
        let _ = runtime.despawn(handle);
        return Err(error);
    }
    match register_simulated_entity_wire(runtime, arena, root, handle, world_level) {
        Ok(_) => Ok(handle),
        Err(error) => { let _ = runtime.despawn(handle); Err(error) }
    }
}

/// `addEntity(Stagehand)`: spec, state, script storage and wire registration.
pub(super) fn spawn_stagehand_into(
    runtime: &mut ServerEntityRuntime,
    arena: &mut EntityArena,
    root: &RustRoot,
    geometry: crate::game::WorldGeometry,
    config: Value,
    position: Option<Vec2<f32>>,
) -> Result<(EntityHandle, crate::entity::EntityBroadcast)> {
    let (mut spec, state, storage) = crate::entity::stagehand::spawn_spec(root.entities(), config, position)?;
    spec.transform.position = geometry.limit_f32(spec.transform.position);
    let (handle, _) = runtime.spawn(spec, crate::game::WorldStep(0), geometry)?;
    if let Some(entity) = runtime.entity_mut(handle.id) {
        entity.stagehand = Some(Box::new(state));
        entity.script_storage = storage;
    }
    match register_stagehand_wire(runtime, arena, root, handle) {
        Ok(broadcast) => Ok((handle, broadcast)),
        Err(error) => { let _ = runtime.despawn(handle); Err(error) }
    }
}

/// Where a Vehicle comes from: `VehicleDatabase::create` (name, dynamic
/// config) or `VehicleDatabase::diskLoad`.
pub(super) enum VehicleSource<'a> {
    New { name: &'a str, position: Vec2<f32>, dynamic_config: Value },
    Stored(&'a Value),
}

pub(super) fn spawn_vehicle_into(
    runtime: &mut ServerEntityRuntime,
    arena: &mut EntityArena,
    root: &RustRoot,
    geometry: crate::game::WorldGeometry,
    source: VehicleSource<'_>,
    step: Option<crate::game::WorldStep>,
) -> Result<(EntityHandle, crate::entity::EntityBroadcast)> {
    let (name, position, dynamic_config, stored) = match source {
        VehicleSource::New { name, position, dynamic_config } => (name.to_owned(), position, dynamic_config, None),
        VehicleSource::Stored(store) => (
            store.get("name").and_then(Value::as_str).context("stored vehicle name")?.to_owned(),
            Vec2::new(0.0, 0.0),
            store.get("dynamicConfig").cloned().unwrap_or_else(|| json!({})),
            Some(store.get("state").context("stored vehicle state")?),
        ),
    };
    let (mut spec, mut state) = crate::entity::vehicle::spawn_spec(root, root.entities(), &name, position, dynamic_config)?;
    let mut storage = json!({});
    if let Some(stored) = stored {
        let (persistent, script_storage) = state.disk_load(stored)?;
        spec.persistent = persistent;
        storage = script_storage;
        spec.transform.position = Vec2::new(state.mc.position[0], state.mc.position[1]);
    }
    spec.transform.position = geometry.limit_f32(spec.transform.position);
    state.mc.set_position([spec.transform.position.x, spec.transform.position.y]);
    let (handle, _) = runtime.spawn(spec, step.unwrap_or(crate::game::WorldStep(0)), geometry)?;
    if let Some(entity) = runtime.entity_mut(handle.id) {
        entity.vehicle = Some(Box::new(state));
        entity.script_storage = storage;
    }
    let result = (|| {
        let entity = runtime.entity_mut(handle.id).context("vehicle disappeared after spawn")?;
        let wire = crate::entity::wire::build_server_wire_entity(entity, root)?;
        let last_wire = std::sync::Arc::new(entity.vehicle.as_ref().unwrap().net_state()?);
        entity.vehicle.as_mut().unwrap().last_wire = Some(last_wire);
        arena.register_server_entity_with_snapshot(wire.create, Some(wire.current_delta))
    })();
    match result {
        Ok(broadcast) => Ok((handle, broadcast)),
        Err(error) => { let _ = runtime.despawn(handle); Err(error) }
    }
}

/// Wire registration of a live Stagehand (fresh or prepared by
/// `world.spawnStagehand`).
pub(super) fn register_stagehand_wire(
    runtime: &mut ServerEntityRuntime,
    arena: &mut EntityArena,
    root: &RustRoot,
    handle: EntityHandle,
) -> Result<crate::entity::EntityBroadcast> {
    let entity = runtime.entity_mut(handle.id).context("stagehand disappeared after spawn")?;
    let wire = crate::entity::wire::build_server_wire_entity(entity, root)?;
    let last_wire = std::sync::Arc::new(crate::entity::stagehand::state(entity));
    if let Some(stagehand) = entity.stagehand.as_mut() { stagehand.last_wire = Some(last_wire); }
    arena.register_server_entity_with_snapshot(wire.create, Some(wire.current_delta))
}

pub(super) fn restore_entities(
    runtime: &mut ServerEntityRuntime,
    arena: &mut EntityArena,
    root: &RustRoot,
    geometry: crate::game::WorldGeometry,
    world_level: f32,
    stored: &StoredEntities,
) -> usize {
    let mut restored = 0usize;
    for record in &stored.entities {
        match restore_one(runtime, arena, root, geometry, world_level, record) {
            Ok(_) => restored += 1,
            Err(error) => tracing::warn!(%error, archetype = ?record.get("archetype"), "stored server entity could not be restored"),
        }
    }
    restored
}

/// One entity of a World as Vanilla stores it: position (for its sector),
/// uniqueId (for the unique index) and the versioned diskStore.
pub struct VanillaEntityStore {
    pub position: [f32; 2],
    pub unique_id: Option<String>,
    pub store: crate::world::vanilla_storage::VersionedJson,
}

fn record_position(record: &Value) -> Option<[f32; 2]> {
    let candidates = [record.get("position"), record.pointer("/config/position"),
        record.pointer("/vehicle/movement/position"), record.pointer("/vehicle/position")];
    candidates.into_iter().flatten().find_map(|p| {
        let a = p.as_array()?;
        Some([a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32])
    })
}

/// A stored Flux record as a Vanilla record. Stored NPCs keep only Flux's
/// spawn record (no variant) and are left out.
fn record_vanilla_store(record: &Value, assets: &crate::assets::AssetDatabase) -> Result<Option<VanillaEntityStore>> {
    let (kind, content) = match record.get("class").and_then(Value::as_str) {
        Some("vehicle") => ("VehicleEntity", record["vehicle"].clone()),
        Some("stagehand") => ("StagehandEntity", record["config"].clone()),
        Some("monster" | "critter") => ("MonsterEntity", vanilla::monster_store(record)),
        _ => { tracing::debug!(archetype = ?record.get("archetype"), "stored NPC has no Vanilla record until it loads"); return Ok(None); }
    };
    let Some(position) = record_position(record) else { return Ok(None); };
    Ok(Some(VanillaEntityStore {
        position,
        unique_id: record.get("uniqueId").and_then(Value::as_str).map(str::to_owned)
            .or_else(|| content.get("uniqueId").and_then(Value::as_str).map(str::to_owned)),
        store: crate::world::vanilla_storage::VersionedJson::current(assets, kind, content)?,
    }))
}

/// Vanilla records of a World that is not loaded (from ServerEntities.json).
pub fn stored_vanilla_entity_stores(repository: &RustWorldRepository, world_key: &str, assets: &crate::assets::AssetDatabase) -> Result<Vec<VanillaEntityStore>> {
    let Some(stored) = read_store(repository, world_key)? else { return Ok(Vec::new()); };
    let mut out = Vec::new();
    for record in &stored.entities {
        if let Some(store) = record_vanilla_store(record, assets)? { out.push(store); }
    }
    Ok(out)
}

/// Write the ServerEntities.json of a World that is not loaded (an
/// imported World: its entities restore when it loads).
/// `generation_actors_spawned`: false when the World's Generation.json still
/// has actors to spawn on the first load.
pub fn write_stored_records(repository: &RustWorldRepository, world_key: &str, entities: Vec<Value>, generation_actors_spawned: bool) -> Result<()> {
    let bytes = serde_json::to_vec(&json!({"formatVersion": 1, "generationActorsSpawned": generation_actors_spawned, "entities": entities}))?;
    if bytes.len() > MAX_STORE_BYTES { bail!("server entity store exceeds the safety limit"); }
    let path = store_path(repository, world_key);
    crate::world::writeback::save_json(repository.writeback().map(Arc::as_ref), &path, bytes)
}

impl RustWorldRuntime {
    /// Every persistent server entity (loaded or stored with an unloaded
    /// sector) as a Vanilla record. Stored NPCs keep only Flux's spawn
    /// record and are left out until their sector loads.
    pub fn vanilla_entity_stores(&self) -> Result<Vec<VanillaEntityStore>> {
        let root = self.root.as_ref().context("World has no root")?;
        let assets = root.assets();
        let mut out = Vec::new();
        for entity in self.server_entities.entities() {
            let Some(store) = vanilla::disk_store(entity, assets) else { continue; };
            let p = entity.transform.position;
            out.push(VanillaEntityStore { position: [p.x, p.y], unique_id: entity.unique_id.clone(), store: store? });
        }
        for record in self.stored_entities.values().flatten() {
            if let Some(store) = record_vanilla_store(record, assets)? { out.push(store); }
        }
        Ok(out)
    }

    /// Copy every persistent entity's Lua `storage` into the entity so the
    /// next store write carries it (Vanilla getScriptStorage at diskStore).
    pub fn sync_entity_script_storage(&mut self, lua: &mut WorldGameplayLuaRuntime) {
        let ids: Vec<_> = self.server_entities.entities()
            .filter(|e| e.persistent && e.script.as_ref().is_some_and(|s| s.scripted()))
            .map(|e| e.handle.id).collect();
        for id in ids {
            match lua.entity_storage(id.0) {
                Ok(Some(storage)) => if let Some(entity) = self.server_entities.entity_mut(id) { entity.script_storage = storage; },
                Ok(None) => {}
                Err(error) => tracing::debug!(entity_id = id.0, %error, "entity script storage not readable"),
            }
        }
    }

    /// Write ServerEntities.json (atomic through the write-back store when
    /// present, else temp file + rename).
    pub(super) fn persist_server_entities(&self) -> Result<()> {
        let Some(storage) = self.storage.as_ref() else { return Ok(()); };
        let mut entities: Vec<Value> = self.server_entities.entities().filter_map(disk_store).collect();
        entities.extend(self.stored_entities.values().flatten().cloned());
        let bytes = serde_json::to_vec(&json!({
            "formatVersion": 1,
            "generationActorsSpawned": true,
            "entities": entities,
        }))?;
        if bytes.len() > MAX_STORE_BYTES { bail!("server entity store exceeds the safety limit"); }
        let path = store_path(&storage.repository, &storage.metadata.world_key);
        crate::world::writeback::save_json(storage.repository.writeback().map(Arc::as_ref), &path, bytes)
    }
}

/// Vanilla entity records (`<Entity>::diskStore`, what WorldStorage keeps in
/// entity sectors and a client keeps in its `.shipworld`) and Flux's own
/// ServerEntities.json records. Flux keeps its format on disk; these are
/// used where a world crosses to or from a Vanilla client (the ship).
pub mod vanilla {
    use super::*;
    use crate::assets::AssetDatabase;
    use crate::world::vanilla_storage::{item_from_store, item_store, VersionedJson};

    const HUMANOID_STATES: [&str; 10] = ["idle", "walk", "run", "jump", "fall", "swim", "swimIdle", "duck", "sit", "lay"];
    const HUMANOID_EMOTES: [&str; 14] = ["Idle", "Blabbering", "Shouting", "Happy", "Sad", "NEUTRAL", "Laugh",
        "Annoyed", "Oh", "OOOH", "Blink", "Wink", "Eat", "Sleep"];
    const ARMOR_KEYS: [&str; 8] = ["headItem", "chestItem", "legsItem", "backItem",
        "headCosmeticItem", "chestCosmeticItem", "legsCosmeticItem", "backCosmeticItem"];

    fn direction(facing: Option<i64>) -> &'static str { if facing.unwrap_or(1) < 0 { "left" } else { "right" } }
    fn object_or_empty(v: Option<&Value>) -> Value { v.filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({})) }

    /// `ActorMovementController::storeState`.
    fn movement_state(record: &Value) -> Value {
        let dir = direction(record.get("facing").and_then(Value::as_i64));
        json!({
            "position": record.get("position").cloned().unwrap_or(json!([0.0, 0.0])),
            "velocity": record.get("velocity").cloned().unwrap_or(json!([0.0, 0.0])),
            "rotation": 0.0, "movingDirection": dir, "facingDirection": dir, "crouching": false,
        })
    }

    /// Vanilla record of a live Flux entity: (entity identifier, content).
    pub fn disk_store(entity: &ServerEntity, assets: &AssetDatabase) -> Option<Result<VersionedJson>> {
        let record = super::disk_store(entity)?;
        let class = record.get("class").and_then(Value::as_str).unwrap_or("");
        let (kind, content) = match class {
            "vehicle" => ("VehicleEntity", record["vehicle"].clone()),
            "stagehand" => ("StagehandEntity", record["config"].clone()),
            "npc" => {
                let npc = entity.creature.as_ref()?.npc.as_ref()?;
                match npc_store(&record, npc, assets) { Ok(c) => ("NpcEntity", c), Err(e) => return Some(Err(e)) }
            }
            _ => ("MonsterEntity", monster_store(&record)),
        };
        Some(VersionedJson::current(assets, kind, content))
    }

    /// `Monster::diskStore` from a Flux record.
    pub fn monster_store(record: &Value) -> Value {
        json!({
            "monsterLevel": record.get("monsterLevel").cloned().unwrap_or(Value::Null),
            "movementState": movement_state(record),
            "statusController": record.get("statusController").cloned().unwrap_or(Value::Null),
            "damageOnTouch": record.get("damageOnTouch").cloned().unwrap_or(json!(false)),
            "aggressive": record.get("aggressive").cloned().unwrap_or(json!(false)),
            "deathParticleBurst": record.get("deathParticleBurst").cloned().unwrap_or(json!("")),
            "deathSound": record.get("deathSound").cloned().unwrap_or(json!("")),
            "activeSkillName": record.get("activeSkillName").cloned().unwrap_or(json!("")),
            "dropPool": record.get("dropPool").cloned().unwrap_or(Value::Null),
            "effectEmitter": {"activeSources": []},
            "monsterVariant": {"type": record["archetype"], "seed": record["seed"], "uniqueParameters": object_or_empty(record.get("parameters"))},
            "scriptStorage": object_or_empty(record.get("scriptStorage")),
            "uniqueId": record.get("uniqueId").cloned().unwrap_or(Value::Null),
            "team": record.get("team").cloned().unwrap_or(Value::Null),
        })
    }

    fn npc_store(record: &Value, npc: &crate::entity::npc::NpcState, assets: &AssetDatabase) -> Result<Value> {
        let stored = record.get("npc").cloned().unwrap_or_else(|| json!({}));
        let mut armor = serde_json::Map::new();
        for (key, item) in ARMOR_KEYS.iter().zip(npc.armor.iter()) {
            if !item.is_empty() { armor.insert((*key).into(), item_store(assets, item)?); }
        }
        let mut tools = serde_json::Map::new();
        let hands = stored.get("hands").and_then(Value::as_array).cloned().unwrap_or_default();
        for (key, hand) in ["primaryHandItem", "altHandItem"].iter().zip(hands.iter()) {
            let item = crate::root::ItemDescriptor::parse(hand)?;
            if !item.is_empty() { tools.insert((*key).into(), item_store(assets, &item)?); }
        }
        let items = npc.items.iter().map(|(slot, item)| Ok((slot.clone(), item_store(assets, item)?)))
            .collect::<Result<serde_json::Map<_, _>>>()?;
        let team_type = crate::combat::TeamType::from_u8(npc.variant_team_type).map(|t| t.name()).unwrap_or("enemy");
        Ok(json!({
            "npcVariant": {
                "species": npc.species, "typeName": npc.type_name, "level": npc.level, "seed": npc.seed,
                "overrides": npc.overrides, "initialScriptDelta": npc.initial_script_delta,
                "humanoidIdentity": npc.identity, "items": items,
                "persistent": npc.variant_persistent, "keepAlive": npc.variant_keep_alive,
                "damageTeam": npc.variant_team, "damageTeamType": team_type,
            },
            "movementController": movement_state(record),
            "statusController": record.get("statusController").cloned().unwrap_or(Value::Null),
            "armor": armor,
            "tools": tools,
            "aimPosition": npc.aim,
            "humanoidState": HUMANOID_STATES.get(npc.humanoid_state as usize).copied().unwrap_or("idle"),
            "humanoidEmoteState": HUMANOID_EMOTES.get(npc.emote as usize).copied().unwrap_or("Idle"),
            "isInteractive": record.get("isInteractive").cloned().unwrap_or(json!(false)),
            "shifting": npc.shifting,
            "damageOnTouch": record.get("damageOnTouch").cloned().unwrap_or(json!(false)),
            "effectEmitter": {"activeSources": []},
            "disableWornArmor": npc.disable_worn_armor,
            "scriptStorage": object_or_empty(record.get("scriptStorage")),
            "uniqueId": record.get("uniqueId").cloned().unwrap_or(Value::Null),
            "team": record.get("team").cloned().unwrap_or(Value::Null),
            "deathParticleBurst": npc.death_particle,
            "dropPools": npc.drop_pools,
            "aggressive": record.get("aggressive").cloned().unwrap_or(json!(false)),
        }))
    }

    /// Flux record (for `restore_one`) of a Vanilla entity record. None for
    /// entity kinds Flux keeps elsewhere (objects, item drops, plants).
    pub fn flux_record(entity: &VersionedJson) -> Result<Option<Value>> {
        let c = &entity.content;
        let movement = |key: &str| c.get(key).cloned().unwrap_or(Value::Null);
        let facing = |m: &Value| if m.get("facingDirection").and_then(Value::as_str) == Some("left") { -1 } else { 1 };
        Ok(Some(match entity.identifier.as_str() {
            "VehicleEntity" => json!({"class": "vehicle", "vehicle": c}),
            "StagehandEntity" => json!({"class": "stagehand", "config": c}),
            "MonsterEntity" => {
                let m = movement("movementState");
                let variant = c.get("monsterVariant").context("Monster diskStore monsterVariant")?;
                json!({
                    "class": "monster",
                    "archetype": variant.get("type").context("monsterVariant type")?,
                    "seed": variant.get("seed").context("monsterVariant seed")?,
                    "parameters": object_or_empty(variant.get("uniqueParameters")),
                    "position": m["position"], "velocity": m["velocity"], "facing": facing(&m),
                    "uniqueId": c.get("uniqueId"), "statusController": c.get("statusController"),
                    "scriptStorage": c.get("scriptStorage"), "damageOnTouch": c.get("damageOnTouch"),
                    "aggressive": c.get("aggressive"), "team": c.get("team"),
                    "deathParticleBurst": c.get("deathParticleBurst"), "deathSound": c.get("deathSound"),
                    "activeSkillName": c.get("activeSkillName"), "dropPool": c.get("dropPool"),
                    "monsterLevel": c.get("monsterLevel"),
                })
            }
            "NpcEntity" => {
                let m = movement("movementController");
                let v = c.get("npcVariant").context("Npc diskStore npcVariant")?;
                let item = |store: Option<&Value>| -> Result<Value> {
                    Ok(store.map(item_from_store).transpose()?.unwrap_or_else(crate::root::ItemDescriptor::empty).to_json())
                };
                let armor = ARMOR_KEYS.iter().map(|k| item(c.get("armor").and_then(|a| a.get(*k)))).collect::<Result<Vec<_>>>()?;
                let hands = ["primaryHandItem", "altHandItem"].iter().map(|k| item(c.get("tools").and_then(|a| a.get(*k)))).collect::<Result<Vec<_>>>()?;
                // The stored humanoid identity is the one the seed gives; an
                // identity override (if any) is part of the overrides.
                json!({
                    "class": "npc",
                    "archetype": v.get("typeName").context("npcVariant typeName")?,
                    "seed": v.get("seed").context("npcVariant seed")?,
                    "parameters": {"species": v.get("species"), "typeName": v.get("typeName"), "level": v.get("level"),
                        "seed": v.get("seed"), "parameters": object_or_empty(v.get("overrides"))},
                    "position": m["position"], "velocity": m["velocity"], "facing": facing(&m),
                    "uniqueId": c.get("uniqueId"), "keepAlive": v.get("keepAlive"),
                    "statusController": c.get("statusController"), "scriptStorage": c.get("scriptStorage"),
                    "damageOnTouch": c.get("damageOnTouch"), "aggressive": c.get("aggressive"), "team": c.get("team"),
                    "isInteractive": c.get("isInteractive"),
                    "npc": {
                        "aimPosition": c.get("aimPosition"), "shifting": c.get("shifting"),
                        "disableWornArmor": c.get("disableWornArmor"), "deathParticleBurst": c.get("deathParticleBurst"),
                        "dropPools": c.get("dropPools"), "armor": armor, "hands": hands,
                    },
                })
            }
            _ => return Ok(None),
        }))
    }
}
