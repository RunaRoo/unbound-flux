//! Entity messaging for gameplay Lua: `world.sendEntityMessage`,
//! `message.setHandler`, `world.callScriptedEntity` and the RpcPromise
//! objects scripts poll.
//!
//! Vanilla semantics (`WorldServer::sendEntityMessage`):
//! * a server-master target receives the message synchronously, so the
//!   promise is already finished when `sendEntityMessage` returns;
//! * a client-master target gets an `EntityMessage` packet and the promise
//!   finishes when the client's `EntityMessageResponse` arrives;
//! * an unknown target fails with "Unknown entity", an unhandled message with
//!   "Message not handled by entity".
//!
//! Synchronous delivery nests the callee's handler inside the caller's
//! script call. All nesting is driven from the Lua side (`__enter` /
//! `__leave` host calls around the handler), so the host lock is never held
//! across Lua and the callee runs inside its own execution window: its
//! frame is moved out of the lent entity arena and committed back on leave.
//!
//! Two cases cannot nest and are delivered by the World owner right after
//! the entity tick instead (the promise is pending until then):
//! * the handler lives in the other Lua VM (entity lane vs status lane);
//! * the target is already executing further up the nested call chain.

use super::*;
use crate::game::EntityId;
use std::collections::HashMap;

/// Maximum depth of synchronously nested message / callScriptedEntity calls.
const MAX_NESTED_CALLS: usize = 16;
/// Upper bound on finished-but-unpolled and in-flight promises per World.
const MAX_PROMISES: usize = 16_384;
/// Client responses that never arrive (disconnect) fail after this long.
const REMOTE_MESSAGE_TIMEOUT_STEPS: u64 = 60 * 120;

pub const UNKNOWN_ENTITY: &str = "Unknown entity";
pub const NOT_HANDLED: &str = "Message not handled by entity";

pub type ServerEntityMap = BTreeMap<EntityId, ServerEntity>;

/// Raw pointer to the server entity map lent by `ArenaGuard`. The entity
/// whose script is running has been detached from the map by the caller.
#[derive(Default)]
pub(super) struct ArenaSlot(Option<*mut ServerEntityMap>);

// SAFETY: installed only for one synchronous script call on the World owner
// thread and cleared before the lent borrow ends (see `ArenaGuard`).
unsafe impl Send for ArenaSlot {}

pub(super) struct ArenaGuard {
    host: Arc<Mutex<HostState>>,
    installed: bool,
}

impl ArenaGuard {
    pub(super) fn install(host: &Arc<Mutex<HostState>>, arena: Option<&mut ServerEntityMap>) -> Result<Self> {
        let Some(arena) = arena else {
            return Ok(Self { host: host.clone(), installed: false });
        };
        host.lock()
            .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?
            .arena = ArenaSlot(Some(arena as *mut ServerEntityMap));
        Ok(Self { host: host.clone(), installed: true })
    }
}

impl Drop for ArenaGuard {
    fn drop(&mut self) {
        if !self.installed { return; }
        match self.host.lock() {
            Ok(mut host) => host.arena = ArenaSlot(None),
            Err(poisoned) => poisoned.into_inner().arena = ArenaSlot(None),
        }
    }
}

/// Master state of a scripted Object detached for one nested script call.
pub struct LentObject {
    pub object: object::ObjectFrameState,
    pub unique_id: Option<String>,
    pub config: Arc<JsonValue>,
}

/// The World's scripted Objects, lent to the Lua host while entity scripts
/// run so `world.callScriptedEntity` can enter an Object script
/// synchronously (Vanilla: WorldEntityCallbacks::callScriptedEntity ->
/// ScriptedEntity::callScript on any master scripted entity).
pub trait ObjectFrameLender {
    /// `None`: not a scripted Object, its script failed, or it is executing.
    fn take_object(&mut self, entity_id: i32) -> Option<LentObject>;
    fn return_object(&mut self, entity_id: i32, object: object::ObjectFrameState, unique_id: Option<String>, failed: bool);
}

/// Raw pointer to the lender installed by `ObjectLendGuard`.
#[derive(Default)]
pub(super) struct ObjectLenderSlot(Option<*mut (dyn ObjectFrameLender + 'static)>);

// SAFETY: installed only while the lent borrow is alive on the World owner
// thread (the guard carries that borrow's lifetime) and cleared on drop.
unsafe impl Send for ObjectLenderSlot {}

pub struct ObjectLendGuard<'a> {
    host: Arc<Mutex<HostState>>,
    _lent: std::marker::PhantomData<&'a mut ()>,
}

impl<'a> ObjectLendGuard<'a> {
    pub(super) fn install(host: &Arc<Mutex<HostState>>, lender: &'a mut dyn ObjectFrameLender) -> Result<Self> {
        let pointer: *mut (dyn ObjectFrameLender + '_) = lender;
        // SAFETY: only the trait-object lifetime bound is erased; the guard
        // keeps the borrow alive and clears the pointer before it ends.
        let pointer: *mut (dyn ObjectFrameLender + 'static) = unsafe { std::mem::transmute(pointer) };
        host.lock()
            .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?
            .object_lender = ObjectLenderSlot(Some(pointer));
        Ok(Self { host: host.clone(), _lent: std::marker::PhantomData })
    }
}

impl Drop for ObjectLendGuard<'_> {
    fn drop(&mut self) {
        match self.host.lock() {
            Ok(mut host) => host.object_lender = ObjectLenderSlot(None),
            Err(poisoned) => poisoned.into_inner().object_lender = ObjectLenderSlot(None),
        }
    }
}

/// Saved caller state while a nested callee runs.
pub(super) struct NestedFrame {
    caller_context: Option<u64>,
    callee: NestedCallee,
}

pub(super) enum NestedCallee {
    /// Script-created Monster not yet published into the World arena.
    Prepared { entity_id: i32, caller_frame: Option<ExecutionFrame> },
    /// Callee entity's state was moved out of the lent arena; the caller's
    /// frame is parked here.
    Arena { entity_id: i32, caller_frame: Option<ExecutionFrame> },
    /// Callee is a scripted Object taken from the lent `ObjectFrameLender`.
    Object { entity_id: i32, caller_frame: Option<ExecutionFrame> },
    /// Another context of the entity that is already executing (status
    /// primary <-> unique effect): the frame stays, only config is swapped.
    SameEntity { config: Arc<JsonValue>, parameters: Arc<JsonValue> },
    /// Re-entrant call into an entity whose frame is parked further up this
    /// stack (a tech station spawns its pet, the pet calls the station back):
    /// the parked frame is borrowed and returned to `slot` on leave.
    Reentrant { slot: usize, caller_frame: Option<ExecutionFrame> },
}

#[derive(Debug, Clone)]
pub struct DeferredEntityMessage {
    pub token: u64,
    pub target: i32,
    pub message: String,
    pub arguments: Vec<JsonValue>,
}

#[derive(Debug)]
enum PromiseState {
    Pending { created_step: u64 },
    /// Resolved by the World owner without a timeout
    /// (`world.enqueuePlacement`: Vanilla waits until a sector fits).
    Waiting,
    Done(std::result::Result<JsonValue, String>),
}

#[derive(Default)]
pub(super) struct MessagingState {
    pub(super) nested: Vec<NestedFrame>,
    /// Entity id -> its contexts in Vanilla receiveMessage order
    /// (entity script, primary status script, unique effects).
    pub(super) entity_contexts: HashMap<i32, Vec<u64>>,
    /// Entities whose script errored inside a message handler while their
    /// state was held by an execution frame; applied by the frame owner.
    pub(super) failed_entities: BTreeSet<i32>,
    deferred: Vec<DeferredEntityMessage>,
    promises: BTreeMap<u64, PromiseState>,
    remote: HashMap<[u8; 16], (u64, u16)>,
    next_token: u64,
    step: u64,
}

fn failure(error: &str) -> JsonValue { json!({"kind": "fail", "error": error}) }

impl HostState {
    fn lane_rank(&self, id: u64) -> (u8, u64) {
        match self.contexts.get(&id) {
            Some(context) if context.lane == GameplayLuaLane::Entity => (0, id),
            Some(context) if context.effect_name.is_none() => (1, id),
            _ => (2, id),
        }
    }

    pub(super) fn index_context(&mut self, id: u64) {
        let Some(entity_id) = self.contexts.get(&id).map(|context| context.entity_id) else { return; };
        let mut ids = self.messaging.entity_contexts.remove(&entity_id).unwrap_or_default();
        if !ids.contains(&id) { ids.push(id); }
        ids.sort_by_key(|id| self.lane_rank(*id));
        self.messaging.entity_contexts.insert(entity_id, ids);
    }

    /// Remove a context and its message index entry.
    pub(super) fn remove_context(&mut self, id: u64) -> Option<ContextState> {
        let removed = self.contexts.remove(&id)?;
        if let Some(ids) = self.messaging.entity_contexts.get_mut(&removed.entity_id) {
            ids.retain(|other| *other != id);
            if ids.is_empty() { self.messaging.entity_contexts.remove(&removed.entity_id); }
        }
        Some(removed)
    }

    /// Contexts of `entity_id` with a live handler for `message`, in order.
    pub(super) fn handler_contexts(&self, entity_id: i32, message: &str) -> Vec<(u64, GameplayLuaLane)> {
        self.messaging.entity_contexts.get(&entity_id).into_iter().flatten()
            .filter_map(|id| self.contexts.get(id))
            .filter(|context| context.initialized && !context.failed && context.handlers.contains(message))
            .map(|context| (context.id, context.lane))
            .collect()
    }

    pub(super) fn take_entity_failure(&mut self, entity_id: i32) -> bool {
        self.messaging.failed_entities.remove(&entity_id)
    }

    pub(super) fn arena_mut(&mut self) -> Option<&mut ServerEntityMap> {
        // SAFETY: see `ArenaSlot`; the pointer is valid while installed and
        // only reached from the World owner thread under the host lock.
        self.arena.0.map(|pointer| unsafe { &mut *pointer })
    }

    fn busy_entity(&self, entity_id: i32) -> bool {
        self.current.as_ref().is_some_and(|frame| frame.entity_id == entity_id)
            || self.messaging.nested.iter().any(|nested| matches!(
                &nested.callee,
                NestedCallee::Prepared { caller_frame: Some(frame), .. }
                    | NestedCallee::Arena { caller_frame: Some(frame), .. }
                    | NestedCallee::Object { caller_frame: Some(frame), .. } if frame.entity_id == entity_id
            ))
    }

    /// Index of the nested entry parking `entity_id`'s frame.
    fn parked_frame_slot(&self, entity_id: i32) -> Option<usize> {
        self.messaging.nested.iter().position(|nested| matches!(
            &nested.callee,
            NestedCallee::Prepared { caller_frame: Some(frame), .. }
                | NestedCallee::Arena { caller_frame: Some(frame), .. }
                | NestedCallee::Object { caller_frame: Some(frame), .. }
                | NestedCallee::Reentrant { caller_frame: Some(frame), .. } if frame.entity_id == entity_id
        ))
    }

    fn parked_frame_mut(&mut self, slot: usize) -> Option<&mut Option<ExecutionFrame>> {
        match &mut self.messaging.nested.get_mut(slot)?.callee {
            NestedCallee::Prepared { caller_frame, .. }
            | NestedCallee::Arena { caller_frame, .. }
            | NestedCallee::Object { caller_frame, .. }
            | NestedCallee::Reentrant { caller_frame, .. } => Some(caller_frame),
            NestedCallee::SameEntity { .. } => None,
        }
    }

    pub(super) fn executing_frame(&self, entity_id: i32) -> Option<&ExecutionFrame> {
        self.current.as_ref().filter(|frame| frame.entity_id == entity_id).or_else(||
            self.messaging.nested.iter().find_map(|nested| match &nested.callee {
                NestedCallee::Prepared { caller_frame: Some(frame), .. }
                    | NestedCallee::Arena { caller_frame: Some(frame), .. }
                    | NestedCallee::Object { caller_frame: Some(frame), .. } if frame.entity_id == entity_id => Some(frame),
                _ => None,
            }))
    }

    fn object_lender_mut(&mut self) -> Option<&mut dyn ObjectFrameLender> {
        // SAFETY: see `ObjectLenderSlot`; valid while installed and only
        // reached from the World owner thread under the host lock.
        self.object_lender.0.map(|pointer| unsafe { &mut *pointer as &mut dyn ObjectFrameLender })
    }

    fn resolve_target(&mut self, target: &JsonValue) -> Result<Option<i32>> {
        if let Some(unique) = target.as_str() {
            let current = self.current.as_ref()
                .filter(|frame| frame.unique_id.as_deref() == Some(unique))
                .map(|frame| frame.entity_id);
            if current.is_some() { return Ok(current); }
            let parked = self.messaging.nested.iter().find_map(|nested| match &nested.callee {
                NestedCallee::Prepared { caller_frame: Some(frame), .. }
                    | NestedCallee::Arena { caller_frame: Some(frame), .. }
                    if frame.unique_id.as_deref() == Some(unique) => Some(frame.entity_id),
                _ => None,
            });
            if parked.is_some() { return Ok(parked); }
            if let Some(entity) = self.prepared_spawns.values().find(|entity| entity.unique_id.as_deref() == Some(unique)) {
                return Ok(Some(entity.handle.id.0));
            }
            // WorldServer::sendEntityMessage resolves unique ids of every
            // entity type, including Objects and ContainerObjects.
            let object = self.world_objects.objects.as_ref()
                .and_then(|service| service.object_for_unique_id(unique).and_then(|id| service.get(id)))
                .and_then(|state| state.entity_id);
            let container = self.world_objects.containers.as_ref()
                .and_then(|service| service.container_for_unique_id(unique).and_then(|id| service.snapshot(id).ok()))
                .and_then(|state| state.entity_id);
            if let Some(entity_id) = object.or(container) { return Ok(Some(entity_id)); }
            let served = self.arena_mut().and_then(|arena| arena.values()
                .find(|entity| entity.unique_id.as_deref() == Some(unique))
                .map(|entity| entity.handle.id.0));
            return Ok(served.or_else(|| self.current.as_ref()
                .and_then(|frame| frame.world.player_by_unique_id(unique)).map(|player| player.id.0)));
        }
        json_integer(target)
            .and_then(|id| i32::try_from(id).ok())
            .map(Some)
            .context("world.sendEntityMessage expects an entity id or unique id string")
    }

    fn new_promise(&mut self, state: PromiseState) -> u64 {
        let messaging = &mut self.messaging;
        messaging.next_token = messaging.next_token.wrapping_add(1).max(1);
        let token = messaging.next_token;
        if messaging.promises.len() >= MAX_PROMISES {
            if let Some(oldest) = messaging.promises.keys().next().copied() {
                messaging.promises.remove(&oldest);
            }
        }
        messaging.promises.insert(token, state);
        token
    }

    fn defer(&mut self, target: i32, message: &str, arguments: Vec<JsonValue>) -> JsonValue {
        let created_step = self.messaging.step;
        let token = self.new_promise(PromiseState::Pending { created_step });
        self.messaging.deferred.push(DeferredEntityMessage {
            token,
            target,
            message: message.to_owned(),
            arguments,
        });
        json!({"kind": "pending", "token": token})
    }

    /// `message.__route(target, message, ...)`: decide how to deliver.
    fn route_message(&mut self, caller: u64, args: &[JsonValue]) -> Result<JsonValue> {
        let message = string_arg(args, 1)?.into_owned();
        let arguments = args.get(2..).unwrap_or_default().to_vec();
        let caller_lane = self.context(caller)?.lane;
        let Some(target) = self.resolve_target(args.first().unwrap_or(&JsonValue::Null))? else {
            return Ok(failure(UNKNOWN_ENTITY));
        };
        let is_self = self.current.as_ref().is_some_and(|frame| frame.entity_id == target);
        if !is_self && self.busy_entity(target) {
            // Already executing further up the chain: cannot nest.
            return Ok(self.defer(target, &message, arguments));
        }
        // Objects are lent through the object lender, not the entity arena
        // (as for callScriptedEntity): a scripted Object answers in the call.
        let lent_object = self.object_lender.0.is_some() && self.messaging.entity_contexts.get(&target).into_iter().flatten()
            .filter_map(|id| self.contexts.get(id))
            .any(|context| context.context == ScriptContextKind::Object);
        let local = is_self || lent_object || self.prepared_spawns.contains_key(&EntityId(target))
            || self.arena_mut().is_some_and(|arena| arena.contains_key(&EntityId(target)));
        if !local {
            // Client-master entity, an entity outside the lent arena, or
            // unknown: resolved by the World owner after the tick.
            return Ok(self.defer(target, &message, arguments));
        }
        let handlers = self.handler_contexts(target, &message);
        let Some((context, lane)) = handlers.first().copied() else {
            let initialized = self.messaging.entity_contexts.get(&target).is_some_and(|ids| !ids.is_empty());
            let scripted = is_self || self.arena_mut()
                .and_then(|arena| arena.get(&EntityId(target)))
                .is_some_and(|entity| entity.script.as_ref().is_some_and(|spec| spec.scripted()) && !entity.script_failed);
            if scripted && !initialized {
                // Spawned this tick, script init not run yet. Vanilla runs
                // init when the entity is added, so deliver after the tick.
                return Ok(self.defer(target, &message, arguments));
            }
            return Ok(failure(NOT_HANDLED));
        };
        if lane != caller_lane || self.messaging.nested.len() >= MAX_NESTED_CALLS {
            return Ok(self.defer(target, &message, arguments));
        }
        let count = arguments.len();
        Ok(json!({
            "kind": "call",
            "context": context,
            "enter": context != caller,
            "args": arguments,
            "n": count,
        }))
    }

    fn target_is_object(&self, target: i32) -> bool {
        self.current.as_ref().is_some_and(|frame| {
            frame.world.entities.get(&target).or_else(|| frame.world.static_entities.get(&target))
                .is_some_and(|entity| entity.entity_type == "object")
        })
    }

    /// Stagehand::callScript is `m_scriptComponent.invoke`: a stagehand with
    /// no scripts (spawn-point markers) yields nil instead of an error.
    fn target_is_stagehand(&self, target: i32) -> bool {
        self.current.as_ref().is_some_and(|frame| {
            frame.world.entities.get(&target).or_else(|| frame.world.static_entities.get(&target))
                .is_some_and(|entity| entity.entity_type == "stagehand")
        })
    }

    /// `message.__routeCall(target)` for `world.callScriptedEntity`.
    fn route_call(&mut self, caller: u64, args: &[JsonValue]) -> Result<JsonValue> {
        let target = i32_arg(args, 0)?;
        let caller_lane = self.context(caller)?.lane;
        let is_self = self.current.as_ref().is_some_and(|frame| frame.entity_id == target);
        let context = self.messaging.entity_contexts.get(&target).into_iter().flatten()
            .filter_map(|id| self.contexts.get(id))
            .find(|context| context.lane == GameplayLuaLane::Entity && context.initialized && !context.failed)
            .map(|context| (context.id, context.context == ScriptContextKind::Object));
        let is_object = context.is_some_and(|(_, object)| object);
        // Vanilla Lua contexts are re-entrant: a callee may call back into
        // an entity that is waiting further up the call chain.
        let reentrant = !is_self && self.parked_frame_slot(target).is_some();
        let local = is_self || reentrant
            || (!self.busy_entity(target) && if self.prepared_spawns.contains_key(&EntityId(target)) {
                true
            } else if is_object {
                self.object_lender.0.is_some()
            } else {
                self.arena_mut().is_some_and(|arena| arena.contains_key(&EntityId(target)))
            });
        let context = context.map(|(id, _)| id);
        match context {
            Some(context)
                if local && caller_lane == GameplayLuaLane::Entity
                    && self.messaging.nested.len() < MAX_NESTED_CALLS =>
            {
                Ok(json!({"context": context, "enter": context != caller}))
            }
            // Every Vanilla Object is a ScriptedEntity: Object::callScript on
            // one without (initialized) scripts invokes nothing and returns
            // nil. Villagers ask every nearby Object "npcToy.isAvailable".
            None if self.target_is_object(target) => Ok(json!({"none": true})),
            None if self.target_is_stagehand(target) => Ok(json!({"none": true})),
            // LuaBaseComponent::invoke on a script in its error state (or not
            // initialized) returns nothing: the call yields nil.
            None if self.messaging.entity_contexts.get(&target).into_iter().flatten()
                .filter_map(|id| self.contexts.get(id))
                .any(|context| context.lane == GameplayLuaLane::Entity && (context.failed || !context.initialized)) =>
                Ok(json!({"none": true})),
            _ => bail!("Entity {target} does not exist or is not a local master scripted entity"),
        }
    }

    /// Vanilla: ActiveItem::makeActiveItemCallbacks / callOtherHandScript.
    /// Both hand scripts share owner state but retain their own Lua globals,
    /// item callbacks and configuration. Unlike an entity message this is a
    /// synchronous Lua call, never an RPC promise or a JSON result copy.
    fn route_other_hand(&self, caller: u64) -> Result<JsonValue> {
        let context = self.context(caller)?;
        if context.context != ScriptContextKind::ActiveItem { bail!("other-hand call outside an ActiveItem"); }
        let frame = self.frame(caller)?;
        let hand = if context.effect_name.as_deref() == Some("primary") { 1 } else { 0 };
        let Some(item) = frame.creature.as_ref().and_then(|c| c.npc.as_ref())
            .and_then(|npc| npc.active_items[hand].as_ref()) else { return Ok(JsonValue::Null); };
        let name = if hand == 0 { "primary" } else { "alt" };
        let target = self.messaging.entity_contexts.get(&context.entity_id).into_iter().flatten()
            .filter_map(|id| self.contexts.get(id)).find(|target| {
            target.entity_id == context.entity_id && target.context == ScriptContextKind::ActiveItem
                && target.effect_name.as_deref() == Some(name) && target.item_generation == Some(item.generation)
                && target.initialized && !target.failed
            });
        if self.messaging.nested.len() >= MAX_NESTED_CALLS { bail!("other-hand script nesting exceeds {MAX_NESTED_CALLS} levels"); }
        Ok(target.map(|target| json!({"context": target.id})).unwrap_or(JsonValue::Null))
    }

    /// `message.__enter(context)`: move the callee into the execution window.
    fn enter_nested(&mut self, callee: u64) -> Result<()> {
        if self.messaging.nested.len() >= MAX_NESTED_CALLS {
            bail!("entity message nesting exceeds {MAX_NESTED_CALLS} levels");
        }
        let (entity_id, lane, effect_name, kind) = {
            let context = self.context(callee)?;
            (context.entity_id, context.lane, context.effect_name.clone(), context.context)
        };
        let current = self.current.as_mut().context("entity message enter outside an execution window")?;
        if current.entity_id == entity_id {
            let (config, parameters) = match &effect_name {
                Some(name) if kind == ScriptContextKind::ActiveItem => {
                    let hand = usize::from(name == "alt");
                    let config = current.creature.as_ref().and_then(|c| c.npc.as_ref())
                        .and_then(|npc| npc.active_items[hand].as_ref())
                        .context("other-hand ActiveItem left its owner")?.instance.clone();
                    (config.clone(), config)
                }
                Some(name) => {
                    let config = current.status.unique_effect(name)
                        .map(|effect| effect.definition.effect_config.clone())
                        .unwrap_or_else(|| Arc::new(json!({})));
                    (config.clone(), config)
                }
                None if lane == GameplayLuaLane::Status => (Arc::new(json!({})), Arc::new(json!({}))),
                None => (current.config.clone(), current.parameters.clone()),
            };
            let saved_config = std::mem::replace(&mut current.config, config);
            let saved_parameters = std::mem::replace(&mut current.parameters, parameters);
            let caller_context = self.current_context.replace(callee);
            self.messaging.nested.push(NestedFrame {
                caller_context,
                callee: NestedCallee::SameEntity { config: saved_config, parameters: saved_parameters },
            });
            return Ok(());
        }
        let world = current.world.clone();
        if let Some(slot) = self.parked_frame_slot(entity_id) {
            let frame = self.parked_frame_mut(slot).and_then(Option::take);
            let caller_frame = std::mem::replace(&mut self.current, frame);
            let caller_context = self.current_context.replace(callee);
            self.messaging.nested.push(NestedFrame { caller_context, callee: NestedCallee::Reentrant { slot, caller_frame } });
            return Ok(());
        }
        if let Some(entity) = self.prepared_spawns.get_mut(&EntityId(entity_id)) {
            let spec = entity.script.clone().context("prepared Monster has no script")?;
            let frame = ExecutionFrame::take_from_entity(entity, spec.config.clone(), spec.parameters.clone(), world);
            let caller_frame = self.current.replace(frame);
            let caller_context = self.current_context.replace(callee);
            self.messaging.nested.push(NestedFrame { caller_context,
                callee: NestedCallee::Prepared { entity_id, caller_frame } });
            return Ok(());
        }
        if kind == ScriptContextKind::Object {
            let lent = self.object_lender_mut().and_then(|lender| lender.take_object(entity_id))
                .with_context(|| format!("Entity {entity_id} does not exist or is not a local master scripted entity"))?;
            let frame = ExecutionFrame::for_object(entity_id, lent.unique_id, lent.config, world, lent.object);
            let caller_frame = self.current.replace(frame);
            let caller_context = self.current_context.replace(callee);
            self.messaging.nested.push(NestedFrame {
                caller_context,
                callee: NestedCallee::Object { entity_id, caller_frame },
            });
            return Ok(());
        }
        let arena = self.arena_mut().context("entity message enter without a lent entity arena")?;
        let entity = arena.get_mut(&EntityId(entity_id))
            .with_context(|| format!("entity message target {entity_id} left the World"))?;
        let (config, parameters) = match &effect_name {
            Some(name) => {
                let config = entity.status.unique_effect(name)
                    .map(|effect| effect.definition.effect_config.clone())
                    .unwrap_or_else(|| Arc::new(json!({})));
                (config.clone(), config)
            }
            None if lane == GameplayLuaLane::Status => (Arc::new(json!({})), Arc::new(json!({}))),
            None => entity.script.as_ref()
                .map(|spec| (spec.config.clone(), spec.parameters.clone()))
                .unwrap_or_else(|| (Arc::new(json!({})), Arc::new(json!({})))),
        };
        let frame = ExecutionFrame::take_from_entity(entity, config, parameters, world);
        let caller_frame = self.current.replace(frame);
        let caller_context = self.current_context.replace(callee);
        self.messaging.nested.push(NestedFrame {
            caller_context,
            callee: NestedCallee::Arena { entity_id, caller_frame },
        });
        Ok(())
    }

    /// `message.__leave(failed)`: commit the callee and restore the caller.
    pub(super) fn leave_nested(&mut self, failed: bool) -> Result<()> {
        let nested = self.messaging.nested.pop().context("entity message leave without enter")?;
        let callee_context = self.current_context;
        if failed {
            if let Some(callee) = callee_context { self.fail_context(callee); }
        }
        match nested.callee {
            NestedCallee::Prepared { entity_id, caller_frame } => {
                let frame = std::mem::replace(&mut self.current, caller_frame);
                self.current_context = nested.caller_context;
                let entity_failed = self.take_entity_failure(entity_id) || failed;
                let entity = self.prepared_spawns.get_mut(&EntityId(entity_id))
                    .context("prepared Monster disappeared during nested call")?;
                if let Some(frame) = frame { frame.commit(entity); }
                entity.script_failed |= entity_failed;
                entity.mark_dirty();
            }
            NestedCallee::SameEntity { config, parameters } => {
                if let Some(frame) = self.current.as_mut() {
                    frame.config = config;
                    frame.parameters = parameters;
                }
                self.current_context = nested.caller_context;
            }
            NestedCallee::Object { entity_id, caller_frame } => {
                let frame = std::mem::replace(&mut self.current, caller_frame);
                self.current_context = nested.caller_context;
                let entity_failed = self.take_entity_failure(entity_id) || failed;
                let mut frame = frame.context("Object execution frame lost during a nested call")?;
                let object = *frame.object.take().context("Object frame state lost during a nested call")?;
                let unique_id = frame.unique_id.take();
                self.object_lender_mut().context("nested Object call outlived its lender")?
                    .return_object(entity_id, object, unique_id, entity_failed);
            }
            NestedCallee::Reentrant { slot, caller_frame } => {
                let frame = std::mem::replace(&mut self.current, caller_frame);
                self.current_context = nested.caller_context;
                let parked = self.parked_frame_mut(slot).context("re-entrant call lost its parked frame")?;
                *parked = frame;
            }
            NestedCallee::Arena { entity_id, caller_frame } => {
                let frame = std::mem::replace(&mut self.current, caller_frame);
                self.current_context = nested.caller_context;
                let entity_failed = self.take_entity_failure(entity_id);
                let arena = self.arena_mut().context("entity message leave without a lent entity arena")?;
                let entity = arena.get_mut(&EntityId(entity_id))
                    .with_context(|| format!("entity message target {entity_id} left the World"))?;
                if let Some(frame) = frame { frame.commit(entity); }
                if entity_failed { entity.script_failed = true; }
                entity.mark_dirty();
            }
        }
        Ok(())
    }

    /// Unwind nesting left open by an error escaping a nested call.
    pub(super) fn unwind_nested(&mut self) {
        while !self.messaging.nested.is_empty() {
            if let Err(error) = self.leave_nested(true) {
                tracing::error!(%error, "failed to unwind nested gameplay Lua message frame");
                self.messaging.nested.clear();
            }
        }
    }

    /// A handler raised: Vanilla `setError` on the callee's script component.
    pub(super) fn fail_context(&mut self, id: u64) {
        let Some(context) = self.contexts.get_mut(&id) else { return; };
        context.failed = true;
        if context.context == ScriptContextKind::ActiveItem {
            let hand = usize::from(context.effect_name.as_deref() == Some("alt"));
            if let Some(item) = self.current.as_mut().and_then(|f| f.creature.as_mut())
                .and_then(|c| c.npc.as_mut()).and_then(|npc| npc.active_items[hand].as_mut()) {
                if Some(item.generation) == context.item_generation { item.script_failed = true; }
            }
            return;
        }
        if context.lane == GameplayLuaLane::Entity || context.effect_name.is_none() {
            let entity_id = context.entity_id;
            self.messaging.failed_entities.insert(entity_id);
        }
    }

    fn poll_promise(&mut self, token: u64) -> JsonValue {
        match self.messaging.promises.get(&token) {
            Some(PromiseState::Pending { .. } | PromiseState::Waiting) => JsonValue::Null,
            Some(PromiseState::Done(_)) => match self.messaging.promises.remove(&token) {
                Some(PromiseState::Done(Ok(value))) => json!({"ok": true, "value": value}),
                Some(PromiseState::Done(Err(error))) => json!({"ok": false, "error": error}),
                _ => JsonValue::Null,
            },
            // Pruned or never existed.
            None => json!({"ok": false, "error": "Promise expired"}),
        }
    }

    /// A promise the World owner resolves later (`resolve_message`).
    pub(super) fn new_waiting_promise(&mut self) -> u64 { self.new_promise(PromiseState::Waiting) }

    pub(super) fn resolve_promise(&mut self, token: u64, result: std::result::Result<JsonValue, String>) {
        if let Some(state) = self.messaging.promises.get_mut(&token) {
            *state = PromiseState::Done(result);
        }
    }
}

/// `message.*` host calls used by the prelude's messaging wrappers.
pub(super) fn dispatch_message(host: &mut HostState, caller: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    match name {
        "__setHandler" => {
            let message = string_arg(args, 0)?.into_owned();
            let present = bool_arg(args, 1)?;
            let context = host.context_mut(caller)?;
            if present { context.handlers.insert(message); } else { context.handlers.remove(&message); }
            Ok(JsonValue::Null)
        }
        "__route" => host.route_message(caller, args),
        "__routeCall" => host.route_call(caller, args),
        "__prepareSpawn" => {
            let entity_id = i32_arg(args, 0)?;
            match host.prepare_pending_monster(caller, entity_id) {
                Ok(request) => Ok(request),
                Err(error) => {
                    // WorldCallbacks::spawnMonster catches construction errors,
                    // logs them and returns nil rather than failing the caller.
                    host.pending_spawns.retain(|spawn| !matches!(spawn,
                        crate::gameplay_lua::ScriptedSpawn::Monster {id, ..}
                        | crate::gameplay_lua::ScriptedSpawn::Npc {id, ..}
                        | crate::gameplay_lua::ScriptedSpawn::Stagehand {id, ..} if id.0 == entity_id));
                    host.prepared_spawns.remove(&EntityId(entity_id));
                    tracing::warn!(entity_id, %error, "Could not initialize script-created entity");
                    Ok(json!({"failed":true}))
                }
            }
        }
        "__callbacks" => {
            let contract = host.contract.context("callback set requires Lua contract")?;
            let context = host.context(caller)?;
            Ok(context_callbacks(contract, context.context, ContextVariant::of(context.context, context.effect_name.as_deref(), host.current.as_ref())))
        }
        "__finishSpawn" => {
            let id = u64::try_from(json_integer(args.first().unwrap_or(&JsonValue::Null))
                .context("finish spawn expects a context id")?)?;
            host.finish_pending_monster(id, args.get(1).and_then(JsonValue::as_str))?;
            Ok(JsonValue::Null)
        }
        "__otherHand" => host.route_other_hand(caller),
        "__enter" => {
            let callee = u64::try_from(json_integer(args.first().unwrap_or(&JsonValue::Null)).context("message.__enter expects a context id")?)?;
            if host.current_context != Some(caller) {
                bail!("message.__enter from context {caller} outside its execution window");
            }
            host.enter_nested(callee)?;
            Ok(JsonValue::Null)
        }
        "__leave" => {
            if let Some(error) = args.get(2).and_then(JsonValue::as_str) {
                // LuaBaseComponent::invoke: log, then setError.
                let entity_id = host.context(caller).map(|context| context.entity_id).unwrap_or_default();
                let function = args.get(1).and_then(JsonValue::as_str).unwrap_or("?");
                tracing::error!(entity_id, %error, "Exception while invoking lua function '{function}'");
            }
            host.leave_nested(bool_arg_default(args, 0, false)?)?;
            Ok(JsonValue::Null)
        }
        "__fail" => {
            let id = u64::try_from(json_integer(args.first().unwrap_or(&JsonValue::Null)).context("message.__fail expects a context id")?)?;
            host.fail_context(id);
            if let Some(error) = args.get(1).and_then(JsonValue::as_str) {
                tracing::error!(context_id = id, error, "gameplay Lua message handler failed");
                if host.context(id)?.context == ScriptContextKind::ActiveItem {
                    crate::starbound_lua::gameplay::report::record_gameplay_error(
                        "activeItem.callOtherHandScript", "", error);
                }
            }
            Ok(JsonValue::Null)
        }
        // Deep copy through the Json bridge, as Vanilla converts handler
        // results to Json and back.
        "__copy" => Ok(args.first().cloned().unwrap_or(JsonValue::Null)),
        "__poll" => {
            let token = json_integer(args.first().unwrap_or(&JsonValue::Null))
                .and_then(|token| u64::try_from(token).ok())
                .context("promise poll expects a token")?;
            Ok(host.poll_promise(token))
        }
        _ => bail!("unknown gameplay Lua messaging primitive message.{name}"),
    }
}

impl WorldGameplayLuaRuntime {
    /// Messages that could not be delivered synchronously this tick.
    /// Whether scripts queued messages for the World owner (cheap check
    /// before building a snapshot to deliver them).
    pub fn has_deferred_messages(&self) -> bool {
        self.host.lock().is_ok_and(|host| !host.messaging.deferred.is_empty())
    }

    pub fn take_deferred_messages(&mut self, step: u64) -> Vec<DeferredEntityMessage> {
        let Ok(mut host) = self.host.lock() else { return Vec::new(); };
        host.messaging.step = step;
        if step % 60 != 0 {
            return std::mem::take(&mut host.messaging.deferred);
        }
        // Fail requests whose responses never arrived.
        let expired = host.messaging.promises.iter()
            .filter_map(|(token, state)| match state {
                PromiseState::Pending { created_step } if step.saturating_sub(*created_step) > REMOTE_MESSAGE_TIMEOUT_STEPS => Some(*token),
                _ => None,
            })
            .collect::<Vec<_>>();
        if !expired.is_empty() {
            host.messaging.remote.retain(|_, (token, _)| !expired.contains(token));
            for token in expired { host.resolve_promise(token, Err("Client disconnected".to_owned())); }
        }
        std::mem::take(&mut host.messaging.deferred)
    }

    /// Put a deferred message back for the next tick (target not ready).
    /// Dropped once its promise is no longer pending (timed out).
    pub fn requeue_deferred_message(&mut self, message: DeferredEntityMessage) {
        let Ok(mut host) = self.host.lock() else { return; };
        if matches!(host.messaging.promises.get(&message.token), Some(PromiseState::Pending { .. })) {
            host.messaging.deferred.push(message);
        }
    }

    /// True once the entity's script contexts exist (init has run).
    pub fn entity_script_initialized(&self, entity_id: i32) -> bool {
        self.host.lock().ok()
            .is_some_and(|host| host.messaging.entity_contexts.get(&entity_id).is_some_and(|ids| !ids.is_empty()))
    }

    /// Fail requests awaiting a response from a client that left the World.
    pub fn fail_remote_messages_for(&mut self, owner: u16) {
        let Ok(mut host) = self.host.lock() else { return; };
        let tokens = host.messaging.remote.iter()
            .filter(|(_, (_, request_owner))| *request_owner == owner)
            .map(|(id, (token, _))| (*id, *token))
            .collect::<Vec<_>>();
        for (id, token) in tokens {
            host.messaging.remote.remove(&id);
            host.resolve_promise(token, Err("Client disconnected".to_owned()));
        }
    }

    pub fn resolve_message(&mut self, token: u64, result: std::result::Result<JsonValue, String>) {
        if let Ok(mut host) = self.host.lock() { host.resolve_promise(token, result); }
    }

    /// Track an `EntityMessage` sent to a client-master entity.
    pub fn register_remote_message(&mut self, request_id: [u8; 16], token: u64, owner: u16) {
        if let Ok(mut host) = self.host.lock() { host.messaging.remote.insert(request_id, (token, owner)); }
    }

    /// Client `EntityMessageResponse` for a request a script sent. Returns
    /// false when the request id is not one of this World's.
    pub fn complete_remote_message(
        &mut self,
        request_id: &[u8; 16],
        responder: u16,
        result: std::result::Result<JsonValue, String>,
    ) -> bool {
        let Ok(mut host) = self.host.lock() else { return false; };
        match host.messaging.remote.get(request_id).copied() {
            Some((token, owner)) if owner == responder => {
                host.messaging.remote.remove(request_id);
                host.resolve_promise(token, result);
                true
            }
            _ => false,
        }
    }

    /// Deliver a message to a server-master entity outside a script call
    /// (client `EntityMessage` packets, deferred script messages). Returns
    /// `None` when no context handled it. `entity` must be detached from
    /// `peers` so handlers may nest into other entities.
    pub fn deliver_entity_message(
        &mut self,
        entity: &mut ServerEntity,
        peers: Option<&mut ServerEntityMap>,
        world: Arc<GameplayWorldSnapshot>,
        tiles: Option<&mut dyn crate::gameplay_lua::GameplayTileView>,
        message: &str,
        arguments: &[JsonValue],
        is_local: bool,
    ) -> Result<Option<JsonValue>> {
        let entity_id = entity.handle.id.0;
        let candidates = self.host.lock()
            .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?
            .handler_contexts(entity_id, message);
        if candidates.is_empty() || entity.script_failed { return Ok(None); }
        let _tiles = TileViewGuard::install(&self.host, tiles)?;
        let _arena = ArenaGuard::install(&self.host, peers)?;
        let request = json!({
            "message": message,
            "isLocal": is_local,
            "arguments": arguments,
            "n": arguments.len(),
        });
        for (id, lane) in candidates {
            let (config, parameters) = {
                let host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
                let effect = host.context(id)?.effect_name.clone();
                match (lane, effect) {
                    (GameplayLuaLane::Status, Some(name)) => {
                        let config = entity.status.unique_effect(&name)
                            .map(|effect| effect.definition.effect_config.clone())
                            .unwrap_or_else(|| Arc::new(json!({})));
                        (config.clone(), config)
                    }
                    (GameplayLuaLane::Status, None) => (Arc::new(json!({})), Arc::new(json!({}))),
                    (GameplayLuaLane::Entity, _) => entity.script.as_ref()
                        .map(|spec| (spec.config.clone(), spec.parameters.clone()))
                        .unwrap_or_else(|| (Arc::new(json!({})), Arc::new(json!({})))),
                }
            };
            {
                let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
                host.current_context = Some(id);
                host.current = Some(ExecutionFrame::take_from_entity(entity, config, parameters, world.clone()));
            }
            let mut request = request.clone();
            request["id"] = json!(id);
            let outcome = match lane {
                GameplayLuaLane::Entity => self.entity_lane_mut().message_context(&request),
                GameplayLuaLane::Status => self.status_lane_mut().message_context(&request),
            };
            {
                let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
                host.unwind_nested();
                let frame = host.current.take();
                host.current_context = None;
                if let Some(frame) = frame { frame.commit(entity); }
                match &outcome {
                    Ok(MessageReply::Failed(_)) | Err(_) => host.fail_context(id),
                    _ => {}
                }
                if host.take_entity_failure(entity_id) { entity.script_failed = true; }
            }
            entity.mark_dirty();
            match outcome {
                Ok(MessageReply::Handled(value)) => return Ok(Some(value)),
                Ok(MessageReply::NotHandled) => {}
                Ok(MessageReply::Failed(error)) => {
                    tracing::error!(world = %self.world_id, entity_id, entity_message = message, %error,
                        "Exception while invoking lua message handler");
                }
                Err(error) => {
                    tracing::error!(world = %self.world_id, entity_id, entity_message = message, %error,
                        "gameplay Lua message delivery failed");
                }
            }
            if entity.script_failed { break; }
        }
        Ok(None)
    }
}

pub(super) enum MessageReply {
    Handled(JsonValue),
    NotHandled,
    Failed(String),
}

#[cfg(feature = "rustlua")]
impl SharedLane {
    pub(super) fn message_context(&mut self, request: &JsonValue) -> Result<MessageReply> {
        let request = serde_json::to_string(request)?;
        let response: String = self.lua.call_global1("__flux_context_message", request)
            .map_err(|error| anyhow::anyhow!("gameplay Lua message: {}", self.lua.get_error_message(error)))?;
        let value = decode_lua_response(&response, "message")?.unwrap_or(JsonValue::Null);
        if value.get("handled").and_then(JsonValue::as_bool) == Some(true) {
            return Ok(MessageReply::Handled(value.get("value").cloned().unwrap_or(JsonValue::Null)));
        }
        match value.get("error").and_then(JsonValue::as_str) {
            Some(error) => Ok(MessageReply::Failed(error.to_owned())),
            None => Ok(MessageReply::NotHandled),
        }
    }
}

/// Lua side of entity messaging, spliced into `SHARED_CONTEXT_PRELUDE`
/// before `install_callback_namespace`.
pub(super) const MESSAGING_PRELUDE: &str = r#"
local function context_path(env, path)
  local value = env
  for part in string.gmatch(path, '[^%.]+') do
    if type(value) ~= 'table' then return nil end
    value = value[part]
  end
  return value
end

-- RpcPromise<Json>: finished / succeeded / result / error.
local function make_promise(caller_id, done, ok, value, err, token)
  local state = {done = done, ok = ok, value = value, err = err, token = token}
  local function poll()
    if not state.done then
      local reply = __flux_gameplay_call_v(caller_id, 'message.__poll', state.token)
      if reply ~= nil then
        state.done = true
        state.ok = reply.ok == true
        state.value = reply.value
        state.err = reply.error
      end
    end
  end
  local promise = {}
  function promise:finished() poll() return state.done end
  function promise:succeeded() poll() return state.done and state.ok or false end
  function promise:result() poll() if state.done and state.ok then return state.value end return nil end
  function promise:error() poll() if state.done and not state.ok then return state.err end return nil end
  return promise
end

local function send_entity_message(caller, target_id, message, ...)
  local route = __flux_gameplay_call_v(caller.id, 'message.__route', target_id, message, ...)
  if route.kind == 'fail' then return make_promise(caller.id, true, false, nil, route.error) end
  if route.kind == 'pending' then return make_promise(caller.id, false, false, nil, nil, route.token) end
  local target = contexts[route.context]
  local handler = target and target.handlers[message]
  local ok, value
  if route.enter then __flux_gameplay_call_v(caller.id, 'message.__enter', route.context) end
  if type(handler) == 'function' then
    local args = route.args or {}
    ok, value = pcall(handler, message, true, table.unpack(args, 1, route.n or #args))
  else
    ok, value = false, nil
  end
  if route.enter then
    __flux_gameplay_call_v(route.context, 'message.__leave', handler ~= nil and not ok)
  elseif handler ~= nil and not ok then
    __flux_gameplay_call_v(caller.id, 'message.__fail', route.context, tostring(value))
  end
  if not ok then return make_promise(caller.id, true, false, nil, 'Message not handled by entity') end
  local copied, copy = pcall(__flux_gameplay_call_v, caller.id, 'message.__copy', value)
  if not copied then return make_promise(caller.id, true, false, nil, tostring(copy)) end
  return make_promise(caller.id, true, true, copy)
end

-- WorldEntityCallbacks::callScriptedEntity takes and returns LuaValues, and
-- all scripts of a World share one Lua engine: caller and callee see the
-- same tables, so what one adds the other finds.
local function call_scripted_entity(caller, target_id, name, ...)
  local route = __flux_gameplay_call_v(caller.id, 'message.__routeCall', target_id)
  if route.none then return nil end
  local target = contexts[route.context]
  if target == nil then
    error(string.format('Entity %s does not exist or is not a local master scripted entity', tostring(target_id)), 2)
  end
  local fn = context_path(target.env, name)
  if fn == nil then return nil end
  if route.enter then __flux_gameplay_call_v(caller.id, 'message.__enter', route.context) end
  local ok, value
  if type(fn) == 'function' then ok, value = pcall(fn, ...) else ok, value = false, 'not a function' end
  if route.enter then
    __flux_gameplay_call_v(route.context, 'message.__leave', not ok, name, (not ok) and tostring(value) or nil)
  elseif not ok then
    __flux_gameplay_call_v(caller.id, 'message.__fail', route.context, tostring(value))
  end
  if not ok then return nil end
  return value
end

local function call_other_hand_script(caller, name, ...)
  if type(name) == 'number' then name = tostring(name) end
  if type(name) ~= 'string' then error('callOtherHandScript expects a function name', 2) end
  local route = __flux_gameplay_call_v(caller.id, 'message.__otherHand')
  if route == nil then return nil end
  local target = contexts[route.context]
  if target == nil then return nil end
  local fn = context_path(target.env, name)
  if fn == nil then return nil end
  __flux_gameplay_call_v(caller.id, 'message.__enter', route.context)
  local ok, value
  if type(fn) == 'function' then ok, value = pcall(fn, ...) else ok, value = false, 'not a function' end
  if not ok then
    __flux_gameplay_call_v(route.context, 'message.__fail', route.context, tostring(value))
  end
  __flux_gameplay_call_v(route.context, 'message.__leave', false)
  if not ok then return nil end
  return value
end

-- Rust-driven delivery (client packets, deferred messages).
function __flux_context_message(request_json)
  local ok, value = pcall(function()
    local request = __sb_json_decode(request_json)
    local ctx = contexts[request.id]
    local handler = ctx and ctx.handlers[request.message]
    if type(handler) ~= 'function' then return {handled = false} end
    local args = request.arguments or {}
    local called, reply = pcall(handler, request.message, request.isLocal == true, table.unpack(args, 1, request.n or #args))
    if not called then return {handled = false, error = tostring(reply)} end
    return {handled = true, value = reply}
  end)
  return result(ok, value)
end
"#;

impl WorldGameplayLuaRuntime {
    /// Lend the World's scripted Objects for nested `world.callScriptedEntity`
    /// calls until the guard drops.
    pub fn lend_objects<'a>(&self, lender: &'a mut dyn ObjectFrameLender) -> Result<ObjectLendGuard<'a>> {
        ObjectLendGuard::install(&self.host, lender)
    }
}
