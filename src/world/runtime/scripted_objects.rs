//! Master-side Object scripts and NetworkedAnimator (`Object::init` /
//! `Object::update` / `Object::interact` / `Object::receiveMessage`).
//!
//! Objects whose config has `scripts` or an `animation` get a
//! `ScriptedObject`: the master state Lua mutates (`ObjectFrameState`) plus a
//! NetElement model of the Object group. The model has one entry per Vanilla
//! Object NetElement in registration order; fields Flux does not drive yet are
//! constant placeholders, so a group delta between two models carries exactly
//! the changed elements with the right indexes:
//!
//! 0 parameters, 1 uniqueId, 2 interactive, 3 materialSpaces, 4 xTile,
//! 5 yTile, 6 direction, 7 health, 8 orientationIndex, 9 imageKeys,
//! 10 soundEffectEnabled, 11 lightSourceColor, 12 newChatMessageEvent,
//! 13 chatMessage, 14 chatPortrait, 15 chatConfig, then per input node and
//! per output node (connections, state), then offeredQuests, turnInQuests,
//! damageSources, scriptedAnimationParameters, tileDamageStatus,
//! networkedAnimator.
//!
//! Clients that already know the Object get the delta against the last
//! published model; a client that starts monitoring it gets the delta against
//! the EntityCreate baseline (without replaying one-shot sound signals).

use super::*;
use crate::entity::net_state::{self as net, NetState};
use crate::gameplay_lua::world_runtime::{ObjectFrameState, ObjectScriptSpec, ObjectWireNode};
use serde_json::Value as JsonValue;

/// Object scripts write their `storage` to disk at most this often.
const STORAGE_SYNC_STEPS: u64 = 600;

/// `scripted_objects` key bit for ContainerObjects. Generic Object ids and
/// Container ids come from separate registries; this keeps them apart.
pub(super) const CONTAINER_SCRIPT_KEY: u64 = 1 << 63;

/// Inputs shared by generic Objects and ContainerObjects (Vanilla
/// `ContainerObject` is an `Object`: same init/update/message/storage).
struct ScriptedSource {
    key: u64,
    container_id: Option<u64>,
    entity_id: i32,
    object_name: Arc<str>,
    resolved: crate::item::ResolvedItemConfig,
    wire_first_net_state: Vec<u8>,
    position: [i32; 2],
    spaces: Vec<[i32; 2]>,
    interactive: bool,
    light_color: [f32; 4],
    parameters: JsonValue,
    input_wire_nodes: Vec<crate::world::wiring::WireNodeState>,
    output_wire_nodes: Vec<crate::world::wiring::WireNodeState>,
    script_storage: JsonValue,
    unique_id: Option<String>,
    image_keys: BTreeMap<Arc<str>, Arc<str>>,
}

#[derive(Debug)]
pub(crate) struct ScriptedObject {
    pub(super) object_id: u64,
    pub(super) entity_id: i32,
    /// Object type name for TickTracing hot keys.
    pub(super) trace_name: Arc<str>,
    /// Tile position: scripts run only while it is near a client.
    pub(super) tile_position: [i32; 2],
    pub(super) spec: Option<ObjectScriptSpec>,
    pub(super) config: Arc<JsonValue>,
    pub(super) frame: Option<ObjectFrameState>,
    pub(super) unique_id: Option<String>,
    pub(super) script_failed: bool,
    pub(super) baseline: NetState,
    pub(super) published: NetState,
    pub(super) last_storage_sync: u64,
    /// `jsonMerge(config.touchDamage, orientation.touchDamage)`, parsed once
    /// (None when the Object has no touch damage).
    pub(super) touch_damage: Option<crate::combat::DamageSource>,
    /// Object damage team (config `damageTeam`, else Environment).
    pub(super) team: crate::combat::EntityDamageTeam,
    /// ContainerObject: its Container id (the map key is
    /// `CONTAINER_SCRIPT_KEY | id`). None for generic Objects.
    pub(super) container_id: Option<u64>,
    /// ContainerObject image keys (`Object::init` color). Generic Objects
    /// read theirs from the ObjectService.
    pub(super) container_image_keys: BTreeMap<Arc<str>, Arc<str>>,
    /// ContainerObject NetElements appended after Object's: opened,
    /// crafting, craftingProgress, itemsNetState.
    pub(super) container_elements: Option<[Vec<u8>; 4]>,
}

/// Lends scripted Object master state to the Lua host for nested
/// `world.callScriptedEntity` calls (see `ObjectFrameLender`).
pub(super) struct ScriptedObjectLender<'a> {
    pub(super) objects: &'a mut BTreeMap<u64, ScriptedObject>,
    pub(super) entities: &'a BTreeMap<i32, u64>,
    pub(super) dirty: &'a mut BTreeSet<i32>,
}

impl crate::gameplay_lua::ObjectFrameLender for ScriptedObjectLender<'_> {
    fn take_object(&mut self, entity_id: i32) -> Option<crate::gameplay_lua::LentObject> {
        let scripted = self.objects.get_mut(self.entities.get(&entity_id)?)?;
        if scripted.script_failed || scripted.spec.is_none() { return None; }
        Some(crate::gameplay_lua::LentObject {
            object: scripted.frame.take()?,
            unique_id: scripted.unique_id.clone(),
            config: scripted.config.clone(),
        })
    }

    fn return_object(&mut self, entity_id: i32, object: ObjectFrameState, unique_id: Option<String>, failed: bool) {
        let Some(scripted) = self.entities.get(&entity_id).and_then(|id| self.objects.get_mut(id)) else { return; };
        scripted.frame = Some(object);
        scripted.unique_id = unique_id;
        scripted.script_failed |= failed;
        // Any script call may change replicated state: publish on its tick.
        self.dirty.insert(entity_id);
    }
}

/// Placeholder for NetElements Flux does not drive: equal in every model,
/// so never part of a delta.
fn untracked() -> NetState { NetState::scalar(Vec::new()) }

/// Sentinel baseline for fields every joining client must receive, because
/// the EntityCreate bytes may hold pre-`Object::init` values.
fn always_sent_scalar() -> NetState { NetState::scalar(vec![0xff, 0xfe]) }
fn always_sent_map() -> NetState { NetState::Map(Arc::from([0xffu8, 0xfe].as_slice())) }

fn string_map_store<'a>(entries: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<u8> {
    let entries = entries.into_iter().collect::<Vec<_>>();
    net::bytes(|w| {
        w.write_vlq_u64(entries.len() as u64);
        for (key, value) in entries {
            w.write_u8(0);
            w.write_string(key);
            w.write_string(value);
        }
    })
}

fn json_map_store<'a>(entries: impl IntoIterator<Item = (&'a str, &'a JsonValue)>) -> Result<Vec<u8>> {
    let mut writer = crate::network::protocol::data_stream::DataWriter::new();
    crate::network::protocol::net_element::write_string_json_map(&mut writer, entries)?;
    Ok(writer.into_inner())
}

/// `Object::m_newChatMessageEvent` (a NetElementEvent counter) in the model.
const CHAT_EVENT_FIELD: usize = 12;

/// A joining client must load the chat event counter as part of its
/// initial state (Vanilla `Object::getNetStates(initial)` then ignores the
/// occurrence). Sent in the join delta it would replay the last speech
/// bubble, so the join reference already carries the current value.
fn adopt_chat_event(reference: NetState, now: &NetState) -> NetState {
    match (reference, now) {
        (NetState::Group(mut fields), NetState::Group(now_fields))
            if fields.len() == now_fields.len() && fields.len() > CHAT_EVENT_FIELD =>
        {
            fields[CHAT_EVENT_FIELD] = now_fields[CHAT_EVENT_FIELD].clone();
            NetState::Group(fields)
        }
        (reference, _) => reference,
    }
}

/// Replace the `Signal` leaves of `base` with those of `now`, so a delta
/// against the result never contains already-played one-shot events.
fn adopt_signals(base: &NetState, now: &NetState) -> NetState {
    match (base, now) {
        (NetState::Signal { .. }, NetState::Signal { .. }) => now.clone(),
        (NetState::Group(base_fields), NetState::Group(now_fields)) if base_fields.len() == now_fields.len() => {
            NetState::Group(base_fields.iter().zip(now_fields).map(|(b, n)| adopt_signals(b, n)).collect())
        }
        _ => base.clone(),
    }
}

impl ScriptedObject {
    /// Input and output nodes as the diskStore keeps them; None without any.
    fn stored_wire_nodes(&self) -> Option<(Vec<crate::world::wiring::WireNodeState>, Vec<crate::world::wiring::WireNodeState>)> {
        let frame = self.frame.as_ref()?;
        if frame.input_nodes.is_empty() && frame.output_nodes.is_empty() { return None; }
        let save = |nodes: &[ObjectWireNode]| nodes.iter().map(|node| crate::world::wiring::WireNodeState {
            connections: node.connections.clone(),
            state: node.level,
        }).collect::<Vec<_>>();
        Some((save(&frame.input_nodes), save(&frame.output_nodes)))
    }

    fn model(&self, image_keys: &BTreeMap<Arc<str>, Arc<str>>) -> Result<NetState> {
        let object = self.frame.as_ref().context("scripted Object frame is executing")?;
        let mut fields = Vec::with_capacity(22 + 2 * (object.input_nodes.len() + object.output_nodes.len()));
        fields.push(NetState::Map(json_map_store(object.parameters.iter().map(|(k, v)| (k.as_str(), v)))?.into()));
        fields.push(untracked()); // uniqueId
        fields.push(net::boolean(object.interactive));
        fields.push(match &object.material_spaces {
            Some(spaces) => NetState::scalar(net::bytes(|w| {
                w.write_vlq_u64(spaces.len() as u64);
                for (position, material) in spaces {
                    w.write_i32(position[0]);
                    w.write_i32(position[1]);
                    w.write_u16(*material);
                }
            })),
            None => untracked(),
        });
        for _ in 4..=6 { fields.push(untracked()); }
        // m_health: Object::applyDamage / object.setHealth change it.
        fields.push(net::float(object.health));
        fields.push(untracked()); // orientationIndex
        fields.push(NetState::Map(string_map_store(image_keys.iter().map(|(k, v)| (k.as_ref(), v.as_ref()))).into()));
        fields.push(net::boolean(object.sound_effect_enabled));
        fields.push(NetState::scalar(net::bytes(|w| { for channel in object.light_color { w.write_f32(channel); } })));
        debug_assert_eq!(fields.len(), CHAT_EVENT_FIELD);
        fields.push(net::uint(object.chat_counter));
        fields.push(net::string(&object.chat_message));
        fields.push(net::string(&object.chat_portrait));
        fields.push(NetState::scalar(net::bytes(|w| { let _ = w.write_json(&object.chat_config); })));
        for node in object.input_nodes.iter().chain(&object.output_nodes) {
            fields.push(NetState::scalar(net::bytes(|w| {
                crate::world::wiring::write_connection_list(w, &node.connections);
            })));
            fields.push(net::boolean(node.level));
        }
        // offeredQuests / turnInQuests: untracked until a script sets them.
        fields.push(match self.frame.as_ref().and_then(|f| f.offered_quests.clone()) {
            Some(bytes) => NetState::scalar(bytes),
            None => untracked(),
        });
        fields.push(match self.frame.as_ref().and_then(|f| f.turn_in_quests.clone()) {
            Some(list) => NetState::scalar(net::bytes(|w| {
                w.write_vlq_u64(list.len() as u64);
                for q in &list { w.write_string(q); }
            })),
            None => untracked(),
        });
        fields.push(match self.frame.as_ref() {
            Some(frame) => NetState::scalar(crate::combat::source::write_damage_source_list(&frame.damage_sources)?),
            None => untracked(),
        });
        fields.push(NetState::Map(json_map_store(
            object.scripted_animation_parameters.iter().map(|(k, v)| (k.as_str(), v)),
        )?.into()));
        fields.push(untracked()); // tileDamageStatus
        fields.push(match &object.animator {
            Some(animator) => animator.net_state(),
            None => untracked(),
        });
        if let Some(physics) = self.frame.as_ref().and_then(|frame| frame.physics.as_ref()) {
            for enabled in physics.forces.values() { fields.push(net::boolean(*enabled)); }
            for (position, enabled) in physics.collisions.values() {
                fields.push(net::float(position[0]));
                fields.push(net::float(position[1]));
                fields.push(net::boolean(*enabled));
            }
        }
        if let Some(elements) = &self.container_elements {
            for element in elements { fields.push(NetState::scalar(element.clone())); }
        }
        Ok(NetState::Group(fields))
    }
}

impl RustWorldRuntime {
    /// Build the ScriptedObject for a live Object, if it has scripts or an
    /// animation. Called lazily from the scripted-object tick.
    pub(super) fn prepare_scripted_object(&self, object_id: u64, entity_id: i32) -> Result<Option<ScriptedObject>> {
        let service = self.objects.clone().context("Rust World has no generic Object service")?;
        let state = service.get(object_id).with_context(|| format!("unknown Object {object_id}"))?;
        if state.kind != crate::item::ObjectAuthorityKind::Generic { return Ok(None); }
        let resolved = service.resolved_config(object_id)?;
        self.build_scripted_object(ScriptedSource {
            key: object_id,
            container_id: None,
            entity_id,
            object_name: state.object_name.clone(),
            resolved,
            wire_first_net_state: state.wire_first_net_state.clone(),
            position: state.position,
            spaces: state.orientation.spaces.clone(),
            interactive: state.interactive,
            light_color: state.light_source_color,
            parameters: state.parameters.clone(),
            input_wire_nodes: state.input_wire_nodes.clone(),
            output_wire_nodes: state.output_wire_nodes.clone(),
            script_storage: state.script_storage.clone(),
            unique_id: state.unique_id.as_deref().map(str::to_owned),
            image_keys: state.image_keys.clone(),
        })
    }

    /// `ContainerObject::init` / `update` run `Object`'s script lifecycle.
    /// Only ContainerObjects with `scripts` or wire nodes take this path;
    /// the others keep the plain Container wire publication.
    pub(super) fn prepare_scripted_container(&self, container_id: u64, entity_id: i32) -> Result<Option<ScriptedObject>> {
        let service = self.containers.clone().context("Rust World has no Container service")?;
        let source = service.script_source(container_id)?;
        let root = self.root.as_ref().context("scripted ContainerObject requires RustRoot")?;
        let resolved = root.object_database().resolve_config(source.object_name.as_ref(), source.parameters.clone())
            .with_context(|| format!("resolve ObjectConfig '{}'", source.object_name))?;
        let has_scripts = resolved.config.get("scripts").and_then(JsonValue::as_array)
            .is_some_and(|scripts| !scripts.is_empty());
        // Wire nodes are master state too (see build_scripted_object).
        if !has_scripts && !super::wiring::declares_wire_nodes(&resolved.config) && !super::wiring::declares_wire_nodes(&source.parameters) {
            return Ok(None);
        }
        let header = crate::item::ObjectInitialHeader::decode(&source.wire_first_net_state)
            .context("decode ContainerObject initial state for its script")?;
        let orientations = crate::item::object::compile_object_placement_orientations(
            &resolved, root.gameplay().as_ref(), root.assets().as_ref(),
        )?;
        let spaces = header.orientation_index.and_then(|index| orientations.get(index))
            .or_else(|| orientations.first())
            .map(|selected| selected.orientation.spaces.clone())
            .unwrap_or_default();
        // Object::init: imageKeys.color = configValue("color", "default").
        let color = source.parameters.get("color").or_else(|| resolved.config.get("color"))
            .and_then(JsonValue::as_str).unwrap_or("default").to_owned();
        let light_color = crate::item::object::object_light_source_color(&resolved, &color)?;
        let image_keys = BTreeMap::from([(Arc::<str>::from("color"), Arc::<str>::from(color.as_str()))]);
        let mut scripted = self.build_scripted_object(ScriptedSource {
            key: CONTAINER_SCRIPT_KEY | container_id,
            container_id: Some(container_id),
            entity_id,
            object_name: source.object_name.clone(),
            resolved,
            wire_first_net_state: source.wire_first_net_state,
            position: source.position,
            spaces,
            // ContainerObject::init (master): m_interactive.set(true).
            interactive: true,
            light_color,
            parameters: source.parameters,
            input_wire_nodes: source.input_wire_nodes,
            output_wire_nodes: source.output_wire_nodes,
            script_storage: source.script_storage.unwrap_or(JsonValue::Null),
            unique_id: source.unique_id.as_deref().map(str::to_owned),
            image_keys,
        })?;
        if let Some(scripted) = scripted.as_mut() { scripted.container_id = Some(container_id); }
        Ok(scripted)
    }

    fn build_scripted_object(&self, source: ScriptedSource) -> Result<Option<ScriptedObject>> {
        let ScriptedSource {
            key: object_id, container_id, entity_id, object_name, resolved, wire_first_net_state,
            position, spaces, interactive, light_color, parameters, input_wire_nodes,
            output_wire_nodes, script_storage, unique_id, image_keys,
        } = source;
        let has_animation = resolved.config.get("animation").is_some_and(|value| !value.is_null());
        let directory = format!("{}/", resolved.directory.trim_end_matches('/'));
        let scripts = resolved.config.get("scripts").and_then(JsonValue::as_array)
            .map(|scripts| scripts.iter().filter_map(JsonValue::as_str)
                .filter_map(|script| crate::assets::AssetReference::relative_to(&directory, script).ok().map(|r| r.join()))
                .collect::<Vec<_>>())
            .unwrap_or_default();
        let has_nodes = ["inputNodes", "outputNodes"].iter().any(|key| {
            resolved.parameters.get(*key).or_else(|| resolved.config.get(*key))
                .and_then(JsonValue::as_array).is_some_and(|nodes| !nodes.is_empty())
        });
        // Objects with wire nodes take this path too: their connections and
        // node states are master state that must replicate (wire drawing).
        // ObjectDatabase::parseTouchDamage: inline config or an asset path.
        let parse_touch = |config: Option<&JsonValue>| -> Result<JsonValue> {
            match config {
                Some(JsonValue::String(path)) => {
                    let path = crate::assets::AssetReference::relative_to(&directory, path)?.join();
                    let root = self.root.as_ref().context("Object touchDamage requires RustRoot")?;
                    Ok(root.assets().read_json(&path).with_context(|| format!("read Object touchDamage '{path}'"))?.as_ref().clone())
                }
                Some(value) => Ok(value.clone()),
                None => Ok(JsonValue::Null),
            }
        };
        let header_orientation = crate::item::ObjectInitialHeader::decode(&wire_first_net_state).ok()
            .and_then(|header| header.orientation_index)
            .and_then(|index| crate::item::object::object_orientation(&resolved.config, index));
        let touch_damage = crate::starbound_lua::host::json_merge(
            parse_touch(resolved.config.get("touchDamage"))?,
            parse_touch(header_orientation.as_ref().and_then(|o| o.get("touchDamage")))?,
        );
        let team = crate::item::object::object_damage_team(&resolved.config)?;
        if scripts.is_empty() && !has_animation && !has_nodes && touch_damage.is_null() { return Ok(None); }
        let touch_damage = if touch_damage.is_null() { None } else {
            match crate::combat::DamageSource::from_json(&touch_damage) {
                Ok(mut source) => { source.source_entity_id = entity_id; source.team = team; Some(source) }
                Err(error) => {
                    tracing::warn!(object = %object_name, %error, "invalid Object touchDamage ignored");
                    None
                }
            }
        };

        let header = crate::item::ObjectInitialHeader::decode(&wire_first_net_state)
            .context("decode Object initial state for its script")?;
        let merged = crate::item::object::merged_object_config(&resolved, header.orientation_index);
        // Object::readStoredData: stored nodes beyond the configured count are
        // dropped; missing ones start empty.
        let nodes = |key: &str, stored: &[crate::world::wiring::WireNodeState]| -> Vec<ObjectWireNode> {
            merged.get(key).and_then(JsonValue::as_array).map(|nodes| nodes.iter().enumerate().map(|(index, node)| {
                let saved = stored.get(index).cloned().unwrap_or_default();
                ObjectWireNode {
                    position: [
                        node.get(0).and_then(JsonValue::as_i64).unwrap_or(0) as i32,
                        node.get(1).and_then(JsonValue::as_i64).unwrap_or(0) as i32,
                    ],
                    level: saved.state,
                    connections: saved.connections,
                    connected_entities: Vec::new(),
                }
            }).collect()).unwrap_or_default()
        };
        let meta_bound_box = crate::item::object::object_meta_bound_box(&merged, &spaces);
        let mut animator = match self.storage.as_ref() {
            Some(_) => {
                let assets = self.root.as_ref().context("scripted Object requires RustRoot")?.assets().clone();
                crate::item::object::object_animator(&resolved, assets.as_ref(), header.direction == 0)?
            }
            None => None,
        };
        let animation_center_line = animator.as_ref().map_or(0.0, |animator| animator.flipped_relative_center_line());
        let baseline_animator = animator.as_ref().map(|animator| animator.net_state());
        // Object::init: skip the initial transitions unless the config opts out.
        if merged.get("forceFinishAnimationsInInit").and_then(JsonValue::as_bool).unwrap_or(true) {
            if let Some(animator) = animator.as_mut() { animator.finish_animations()?; }
        }
        let frame = ObjectFrameState {
            name: object_name.to_string(),
            direction: if header.direction == 0 { -1 } else { 1 },
            tile_position: position,
            spaces,
            meta_bound_box,
            interactive,
            light_color,
            sound_effect_enabled: true,
            parameters: parameters.as_object().cloned().unwrap_or_default(),
            parameters_changed: false,
            material_spaces: None,
            input_nodes: nodes("inputNodes", &input_wire_nodes),
            output_nodes: nodes("outputNodes", &output_wire_nodes),
            chat_counter: 0,
            chat_message: String::new(),
            chat_portrait: String::new(),
            chat_config: JsonValue::Null,
            scripted_animation_parameters: BTreeMap::new(),
            animator,
            animation_center_line,
            health: header.health,
            smash: None,
            damage_sources: Vec::new(),
            offered_quests: None,
            turn_in_quests: None,
            physics: crate::item::object::PhysicsObjectNet::from_config(&merged, &JsonValue::Null)?,
        };
        let spec = (!scripts.is_empty()).then(|| ObjectScriptSpec {
            scripts: Arc::from(scripts),
            update_delta: merged.get("scriptDelta").and_then(JsonValue::as_u64).unwrap_or(5) as u32,
            config: Arc::new(merged.clone()),
            storage: script_storage,
        });
        let container_elements = match container_id {
            Some(id) => Some(self.containers.as_ref().context("Rust World has no Container service")?.net_elements(id)?),
            None => None,
        };
        let mut scripted = ScriptedObject {
            object_id,
            entity_id,
            trace_name: Arc::from(object_name.as_ref()),
            tile_position: position,
            spec,
            config: Arc::new(merged),
            frame: Some(frame),
            unique_id,
            script_failed: false,
            baseline: NetState::Group(Vec::new()),
            published: NetState::Group(Vec::new()),
            last_storage_sync: 0,
            touch_damage,
            team,
            container_id,
            container_image_keys: if container_id.is_some() { image_keys.clone() } else { BTreeMap::new() },
            container_elements,
        };
        // The EntityCreate baseline: constructor-state animator, empty chat,
        // low outputs, no scripted animation parameters. Fields the client
        // may hold pre-init values for are sentinels so a join always sends
        // them.
        let node_count = scripted.frame.as_ref()
            .map_or(0, |frame| frame.input_nodes.len() + frame.output_nodes.len());
        let mut baseline = scripted.model(&image_keys)?;
        if let NetState::Group(fields) = &mut baseline {
            // ContainerObject elements: the EntityCreate bytes may predate the
            // current items, so every joining client receives them.
            let container_fields = if container_id.is_some() { 4 } else { 0 };
            // PhysicsObject elements follow the animator; joining clients
            // always receive their current values.
            let physics_fields = scripted.frame.as_ref().and_then(|frame| frame.physics.as_ref())
                .map_or(0, |p| p.forces.len() + 3 * p.collisions.len());
            let animator_index = fields.len() - 1 - container_fields - physics_fields;
            for field in &mut fields[animator_index + 1..] { *field = always_sent_scalar(); }
            // Object constructor state: every node empty and low. Stored
            // connections therefore reach every joining client.
            for node in 0..node_count {
                fields[16 + 2 * node] = NetState::scalar(net::bytes(|w| w.write_vlq_u64(0)));
                fields[17 + 2 * node] = net::boolean(false);
            }
            fields[2] = always_sent_scalar();
            fields[9] = always_sent_map();
            fields[10] = always_sent_scalar();
            fields[11] = always_sent_scalar();
            if let (Some(base), Some(animator)) = (baseline_animator, fields.get_mut(animator_index)) { *animator = base; }
        }
        scripted.published = baseline.clone();
        scripted.baseline = baseline;
        Ok(Some(scripted))
    }

    pub(super) fn adopt_scripted_object(&mut self, scripted: ScriptedObject) {
        // Publish the master-initialized state once.
        self.scripted_dirty.insert(scripted.entity_id);
        self.scripted_entities.insert(scripted.entity_id, scripted.object_id);
        if scripted.frame.as_ref().is_some_and(|frame| !frame.input_nodes.is_empty() || !frame.output_nodes.is_empty()) {
            self.wired_objects.insert(scripted.object_id);
        }
        // A container's entry in the scripts' entity table names its Object.
        if scripted.container_id.is_some() { self.gameplay_object_revision = self.gameplay_object_revision.wrapping_add(1); }
        self.scripted_objects.insert(scripted.object_id, scripted);
    }

    /// Prepare the scripts and animators of the Objects and containers that
    /// came into the loaded area since the last call. As in Vanilla, an
    /// Object is made when its sector loads, not with the planet.
    fn discover_scripted_objects(&mut self) {
        let loaded = self.loaded_objects();
        if self.discovered_objects.as_ref().is_some_and(|known| Arc::ptr_eq(known, &loaded)) { return; }
        for key in loaded.iter() { self.ensure_scripted_object(*key); }
        self.discovered_objects = Some(loaded);
    }

    /// Run `init` of every Object that has not run it yet. Returns the Objects
    /// in loaded sectors and whether the registry changed.
    fn init_scripted_objects(&mut self, lua: &mut WorldGameplayLuaRuntime, world: &Arc<GameplayWorldSnapshot>, step: WorldStep)
        -> (BTreeSet<u64>, bool) {
        // Without a loaded area these are all the World's Objects.
        let ids = self.loaded_objects();
        let mut flush = false;
        let geometry = self.storage.as_ref().map(|storage| storage.metadata.geometry);
        // Vanilla runs an Object's `init` when it is added to the World
        // (Entity::init), so every Object of a freshly placed dungeon has run
        // `init` before any of them updates: scripts that ask another Object
        // for state on their first update (station expansion slots asking the
        // console for its grid) find it ready. First the init pass, then
        // the updates.
        //
        // WorldServer updates only entities in loaded sectors: Objects far
        // from every client keep their state frozen. While a player is on the
        // World their `init` still runs (Vanilla loads sectors well around
        // each client and inits their entities), so NPC scripts that find
        // them, such as villagers asking an npcToy, can call them. Without
        // players nothing inits: SAIL's greeting waits for the player to
        // arrive, as on Vanilla. With Vanilla's loaded area tracked, an Object
        // outside it does not exist yet: no init.
        let mut active = BTreeSet::new();
        for &object_id in ids.iter() {
            let Some(scripted) = self.scripted_objects.get(&object_id) else { continue; };
            let is_active = geometry.is_none_or(|geometry| {
                let p = scripted.tile_position;
                self.server_entities.position_active(Vec2::new(p[0] as f32 + 0.5, p[1] as f32 + 0.5), geometry)
            });
            if is_active { active.insert(object_id); }
            let wants_init = is_active
                || (self.server_entities.vanilla_loaded_area().is_none() && self.server_entities.has_any_client_interest());
            if !(wants_init && scripted.spec.is_some() && !scripted.script_failed && scripted.frame.is_some()
                && !lua.object_initialized(scripted.entity_id)) {
                continue;
            }
            let Some(mut scripted) = self.scripted_objects.remove(&object_id) else { continue; };
            match self.init_one_scripted_object(lua, &mut scripted, world.clone(), step) {
                Ok(persist) => flush |= persist,
                Err(error) => tracing::warn!(object_id, error = %format!("{error:#}"), "scripted Object init failed"),
            }
            if scripted.frame.is_some() {
                self.scripted_objects.insert(object_id, scripted);
            } else {
                self.scripted_entities.remove(&scripted.entity_id);
            }
        }
        (active, flush)
    }

    /// Objects a script just added (placeObject, placeDungeon) run `init` at
    /// once (Entity::init), so messages sent to them right after are heard.
    fn init_added_objects(&mut self, lua: &mut WorldGameplayLuaRuntime) -> Result<()> {
        let loaded = self.loaded_objects();
        if self.discovered_objects.as_ref().is_some_and(|known| Arc::ptr_eq(known, &loaded)) { return Ok(()); }
        self.discover_scripted_objects();
        let step = WorldStep(self.world_step());
        let world = self.gameplay_lua_snapshot(step)?;
        if self.init_scripted_objects(lua, &world, step).1 {
            if let Some(service) = self.objects.as_ref() { service.persist()?; }
        }
        Ok(())
    }

    /// `Object::update` (master) for every scripted / animated Object.
    pub(super) fn tick_scripted_objects(
        &mut self,
        lua: &mut WorldGameplayLuaRuntime,
        step: WorldStep,
    ) -> Result<()> {
        let mut sub = std::time::Instant::now();
        self.retire_scripted_objects(lua, step)?;
        self.metrics.record_tick_subphase("object_scripts.retire", sub.elapsed());
        sub = std::time::Instant::now();
        self.discover_scripted_objects();
        self.metrics.record_tick_subphase("object_scripts.discover", sub.elapsed());
        if self.scripted_objects.is_empty() { return Ok(()); }

        let sub = std::time::Instant::now();
        let world = self.gameplay_lua_snapshot(step)?;
        self.metrics.record_tick_subphase("object_scripts.snapshot", sub.elapsed());
        let mut sub = std::time::Instant::now();
        let (active, mut flush) = self.init_scripted_objects(lua, &world, step);
        self.metrics.record_tick_subphase("object_scripts.init_pass", sub.elapsed());
        sub = std::time::Instant::now();
        for object_id in active {
            let Some(mut scripted) = self.scripted_objects.remove(&object_id) else { continue; };
            let started = std::time::Instant::now();
            let result = self.tick_one_scripted_object(lua, &mut scripted, world.clone(), step);
            let nanos = started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            self.metrics.record_hot("object", &scripted.trace_name, nanos);
            let smash = scripted.frame.as_mut().and_then(|frame| frame.smash.take());
            match result {
                Ok(persist) => flush |= persist,
                Err(error) => tracing::warn!(object_id, error = %format!("{error:#}"), "scripted Object tick failed"),
            }
            if scripted.frame.is_none() {
                // The master state was lost with the error: leave the Object
                // static rather than failing every tick.
                self.scripted_entities.remove(&scripted.entity_id);
                tracing::warn!(object_id, "Object script detached after losing its execution state");
                continue;
            }
            self.scripted_objects.insert(object_id, scripted);
            if let Some(smash) = smash {
                self.break_scripted(object_id, smash)?;
            }
        }
        self.metrics.record_tick_subphase("object_scripts.updates", sub.elapsed());
        sub = std::time::Instant::now();
        if flush {
            if let Some(service) = self.objects.as_ref() { service.persist()?; }
        }
        let result = self.apply_script_world_effects(lua);
        self.metrics.record_tick_subphase("object_scripts.effects", sub.elapsed());
        result
    }

    /// `world.breakObject` requests and script container changes.
    pub(super) fn apply_script_world_effects(&mut self, lua: &mut WorldGameplayLuaRuntime) -> Result<()> {
        for (entity_id, smash) in lua.take_object_breaks() {
            let object_id = self.objects.as_ref().and_then(|service| service.object_for_entity(entity_id));
            if let Some(object_id) = object_id.filter(|id| self.object_handles.contains_key(id)) {
                self.break_object(object_id, smash)?;
            }
        }
        let effects = lua.take_tile_effects();
        let placed = !effects.is_empty();
        for effect in effects {
            let started = std::time::Instant::now();
            let trace_name = match &effect {
                crate::gameplay_lua::world_runtime::ScriptTileEffect::Damage(_) => "script_effects.damage_tiles",
                crate::gameplay_lua::world_runtime::ScriptTileEffect::Modify(_) => "script_effects.modify_tiles",
                crate::gameplay_lua::world_runtime::ScriptTileEffect::PlaceDungeon { .. } => "script_effects.place_dungeon",
                _ => "script_effects.other",
            };
            let result = match effect {
                crate::gameplay_lua::world_runtime::ScriptTileEffect::Damage(group) => self.damage_tiles(group).map(|_| ()),
                crate::gameplay_lua::world_runtime::ScriptTileEffect::Modify(list) => self.modify_tiles(list).map(|_| ()),
                crate::gameplay_lua::world_runtime::ScriptTileEffect::PlaceDungeon { name, position, dungeon_id, force } =>
                    self.place_dungeon(&name, position, dungeon_id, force).map(|_| ()),
                crate::gameplay_lua::world_runtime::ScriptTileEffect::EnqueuePlacement { token, distributions, dungeon_id } =>
                    match self.enqueue_placement(token, distributions, dungeon_id) {
                        Ok(()) => Ok(()),
                        Err(error) => {
                            // Vanilla throws in the script; the promise never resolves there.
                            tracing::warn!(error = %format!("{error:#}"), "enqueuePlacement rejected");
                            lua.resolve_message(token, Err(format!("{error:#}")));
                            Ok(())
                        }
                    },
                other => self.apply_world_script_effect(other),
            };
            if let Err(error) = result { tracing::debug!(%error, "script tile effect rejected"); }
            self.metrics.record_tick_subphase(trace_name, started.elapsed());
        }
        let started = std::time::Instant::now();
        if placed { self.init_added_objects(lua)?; }
        self.metrics.record_tick_subphase("script_effects.new_objects", started.elapsed());
        for container_id in lua.take_dirty_containers() {
            if self.container_handles.contains_key(&container_id) {
                self.refresh_container_wire(container_id)?;
            }
        }
        for (token, position) in self.advance_queued_placements()? {
            lua.resolve_message(token, Ok(position));
        }
        Ok(())
    }

    /// `init` only (Entity::init when the Object joins the World).
    fn init_one_scripted_object(
        &mut self,
        lua: &mut WorldGameplayLuaRuntime,
        scripted: &mut ScriptedObject,
        world: Arc<GameplayWorldSnapshot>,
        step: WorldStep,
    ) -> Result<bool> {
        let spec = scripted.spec.clone().context("scripted Object has no script")?;
        let mut frame = scripted.frame.take().context("scripted Object frame missing")?;
        // `init` may already ask who is at the other end of its wires.
        self.refresh_wire_entities(&mut frame);
        let base_gravity = self.world_gravity;
        let storage = self.storage.as_mut().context("scripted Object requires World storage")?;
        let mut grid = RuntimeEntityGrid { storage, base_gravity, occupancy: tile_occupancy!(self), edits: None };
        let mut lender = ScriptedObjectLender { objects: &mut self.scripted_objects, entities: &self.scripted_entities, dirty: &mut self.scripted_dirty };
        let _lent = lua.lend_objects(&mut lender)?;
        let outcome = lua.tick_object(
            scripted.entity_id,
            scripted.unique_id.clone(),
            &spec,
            frame,
            world,
            step.0,
            grid.gameplay_tile_view(),
            Some(self.server_entities.entity_map_mut()),
            true,
        )?;
        drop(_lent);
        scripted.frame = Some(outcome.object);
        scripted.unique_id = outcome.unique_id;
        scripted.script_failed = outcome.failed;
        if let Some(frame) = scripted.frame.as_mut() { self.refresh_wire_entities(frame); }
        self.publish_scripted_object(scripted, None)
    }

    fn tick_one_scripted_object(
        &mut self,
        lua: &mut WorldGameplayLuaRuntime,
        scripted: &mut ScriptedObject,
        world: Arc<GameplayWorldSnapshot>,
        step: WorldStep,
    ) -> Result<bool> {
        let mut dirty = self.scripted_dirty.remove(&scripted.entity_id);
        if let Some(animator) = scripted.frame.as_mut().and_then(|frame| frame.animator.as_mut()) {
            dirty |= animator.tick_changed(1.0 / 60.0)?;
        }
        if let Some(frame) = scripted.frame.as_mut() { frame.reset_flip(); }
        if let Some(frame) = scripted.frame.as_mut() { self.refresh_wire_entities(frame); }
        // Between two updates of its script an Object only changes through
        // calls that publish it or mark it dirty.
        let due = lua.object_due(scripted.entity_id, step.0)?;
        if let (Some(spec), false, true) = (scripted.spec.clone(), scripted.script_failed, due) {
            // Any script call may change replicated state.
            dirty = true;
            let frame = scripted.frame.take().context("scripted Object frame missing")?;
            let base_gravity = self.world_gravity;
            let storage = self.storage.as_mut().context("scripted Object requires World storage")?;
            let mut grid = RuntimeEntityGrid { storage, base_gravity, occupancy: tile_occupancy!(self), edits: None };
            // Other Objects stay callable from this Object's script.
            let mut lender = ScriptedObjectLender { objects: &mut self.scripted_objects, entities: &self.scripted_entities, dirty: &mut self.scripted_dirty };
            let _lent = lua.lend_objects(&mut lender)?;
            let outcome = lua.tick_object(
                scripted.entity_id,
                scripted.unique_id.clone(),
                &spec,
                frame,
                world,
                step.0,
                grid.gameplay_tile_view(),
                Some(self.server_entities.entity_map_mut()),
                false,
            )?;
            scripted.frame = Some(outcome.object);
            scripted.unique_id = outcome.unique_id;
            scripted.script_failed = outcome.failed;
        }
        if let Some(container_id) = scripted.container_id {
            // ContainerObject::update: after Object::update, itemsUpdated()
            // since the last update invokes the script's containerCallback.
            let service = self.containers.clone().context("Rust World has no Container service")?;
            let elements = service.net_elements(container_id)?;
            let items_changed = scripted.container_elements.as_ref().is_some_and(|last| last[3] != elements[3]);
            if items_changed && scripted.spec.is_some() && !scripted.script_failed {
                let frame = scripted.frame.take().context("scripted ContainerObject frame missing")?;
                let world = self.gameplay_lua_snapshot(step)?;
                let base_gravity = self.world_gravity;
                let storage = self.storage.as_mut().context("scripted Object requires World storage")?;
                let mut grid = RuntimeEntityGrid { storage, base_gravity, occupancy: tile_occupancy!(self), edits: None };
                let mut lender = ScriptedObjectLender { objects: &mut self.scripted_objects, entities: &self.scripted_entities, dirty: &mut self.scripted_dirty };
                let _lent = lua.lend_objects(&mut lender)?;
                let outcome = lua.call_object(
                    scripted.entity_id, scripted.unique_id.clone(), scripted.config.clone(), frame,
                    world, "containerCallback", &serde_json::json!([]), grid.gameplay_tile_view(),
                    Some(self.server_entities.entity_map_mut()),
                )?;
                scripted.frame = Some(outcome.object);
                scripted.unique_id = outcome.unique_id;
                scripted.script_failed |= outcome.failed;
            }
            dirty |= scripted.container_elements.as_ref() != Some(&elements);
        }
        let storage = if step.0.saturating_sub(scripted.last_storage_sync) >= STORAGE_SYNC_STEPS {
            scripted.last_storage_sync = step.0;
            lua.object_storage(scripted.entity_id)
        } else {
            None
        };
        if !dirty && storage.is_none() { return Ok(false); }
        self.publish_scripted_object(scripted, storage)
    }

    /// Fold script changes into the Object and replicate them. Returns true
    /// when the Object registry needs a disk flush.
    pub(super) fn publish_scripted_object(&mut self, scripted: &mut ScriptedObject, storage: Option<JsonValue>) -> Result<bool> {
        if let Some(container_id) = scripted.container_id {
            return self.publish_scripted_container(scripted, container_id, storage);
        }
        let service = self.objects.clone().context("Rust World has no generic Object service")?;
        let (interactive, light, parameters, material_spaces) = {
            let frame = scripted.frame.as_mut().context("scripted Object frame missing")?;
            let parameters = frame.parameters_changed.then(|| JsonValue::Object(frame.parameters.clone()));
            frame.parameters_changed = false;
            (frame.interactive, frame.light_color, parameters, frame.material_spaces.clone())
        };
        let unique_id = Some(scripted.unique_id.as_deref().map(Arc::from));
        let mut persist = service.apply_script_state(scripted.object_id, interactive, light, parameters, unique_id, storage)?;
        if let Some((inputs, outputs)) = scripted.stored_wire_nodes() {
            persist |= service.set_wire_nodes(scripted.object_id, inputs, outputs)?;
        }

        let (image_keys, current_spaces) = service.render_state(scripted.object_id)
            .with_context(|| format!("unknown Object {}", scripted.object_id))?;
        // object.setMaterialSpaces changes collision (doors).
        if let Some(spaces) = material_spaces {
            if current_spaces != spaces {
                self.replace_object_material_spaces(scripted.object_id, spaces)?;
            }
        }
        self.replicate_scripted_model(scripted, &image_keys)?;
        Ok(persist)
    }

    /// ContainerObject variant: uniqueId and script storage persist with the
    /// Container; its items/open/craft elements join the Object model so one
    /// publisher owns the entity's replication. Returns false: the Container
    /// registry is flushed here, not with the Object registry.
    fn publish_scripted_container(&mut self, scripted: &mut ScriptedObject, container_id: u64, storage: Option<JsonValue>) -> Result<bool> {
        let service = self.containers.clone().context("Rust World has no Container service")?;
        if let Some(frame) = scripted.frame.as_mut() { frame.parameters_changed = false; }
        let unique_id = scripted.unique_id.as_deref().map(Arc::from);
        let mut persist = service.apply_script_state(container_id, unique_id, storage)?;
        if let Some((inputs, outputs)) = scripted.stored_wire_nodes() {
            persist |= service.set_wire_nodes(container_id, inputs, outputs)?;
        }
        scripted.container_elements = Some(service.net_elements(container_id)?);
        let image_keys = scripted.container_image_keys.clone();
        self.replicate_scripted_model(scripted, &image_keys)?;
        if persist { service.persist_later()?; }
        Ok(false)
    }

    fn replicate_scripted_model(&mut self, scripted: &mut ScriptedObject, image_keys: &BTreeMap<Arc<str>, Arc<str>>) -> Result<()> {
        let model = scripted.model(image_keys)?;
        let update = model.top_delta(&scripted.published);
        let join_reference = adopt_chat_event(adopt_signals(&scripted.baseline, &model), &model);
        let join = model.top_delta(&join_reference).unwrap_or_else(|| vec![0, 0]);
        if update.is_none() && scripted.published == model { return Ok(()); }
        let changed = update.is_some();
        self.entities.set_server_update_with_join(scripted.entity_id, update, join)?;
        scripted.published = model;
        if changed {
            self.server_entities.touch_static(crate::game::EntityId(scripted.entity_id));
            self.refresh_all_entity_interests()?;
        }
        Ok(())
    }

    /// `object.smash()` from a script (Object or ContainerObject).
    pub(super) fn break_scripted(&mut self, key: u64, smash: bool) -> Result<()> {
        if key & CONTAINER_SCRIPT_KEY != 0 {
            return self.break_container(key & !CONTAINER_SCRIPT_KEY, smash);
        }
        self.break_object(key, smash)
    }

    /// Swap an Object's registered material spaces (collision) in place.
    fn replace_object_material_spaces(&mut self, object_id: u64, spaces: Vec<([i32; 2], u16)>) -> Result<()> {
        let service = self.objects.clone().context("Rust World has no generic Object service")?;
        let state = service.get(object_id).with_context(|| format!("unknown Object {object_id}"))?;
        let root = TilePos::new(state.position[0], state.position[1]);
        for (relative, _) in &state.material_spaces {
            let position = TilePos::new(state.position[0].saturating_add(relative[0]), state.position[1].saturating_add(relative[1]));
            self.set_object_material_space(position, EMPTY_MATERIAL_ID, None)?;
        }
        for (relative, material) in &spaces {
            let position = TilePos::new(state.position[0].saturating_add(relative[0]), state.position[1].saturating_add(relative[1]));
            self.set_object_material_space(position, *material, Some(root))?;
        }
        service.set_material_spaces(object_id, spaces)?;
        Ok(())
    }

    /// Object removed from the World: its script runs `die` / `uninit` on
    /// the next scripted-object tick (the removal paths have no Lua access).
    pub(super) fn retire_scripted_object(&mut self, object_id: u64) {
        self.scripted_checked.remove(&object_id);
        self.wired_objects.remove(&object_id);
        if let Some(scripted) = self.scripted_objects.remove(&object_id) {
            self.scripted_entities.remove(&scripted.entity_id);
            self.scripted_dirty.remove(&scripted.entity_id);
            self.retired_scripted_objects.push(scripted);
        }
    }

    fn retire_scripted_objects(&mut self, lua: &mut WorldGameplayLuaRuntime, step: WorldStep) -> Result<()> {
        if self.retired_scripted_objects.is_empty() { return Ok(()); }
        let world = self.gameplay_lua_snapshot(step)?;
        for mut scripted in std::mem::take(&mut self.retired_scripted_objects) {
            let Some(frame) = scripted.frame.take() else { continue; };
            if !lua.has_object_context(scripted.entity_id) { continue; }
            // Object::destroy: invoke("die", health <= 0), then uninit.
            let died = frame.health <= 0.0;
            let mut lender = ScriptedObjectLender { objects: &mut self.scripted_objects, entities: &self.scripted_entities, dirty: &mut self.scripted_dirty };
            let _lent = lua.lend_objects(&mut lender)?;
            let outcome = lua.call_object(
                scripted.entity_id, scripted.unique_id.clone(), scripted.config.clone(), frame,
                world.clone(), "die", &serde_json::json!([died]), None,
                Some(self.server_entities.entity_map_mut()),
            )?;
            drop(_lent);
            let _ = lua.remove_object(scripted.entity_id, outcome.unique_id, scripted.config.clone(), outcome.object, world.clone())?;
        }
        Ok(())
    }

    /// `Object::interact` for an Object with a script: `onInteraction`
    /// decides; without the function the config interactAction applies.
    pub fn interact_object_from(
        &mut self,
        lua: Option<&mut WorldGameplayLuaRuntime>,
        entity_id: i32,
        source_id: i32,
        source_position: [f32; 2],
        interact_position: [f32; 2],
    ) -> Result<Option<crate::entity::EntityInteractionAction>> {
        // Npc::interact / Monster::interact: the script's `interact` result
        // is the action (both creatures share the same contract).
        if self.server_entities.entity(EntityId(entity_id)).is_some_and(|e| e.creature.is_some()) {
            return self.interact_npc(lua, entity_id, source_id, source_position);
        }
        if self.server_entities.entity(EntityId(entity_id)).is_some_and(|e| e.vehicle.is_some()) {
            return self.interact_vehicle(lua, entity_id, source_id, source_position, interact_position);
        }
        let action = self.interact_object_script(lua, entity_id, source_id, source_position)?;
        let none = action.as_ref().map_or(true, |action| action.action == crate::entity::VanillaInteractAction::None);
        if none {
            if let Some(sit) = self.loungeable_sit(entity_id, interact_position)? { return Ok(Some(sit)); }
        }
        Ok(action)
    }

    /// Vanilla `Npc::interact`: invoke `interact({sourceId, sourcePosition})`;
    /// nil = no action, a string = action, else `[action, data]`.
    fn interact_npc(
        &mut self,
        lua: Option<&mut WorldGameplayLuaRuntime>,
        entity_id: i32,
        source_id: i32,
        source_position: [f32; 2],
    ) -> Result<Option<crate::entity::EntityInteractionAction>> {
        let Some(lua) = lua else { return Ok(Some(crate::entity::EntityInteractionAction::none())); };
        let world = self.gameplay_lua_snapshot(WorldStep(self.world_step()))?;
        let world_gravity = self.world_gravity;
        let Some(entity) = self.server_entities.entity_mut(EntityId(entity_id)) else { return Ok(None); };
        let storage = self.storage.as_mut().context("NPC interact requires World storage")?;
        let mut grid = RuntimeEntityGrid { storage, base_gravity: world_gravity, occupancy: tile_occupancy!(self), edits: None };
        let result = lua.invoke_entity(entity, world, "interact",
            serde_json::json!([{"sourceId": source_id, "sourcePosition": source_position}]), Some(&mut grid));
        let value = match result {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(entity_id, %error, "NPC interact script failed");
                None
            }
        };
        entity.mark_dirty();
        Ok(Some(match value {
            None | Some(JsonValue::Null) => crate::entity::EntityInteractionAction::none(),
            Some(JsonValue::String(action)) => crate::entity::EntityInteractionAction {
                action: crate::entity::VanillaInteractAction::parse(&action)?, data: JsonValue::Null },
            Some(value) => crate::entity::EntityInteractionAction {
                action: crate::entity::VanillaInteractAction::parse(
                    value.get(0).and_then(JsonValue::as_str).context("NPC interact result must be [action, data]")?)?,
                data: value.get(1).cloned().unwrap_or(JsonValue::Null),
            },
        }))
    }

    /// `Vehicle::interact`: `onInteraction({sourceId, sourcePosition,
    /// interactPosition})`; a string or `[action, data]` is the action, nil
    /// sits down at the enabled lounge position nearest the click.
    fn interact_vehicle(
        &mut self,
        lua: Option<&mut WorldGameplayLuaRuntime>,
        entity_id: i32,
        source_id: i32,
        source_position: [f32; 2],
        interact_position: [f32; 2],
    ) -> Result<Option<crate::entity::EntityInteractionAction>> {
        let world = self.gameplay_lua_snapshot(WorldStep(self.world_step()))?;
        let world_gravity = self.world_gravity;
        let Some(entity) = self.server_entities.entity_mut(EntityId(entity_id)) else { return Ok(None); };
        let mut value = None;
        if let Some(lua) = lua {
            let storage = self.storage.as_mut().context("vehicle interact requires World storage")?;
            let mut grid = RuntimeEntityGrid { storage, base_gravity: world_gravity, occupancy: tile_occupancy!(self), edits: None };
            value = match lua.invoke_entity(entity, world, "onInteraction",
                serde_json::json!([{"sourceId": source_id, "sourcePosition": source_position, "interactPosition": interact_position}]),
                Some(&mut grid)) {
                Ok(value) => value,
                Err(error) => { tracing::warn!(entity_id, %error, "vehicle onInteraction failed"); None }
            };
            entity.mark_dirty();
        }
        let action = |name: &str, data: JsonValue| -> Result<_> {
            Ok(crate::entity::EntityInteractionAction { action: crate::entity::VanillaInteractAction::parse(name)?, data })
        };
        Ok(Some(match value {
            Some(JsonValue::String(name)) => action(&name, JsonValue::Null)?,
            Some(value) if !value.is_null() => action(
                value.get(0).and_then(JsonValue::as_str).context("vehicle onInteraction result must be [action, data]")?,
                value.get(1).cloned().unwrap_or(JsonValue::Null))?,
            _ => match entity.vehicle.as_ref().and_then(|vehicle| vehicle.sit_down_index(interact_position)) {
                Some(index) => action("SitDown", serde_json::json!(index))?,
                None => crate::entity::EntityInteractionAction::none(),
            },
        }))
    }

    /// `LoungeableObject::interact`: when the Object itself gives no action,
    /// sit at the sit position nearest to where the Player clicked.
    fn loungeable_sit(&mut self, entity_id: i32, interact_position: [f32; 2]) -> Result<Option<crate::entity::EntityInteractionAction>> {
        let Some(service) = self.objects.clone() else { return Ok(None); };
        let Some(object_id) = service.object_for_entity(entity_id) else { return Ok(None); };
        let config = service.merged_config(object_id)?;
        if config.get("objectType").and_then(JsonValue::as_str) != Some("loungeable") { return Ok(None); }
        let vec = |value: &JsonValue| -> Option<[f32; 2]> {
            let a = value.as_array()?;
            Some([a.first()?.as_f64()? as f32 / 8.0, a.get(1)?.as_f64()? as f32 / 8.0])
        };
        let positions = match config.get("sitPosition").filter(|value| !value.is_null()) {
            Some(position) => vec(position).into_iter().collect::<Vec<_>>(),
            None => config.get("sitPositions").and_then(JsonValue::as_array)
                .map(|positions| positions.iter().filter_map(vec).collect())
                .unwrap_or_default(),
        };
        if positions.is_empty() { return Ok(None); }
        let Some(state) = service.get(object_id) else { return Ok(None); };
        let right = crate::item::ObjectInitialHeader::decode(&state.wire_first_net_state)
            .map(|header| header.direction == 1).unwrap_or(true);
        let position = [state.position[0] as f32, state.position[1] as f32];
        let offset = if right {
            [position[0] - interact_position[0], position[1] - interact_position[1]]
        } else {
            [interact_position[0] - position[0], interact_position[1] - position[1]]
        };
        let distance = |sit: &[f32; 2]| ((sit[0] + offset[0]).powi(2) + (sit[1] + offset[1]).powi(2)).sqrt();
        let mut best = 0usize;
        for (index, sit) in positions.iter().enumerate() {
            if distance(sit) < distance(&positions[best]) { best = index; }
        }
        Ok(Some(crate::entity::EntityInteractionAction {
            action: crate::entity::VanillaInteractAction::SitDown,
            data: serde_json::json!(best),
        }))
    }

    fn interact_object_script(
        &mut self,
        lua: Option<&mut WorldGameplayLuaRuntime>,
        entity_id: i32,
        source_id: i32,
        source_position: [f32; 2],
    ) -> Result<Option<crate::entity::EntityInteractionAction>> {
        let Some(object_id) = self.scripted_entities.get(&entity_id).copied() else {
            return self.interact_object(entity_id);
        };
        let Some(lua) = lua else { return self.interact_object(entity_id); };
        let Some(mut scripted) = self.scripted_objects.remove(&object_id) else {
            return self.interact_object(entity_id);
        };
        let result = (|| -> Result<Option<JsonValue>> {
            if scripted.spec.is_none() || scripted.script_failed || !lua.has_object_context(entity_id) {
                return Ok(None);
            }
            let frame = scripted.frame.take().context("scripted Object frame missing")?;
            let geometry = self.persistent_storage_mut()?.metadata.geometry;
            let diff = [
                geometry.diff_f32(source_position[0], frame.tile_position[0] as f32),
                source_position[1] - frame.tile_position[1] as f32,
            ];
            let world = self.gameplay_lua_snapshot(WorldStep(self.world_step()))?;
            let base_gravity = self.world_gravity;
            let storage = self.storage.as_mut().context("scripted Object requires World storage")?;
            let mut grid = RuntimeEntityGrid { storage, base_gravity, occupancy: tile_occupancy!(self), edits: None };
            let mut lender = ScriptedObjectLender { objects: &mut self.scripted_objects, entities: &self.scripted_entities, dirty: &mut self.scripted_dirty };
            let _lent = lua.lend_objects(&mut lender)?;
            let outcome = lua.call_object(
                entity_id, scripted.unique_id.clone(), scripted.config.clone(), frame, world,
                "onInteraction", &serde_json::json!([{"source": diff, "sourceId": source_id}]),
                grid.gameplay_tile_view(),
                Some(self.server_entities.entity_map_mut()),
            )?;
            scripted.frame = Some(outcome.object);
            scripted.unique_id = outcome.unique_id;
            scripted.script_failed |= outcome.failed;
            Ok(outcome.value)
        })();
        let publish = self.publish_scripted_object(&mut scripted, None);
        let smash = scripted.frame.as_mut().and_then(|frame| frame.smash.take());
        self.scripted_objects.insert(object_id, scripted);
        if publish? {
            if let Some(service) = self.objects.as_ref() { service.persist()?; }
        }
        if let Some(smash) = smash { self.break_object(object_id, smash)?; }
        match result? {
            // No onInteraction (or no script): ObjectConfig interactAction.
            None => self.interact_object(entity_id),
            Some(JsonValue::Null) => Ok(Some(crate::entity::EntityInteractionAction::none())),
            Some(JsonValue::String(action)) => Ok(Some(crate::entity::EntityInteractionAction {
                action: crate::entity::VanillaInteractAction::parse(&action)?,
                data: JsonValue::Null,
            })),
            Some(value) => {
                let action = value.get(0).and_then(JsonValue::as_str).context("onInteraction result must name an action")?;
                Ok(Some(crate::entity::EntityInteractionAction {
                    action: crate::entity::VanillaInteractAction::parse(action)?,
                    data: value.get(1).cloned().unwrap_or(JsonValue::Null),
                }))
            }
        }
    }

    /// `Object::receiveMessage`. `None` when `entity_id` is not a scripted
    /// Object; `Some(Err)` when it is but nothing handled the message.
    pub(super) fn message_scripted_object(
        &mut self,
        lua: &mut WorldGameplayLuaRuntime,
        entity_id: i32,
        message: &str,
        arguments: &[JsonValue],
        is_local: bool,
    ) -> Result<Option<std::result::Result<JsonValue, String>>> {
        let Some(object_id) = self.scripted_entities.get(&entity_id).copied() else { return Ok(None); };
        let Some(mut scripted) = self.scripted_objects.remove(&object_id) else { return Ok(None); };
        let result = (|| -> Result<Option<JsonValue>> {
            if scripted.spec.is_none() || scripted.script_failed { return Ok(None); }
            let frame = scripted.frame.take().context("scripted Object frame missing")?;
            let world = self.gameplay_lua_snapshot(WorldStep(self.world_step()))?;
            let base_gravity = self.world_gravity;
            let storage = self.storage.as_mut().context("scripted Object requires World storage")?;
            let mut grid = RuntimeEntityGrid { storage, base_gravity, occupancy: tile_occupancy!(self), edits: None };
            let (outcome, value) = lua.message_object(
                entity_id, scripted.unique_id.clone(), scripted.config.clone(), frame, world,
                message, arguments, is_local, grid.gameplay_tile_view(),
                Some(self.server_entities.entity_map_mut()),
            )?;
            scripted.frame = Some(outcome.object);
            scripted.unique_id = outcome.unique_id;
            scripted.script_failed |= outcome.failed;
            Ok(value)
        })();
        let publish = self.publish_scripted_object(&mut scripted, None);
        let smash = scripted.frame.as_mut().and_then(|frame| frame.smash.take());
        self.scripted_objects.insert(object_id, scripted);
        if publish? {
            if let Some(service) = self.objects.as_ref() { service.persist()?; }
        }
        if let Some(smash) = smash { self.break_scripted(object_id, smash)?; }
        Ok(Some(match result? {
            Some(value) => Ok(value),
            None => Err(crate::gameplay_lua::world_runtime::NOT_HANDLED.to_owned()),
        }))
    }

    pub(super) fn is_scripted_object_entity(&self, entity_id: i32) -> bool {
        self.scripted_entities.contains_key(&entity_id)
    }
}
