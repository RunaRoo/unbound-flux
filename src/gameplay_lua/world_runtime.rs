use crate::{
    entity::{
        model::{EntityTransform, ServerEntity},
        movement::{ActorMovementProfile, MovementRuntimeState},
        status::{
            EphemeralStatusEffect, PersistentStatusEffect, StatusControllerState,
            StatusEffectDatabase,
        },
    },
    game::Vec2,
    gameplay_lua::{
        ownership::callback_owner,
        types::{CallbackOwner, GameplayLuaLane, GameplayWorldSnapshot, HeldMovementControls},
    },
    root::RustRoot,
    scripting::backend::LuaBackend,
    starbound_lua::{
        convert, dialect::LuaApiContract, gameplay::types::ScriptContextKind, luars::install_gameplay_base,
    },
};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Map as JsonMap, Value as JsonValue, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

#[cfg(feature = "rustlua")]
use luars::{Lua, LuaApi, SafeOption, Stdlib};

const WORLD_TIMESTEP: f32 = 1.0 / 60.0;

mod messaging;
mod pending_spawn;
mod object;
mod projectile;
mod vehicle;
pub use projectile::{ProjectileScriptCall, ProjectileScriptOutcome};
mod world_objects;
mod world_server;
pub use world_objects::ScriptTileEffect;
pub use object::{ObjectFrameState, ObjectScriptOutcome, ObjectScriptSpec, ObjectWireNode};
pub use messaging::{LentObject, ObjectFrameLender, ObjectLendGuard, DeferredEntityMessage, ServerEntityMap, NOT_HANDLED, UNKNOWN_ENTITY};
use messaging::{ArenaGuard, ArenaSlot, MessagingState};

#[derive(Clone)]
pub struct WorldGameplayLuaFactory {
    root: Arc<RustRoot>,
    contract: LuaApiContract,
    backend: LuaBackend,
}

impl WorldGameplayLuaFactory {
    pub fn new(root: Arc<RustRoot>, contract: LuaApiContract, backend: LuaBackend) -> Self {
        Self {
            root,
            contract,
            backend,
        }
    }

    pub fn create_for_world(&self, world_id: &str) -> Result<WorldGameplayLuaRuntime> {
        if self.backend != LuaBackend::RustLua {
            bail!(
                "Rust-native entity Lua requires the rustlua backend; World '{}' selected '{}'",
                world_id,
                self.backend.name()
            );
        }
        WorldGameplayLuaRuntime::new(self.root.clone(), self.contract, world_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ContextKey {
    Entity(i32),
    Object(i32),
    Projectile(i32),
    StatusPrimary(i32),
    StatusEffect(i32, String),
    /// Server ActiveItem in an NPC hand: (owner, hand, item generation).
    ActiveItem(i32, u8, u64),
}

#[derive(Debug, Clone)]
struct ContextState {
    id: u64,
    lane: GameplayLuaLane,
    context: ScriptContextKind,
    entity_id: i32,
    update_delta: u32,
    last_update_step: Option<u64>,
    /// Steps the next update comes early (`HostState::note_update`).
    early: u64,
    controls: HeldMovementControls,
    failed: bool,
    initialized: bool,
    effect_name: Option<String>,
    /// ActiveItem generation: stale hand contexts must never receive calls
    /// after ToolUser equips a different item in the same hand.
    item_generation: Option<u64>,
    native_behavior: bool,
    base_movement: Option<ActorMovementProfile>,
    /// ActorMovementController path state + the Lua component's result slot.
    path: PathState,
    /// Message names with a `message.setHandler` handler.
    handlers: BTreeSet<String>,
}

#[derive(Debug, Clone, Default)]
struct PathState {
    /// ActorMovementController::m_pathController.
    controller: Option<crate::entity::pathing::PathController>,
    /// ActorMovementController::m_pathMoveResult.
    amc_result: Option<(Vec2<f32>, bool)>,
    /// LuaActorMovementComponent::m_pathMoveResult.
    lua_result: Option<(Vec2<f32>, bool)>,
    /// Parsed movement inputs, keyed by the parameter JSON allocation.
    inputs: Option<(usize, Arc<crate::entity::pathing::MovementInputs>)>,
    /// `world.platformerPathStart` searches (Vanilla PathFinder userdata)
    /// still referenced by this context, oldest first, by Lua handle.
    finders: std::collections::VecDeque<(u64, Box<crate::entity::pathing::PathFinder>)>,
    next_finder: u64,
}

/// Searches one context keeps alive. Vanilla's userdata lives as long as
/// the script holds it; scripts hold one at a time (scripts/pathing.lua), so
/// the oldest is dropped past this bound.
const MAX_CONTEXT_PATH_FINDERS: usize = 8;

impl ContextState {
    fn due(&self, step: u64) -> bool {
        if self.failed || self.update_delta == 0 {
            return false;
        }
        self.last_update_step
            .map(|last| step.saturating_sub(last) + self.early >= u64::from(self.update_delta))
            .unwrap_or(true)
    }
}

#[derive(Debug, Clone)]
struct ExecutionFrame {
    admin_protected: bool,
    /// `stagehand.die` (Stagehand::m_dead).
    stagehand_dead: bool,
    creature: Option<Box<crate::entity::creature::CreatureState>>,
    entity_id: i32,
    entity_type: String,
    archetype: String,
    seed: u64,
    transform: EntityTransform,
    movement: ActorMovementProfile,
    movement_runtime: MovementRuntimeState,
    status: StatusControllerState,
    persistent: bool,
    keep_alive: bool,
    unique_id: Option<String>,
    last_liquid_percentage: f32,
    config: Arc<JsonValue>,
    parameters: Arc<JsonValue>,
    world: Arc<GameplayWorldSnapshot>,
    /// Master Object state; `Some` only for Object script frames.
    object: Option<Box<object::ObjectFrameState>>,
    /// Master Projectile state; `Some` only for Projectile script frames.
    projectile: Option<Box<projectile::ProjectileFrameState>>,
    /// Master Vehicle state; `Some` only for Vehicle script frames.
    vehicle: Option<Box<crate::entity::vehicle::VehicleState>>,
}

impl ExecutionFrame {
    fn live_state(&self) -> crate::gameplay_lua::types::LiveState<'_> {
        crate::gameplay_lua::types::LiveState { transform: &self.transform, status: &self.status, creature: self.creature.as_deref() }
    }

    fn from_entity(
        entity: &ServerEntity,
        config: Arc<JsonValue>,
        parameters: Arc<JsonValue>,
        world: Arc<GameplayWorldSnapshot>,
    ) -> Self {
        Self {
            stagehand_dead: false,
            admin_protected: entity.class==crate::entity::ServerEntityClass::Player && entity.vitals.invulnerable && !entity.death_event_emitted,
            creature: entity.creature.clone(),
            vehicle: entity.vehicle.clone(),
            entity_id: entity.handle.id.0,
            entity_type: entity.entity_type().name().to_owned(),
            archetype: entity.archetype.to_string(),
            seed: entity.seed,
            transform: entity.transform,
            movement: entity.movement.clone(),
            movement_runtime: entity.movement_runtime.clone(),
            status: entity.status.clone(),
            persistent: entity.persistent,
            keep_alive: entity.keep_alive,
            unique_id: entity.unique_id.clone(),
            last_liquid_percentage: entity.last_liquid_percentage,
            config,
            parameters,
            world,
            object: None,
            projectile: None,
        }
    }

    /// Hot-path variant of `from_entity`: moves the heavy owned state
    /// (creature, status controller, unique id) out of the entity instead of
    /// deep-cloning it every script update. The caller must `commit` the frame
    /// back on every path (success or script error) so the entity is never
    /// left with the placeholder state.
    fn take_from_entity(
        entity: &mut ServerEntity,
        config: Arc<JsonValue>,
        parameters: Arc<JsonValue>,
        world: Arc<GameplayWorldSnapshot>,
    ) -> Self {
        Self {
            stagehand_dead: false,
            admin_protected: entity.class==crate::entity::ServerEntityClass::Player && entity.vitals.invulnerable && !entity.death_event_emitted,
            creature: entity.creature.take(),
            vehicle: entity.vehicle.take(),
            entity_id: entity.handle.id.0,
            entity_type: entity.entity_type().name().to_owned(),
            archetype: entity.archetype.to_string(),
            seed: entity.seed,
            transform: entity.transform,
            movement: entity.movement.clone(),
            movement_runtime: std::mem::take(&mut entity.movement_runtime),
            status: std::mem::take(&mut entity.status),
            persistent: entity.persistent,
            keep_alive: entity.keep_alive,
            unique_id: entity.unique_id.take(),
            last_liquid_percentage: entity.last_liquid_percentage,
            config,
            parameters,
            world,
            object: None,
            projectile: None,
        }
    }

    fn commit(self, entity: &mut ServerEntity) {
        entity.creature = self.creature;
        if self.vehicle.is_some() { entity.vehicle = self.vehicle; }
        entity.transform = self.transform;
        entity.movement = self.movement;
        entity.movement_runtime = self.movement_runtime;
        entity.status = self.status;
        entity.persistent = self.persistent;
        entity.keep_alive = self.keep_alive;
        entity.unique_id = self.unique_id;
        if self.stagehand_dead {
            if let Some(stagehand) = entity.stagehand.as_mut() { stagehand.dead = true; }
        }
    }
}

#[derive(Default)]
struct HostState {
    contexts: BTreeMap<u64, ContextState>,
    current: Option<ExecutionFrame>,
    current_context: Option<u64>,
    status_effects: Arc<StatusEffectDatabase>,
    /// Material/mod names for `world.material` / `world.mod`.
    root: Option<Arc<RustRoot>>,
    /// Live tile view lent for the current synchronous script call.
    tiles: TileViewSlot,
    /// `world.setProperty` writes not yet committed to the World kernel.
    /// Later reads in the same tick see them (Vanilla applies immediately).
    property_writes: BTreeMap<String, JsonValue>,
    /// `world.loadRegion` signals (WorldServer::signalRegion), applied by
    /// the World owner.
    region_signals: Vec<[i32; 4]>,
    /// Entities created by scripts this tick, with ids already returned.
    pending_spawns: Vec<crate::gameplay_lua::ScriptedSpawn>,
    prepared_spawns: BTreeMap<crate::game::EntityId, ServerEntity>,
    next_context_id: u64,
    /// The latest step with first updates of creature scripts, and how many.
    first_updates: (u64, u64),
    contract: Option<LuaApiContract>,
    /// Server entity map lent for the current script call (messaging).
    arena: ArenaSlot,
    /// Scripted Objects lent for nested `world.callScriptedEntity` calls.
    object_lender: messaging::ObjectLenderSlot,
    messaging: MessagingState,
    /// Object / Container services for `world.*` object callbacks.
    world_objects: world_objects::WorldObjectServices,
}

/// Raw pointer to the tile view lent by `TileViewGuard`.
#[derive(Default)]
struct TileViewSlot(Option<*mut (dyn crate::gameplay_lua::GameplayTileView + 'static)>);

// SAFETY: the pointer is installed by `TileViewGuard` only for the duration
// of one synchronous Lua call on the World owner thread and is removed before
// the lent borrow ends. It is never dereferenced from another thread.
unsafe impl Send for TileViewSlot {}

/// Lends a tile view to gameplay Lua host callbacks and withdraws it on drop
/// (including unwinding), so callbacks can never observe a dangling view.
struct TileViewGuard {
    host: Arc<Mutex<HostState>>,
    installed: bool,
}

impl TileViewGuard {
    fn install(
        host: &Arc<Mutex<HostState>>,
        view: Option<&mut dyn crate::gameplay_lua::GameplayTileView>,
    ) -> Result<Self> {
        let Some(view) = view else {
            return Ok(Self { host: host.clone(), installed: false });
        };
        let pointer: *mut (dyn crate::gameplay_lua::GameplayTileView + '_) = view;
        // SAFETY: only the trait-object lifetime bound is erased; layout is
        // identical. The guard clears the pointer before the borrow ends.
        let pointer: *mut (dyn crate::gameplay_lua::GameplayTileView + 'static) =
            unsafe { std::mem::transmute(pointer) };
        host.lock()
            .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?
            .tiles = TileViewSlot(Some(pointer));
        Ok(Self { host: host.clone(), installed: true })
    }
}

impl Drop for TileViewGuard {
    fn drop(&mut self) {
        if !self.installed { return; }
        match self.host.lock() {
            Ok(mut host) => host.tiles = TileViewSlot(None),
            Err(poisoned) => poisoned.into_inner().tiles = TileViewSlot(None),
        }
    }
}

impl HostState {
    /// A creature's script has run its `update`. Vanilla starts every counter
    /// at zero, so all the creatures of an area that loads would go on
    /// updating within the same step. The first few that start together do;
    /// the others have their second update some steps early, which spreads
    /// them over the period.
    fn note_update(&mut self, id: u64, step: u64) -> Result<()> {
        const TOGETHER: u64 = 8;
        let first = self.context(id)?.last_update_step.is_none();
        let mut early = 0;
        if first {
            if self.first_updates.0 != step { self.first_updates = (step, 0); }
            early = self.first_updates.1 / TOGETHER;
            self.first_updates.1 += 1;
        }
        let context = self.context_mut(id)?;
        context.early = early % u64::from(context.update_delta.max(1));
        context.last_update_step = Some(step);
        Ok(())
    }

    fn context(&self, id: u64) -> Result<&ContextState> {
        self.contexts
            .get(&id)
            .with_context(|| format!("unknown gameplay Lua context {id}"))
    }

    fn context_mut(&mut self, id: u64) -> Result<&mut ContextState> {
        self.contexts
            .get_mut(&id)
            .with_context(|| format!("unknown gameplay Lua context {id}"))
    }

    fn frame(&self, id: u64) -> Result<&ExecutionFrame> {
        if self.current_context != Some(id) {
            bail!(
                "gameplay Lua context {id} attempted to access entity state outside its execution window"
            );
        }
        self.current
            .as_ref()
            .context("gameplay Lua execution frame is unavailable")
    }

    fn frame_mut(&mut self, id: u64) -> Result<&mut ExecutionFrame> {
        if self.current_context != Some(id) {
            bail!(
                "gameplay Lua context {id} attempted to mutate entity state outside its execution window"
            );
        }
        self.current
            .as_mut()
            .context("gameplay Lua execution frame is unavailable")
    }
}

#[cfg(feature = "rustlua")]
struct SharedLane {
    lua: Lua,
}

#[cfg(feature = "rustlua")]
impl SharedLane {
    fn new(root: &RustRoot, host: Arc<Mutex<HostState>>) -> Result<Self> {
        let mut lua = Lua::new(SafeOption::default());
        lua.open_stdlib(Stdlib::All).map_err(|error| {
            anyhow::anyhow!("open shared gameplay RustLua standard libraries: {error:?}")
        })?;
        let api = crate::starbound_lua::base::StarboundLuaApi::from_rust_root(root);
        install_gameplay_base(&mut lua, api.root_host())?;

        Self::from_installed_lua(lua, host)
    }

    fn from_installed_lua(mut lua: Lua, host: Arc<Mutex<HostState>>) -> Result<Self> {
        let callback_host = host;
        let callback_host_direct = callback_host.clone();
        lua.register_function(
            "__flux_gameplay_call",
            move |context_id: u64, qualified: String, args_json: String| {
                let result = (|| -> Result<JsonValue> {
                    let args: JsonValue = serde_json::from_str(&args_json)
                        .context("decode gameplay Lua arguments")?;
                    let args = args
                        .as_array()
                        .cloned()
                        .context("gameplay Lua argument envelope must be an array")?;
                    let mut host = callback_host
                        .lock()
                        .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
                    crate::starbound_lua::guard::callback(&qualified, || dispatch(&mut host, context_id, &qualified, &args))
                })();
                Ok::<String, luars::LuaError>(envelope(result))
            },
        )
        .map_err(|error| anyhow::anyhow!("register shared gameplay Lua callback: {error:?}"))?;

        // Direct path: Lua values are converted straight to/from Starbound
        // JSON trees (Vanilla container rules) with no text encoding, and host
        // errors are raised as Lua errors instead of an envelope string.
        let direct_host = callback_host_direct;
        lua.global_state_mut()
            .register_function("__flux_gameplay_call_v", move |state: &mut luars::LuaState| {
                use crate::starbound_lua::luars_bridge::{arguments_to_json, json_to_lua, ContainerKeys};
                let context_id = state.get_arg(1)
                    .and_then(|value| value.as_integer())
                    .ok_or_else(|| state.error("gameplay Lua call: missing context id".to_owned()))? as u64;
                let qualified = state.get_arg(2)
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .ok_or_else(|| state.error("gameplay Lua call: missing callback name".to_owned()))?;
                let keys = ContainerKeys::new(state)?;
                let arguments = arguments_to_json(state, 3, &keys)
                    .map_err(|error| state.error(format!("{qualified}: {error}")))?;
                let result = match direct_host.lock() {
                    Ok(mut host) => crate::starbound_lua::guard::callback(&qualified, || dispatch(&mut host, context_id, &qualified, &arguments)),
                    Err(_) => Err(anyhow::anyhow!("gameplay Lua host lock poisoned")),
                };
                match result {
                    Ok(value) => {
                        let value = json_to_lua(state, &value, &keys)?;
                        state.push_value(value)?;
                        Ok(1)
                    }
                    Err(error) => Err(state.error(format!("{error:#}"))),
                }
            })
            .map_err(|error| anyhow::anyhow!("register direct gameplay Lua callback: {error:?}"))?;

        lua.global_state_mut()
            .register_function("__flux_instantiate_chunk", |state: &mut luars::LuaState| {
                let (chunk, env) = (state.get_arg(1).unwrap_or_default(), state.get_arg(2).unwrap_or_default());
                let instance = state.instantiate_chunk(chunk, env)?
                    .ok_or_else(|| state.error("chunk instance: Lua function expected".to_owned()))?;
                state.push_value(instance)?;
                Ok(1)
            })
            .map_err(|error| anyhow::anyhow!("register gameplay Lua chunk instances: {error:?}"))?;

        let prelude = SHARED_CONTEXT_PRELUDE.replacen(
            "local function install_callback_namespace",
            &format!("{}\nlocal function install_callback_namespace", messaging::MESSAGING_PRELUDE),
            1,
        );
        lua.load(prelude.as_str()).exec().map_err(|error| {
            anyhow::anyhow!("install shared gameplay Lua context prelude: {error:?}")
        })?;
        Ok(Self { lua })
    }

    fn create_context(&mut self, request: &JsonValue) -> Result<()> {
        let request = serde_json::to_string(request)?;
        let response: String = self
            .lua
            .call_global1("__flux_context_create", request)
            .map_err(|error| {
                anyhow::anyhow!(
                    "create shared gameplay Lua context: {}",
                    self.lua.get_error_message(error)
                )
            })?;
        decode_lua_response(&response, "create context")?;
        Ok(())
    }

    fn update_context(&mut self, id: u64, dt: f32) -> Result<()> {
        // Per-tick hot path: plain arguments, nil on success or an error string.
        let failure: Option<String> = self
            .lua
            .call_global1("__flux_context_update_v", (id, dt))
            .map_err(|error| {
                anyhow::anyhow!(
                    "update shared gameplay Lua context {id}: {}",
                    self.lua.get_error_message(error)
                )
            })?;
        match failure {
            None => Ok(()),
            Some(error) => bail!("gameplay Lua update context failed: {error}"),
        }
    }

    /// ActiveItem `update(dt, fireMode, shifting, moves)`.
    fn update_context_args(&mut self, id: u64, dt: f32, fire_mode: &str, shifting: bool) -> Result<()> {
        let failure: Option<String> = self
            .lua
            .call_global1("__flux_context_update_args", (id, dt, fire_mode.to_owned(), shifting))
            .map_err(|error| anyhow::anyhow!("update ActiveItem Lua context {id}: {}", self.lua.get_error_message(error)))?;
        match failure {
            None => Ok(()),
            Some(error) => bail!("{error}"),
        }
    }

    fn call_context(&mut self, id: u64, function: &str, arguments: &JsonValue) -> Result<Option<JsonValue>> {
        Ok(self.call_context_checked(id, function, arguments)?.flatten())
    }

    /// `None`: the function is absent; `Some(None)`: it returned nil.
    fn call_context_checked(&mut self, id: u64, function: &str, arguments: &JsonValue) -> Result<Option<Option<JsonValue>>> {
        let request = serde_json::to_string(&json!({"id": id, "function": function, "arguments": arguments}))?;
        let response: String = self.lua.call_global1("__flux_context_call", request)
            .map_err(|error| anyhow::anyhow!("gameplay Lua call: {}", self.lua.get_error_message(error)))?;
        let value = decode_lua_response_value(&response, function)?;
        if value.get("absent").and_then(JsonValue::as_bool) == Some(true) { return Ok(None); }
        Ok(Some(value.get("value").cloned()))
    }

    fn expire_context(&mut self, id: u64) -> Result<()> {
        let response: String =
            self.lua
                .call_global1("__flux_context_expire", id)
                .map_err(|error| {
                    anyhow::anyhow!(
                        "expire status context: {}",
                        self.lua.get_error_message(error)
                    )
                })?;
        decode_lua_response(&response, "expire context")?;
        Ok(())
    }

    fn destroy_context(&mut self, id: u64) -> Result<Option<JsonValue>> {
        let response: String = self
            .lua
            .call_global1("__flux_context_destroy", id)
            .map_err(|error| {
                anyhow::anyhow!(
                    "destroy shared gameplay Lua context {id}: {}",
                    self.lua.get_error_message(error)
                )
            })?;
        decode_lua_response(&response, "destroy context")
    }

    fn context_storage(&mut self, id: u64) -> Result<Option<JsonValue>> {
        let response: String = self.lua.call_global1("__flux_context_storage", id)
            .map_err(|error| anyhow::anyhow!("read gameplay Lua storage: {}", self.lua.get_error_message(error)))?;
        decode_lua_response(&response, "storage")
    }

}

pub struct WorldGameplayLuaRuntime {
    root: Arc<RustRoot>,
    contract: LuaApiContract,
    world_id: String,
    host: Arc<Mutex<HostState>>,
    contexts: BTreeMap<ContextKey, u64>,
    next_context_id: u64,
    #[cfg(feature = "rustlua")]
    entity_lane: SharedLane,
    #[cfg(feature = "rustlua")]
    status_lane: SharedLane,
}

impl WorldGameplayLuaRuntime {
    fn new(root: Arc<RustRoot>, contract: LuaApiContract, world_id: &str) -> Result<Self> {
        let host = Arc::new(Mutex::new(HostState {
            contract: Some(contract),
            status_effects: root.entities().status_effects_arc(),
            root: Some(root.clone()),
            ..HostState::default()
        }));
        #[cfg(feature = "rustlua")]
        {
            let entity_lane = SharedLane::new(root.as_ref(), host.clone())?;
            let status_lane = SharedLane::new(root.as_ref(), host.clone())?;
            Ok(Self {
                root,
                contract,
                world_id: world_id.to_owned(),
                host,
                contexts: BTreeMap::new(),
                next_context_id: 1,
                entity_lane,
                status_lane,
            })
        }
        #[cfg(not(feature = "rustlua"))]
        {
            let _ = (root, contract, world_id, host);
            bail!("shared Rust gameplay Lua requires Cargo feature 'rustlua'")
        }
    }

    /// Execute the asset-defined primary damage function on Rust-owned status.
    /// Frame mutations commit only after both Lua and notification validation succeed.
    pub fn apply_damage(&mut self, entity: &mut ServerEntity, world: Arc<GameplayWorldSnapshot>,
        request: &crate::network::protocol::DamageRequest) -> Result<Vec<crate::network::protocol::DamageNotification>> {
        request.validate()?;
        if entity.class==crate::entity::ServerEntityClass::Player && entity.vitals.invulnerable {return Ok(Vec::new());}
        // Player::applyDamage stops once dead; Monster/Npc::applyDamage have no
        // health guard: hits on a creature at 0 health still run the primary
        // script, which reports them as "kill" (bosses stay through a death scene).
        if entity.class == crate::entity::ServerEntityClass::Player && entity.status.stats.resource("health") <= 0.0 {
            return Ok(Vec::new());
        }
        let config = Arc::new(json!({}));
        let sources = entity.status.primary_script_sources.clone();
        if sources.is_empty() { bail!("CPS-0205: Player has no asset-defined primary damage script"); }
        let key = ContextKey::StatusPrimary(entity.handle.id.0);
        let initial = (!self.contexts.contains_key(&key)).then(||
            ExecutionFrame::from_entity(entity, config.clone(), config.clone(), world.clone()));
        let (id, initialized) = self.ensure_context(key, GameplayLuaLane::Status, ScriptContextKind::Status,
            entity.handle.id.0, &sources, config.clone(), entity.status.primary_script_delta, None, initial)?;
        if let Some(frame) = initialized { frame.commit(entity); }
        {
            let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay host poisoned"))?;
            host.current_context = Some(id);
            host.current = Some(ExecutionFrame::from_entity(entity, config.clone(), config, world));
        }
        let result = self.status_lane_mut().call_context(id, "applyDamageRequest", &json!([request.to_gameplay_json()]));
        let frame = {
            let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay host poisoned"))?;
            host.unwind_nested();
            host.current_context = None;
            host.current.take()
        };
        // LuaBaseComponent::invoke logs a script error and returns nothing;
        // List<DamageNotification> reads an empty Lua table ({}) as empty.
        let values = match result {
            Ok(values) => values.unwrap_or_else(|| json!([])),
            Err(error) => {
                tracing::warn!(entity_id = entity.handle.id.0, error = %format!("{error:#}"), "primary damage script failed");
                json!([])
            }
        };
        let mut notifications = Vec::new();
        let list: &[JsonValue] = match &values {
            JsonValue::Array(items) => items,
            JsonValue::Object(map) if map.is_empty() => &[],
            JsonValue::Null => &[],
            other => {
                tracing::warn!(entity_id = entity.handle.id.0, value = %other, "primary damage script returned non-list notifications");
                &[]
            }
        };
        for value in list {
            let n = match crate::network::protocol::DamageNotification::from_gameplay_json(value) {
                Ok(n) => n,
                Err(error) => {
                    tracing::warn!(entity_id = entity.handle.id.0, error = %format!("{error:#}"), "invalid damage notification from primary damage script");
                    continue;
                }
            };
            if n.target_entity_id != entity.handle.id.0 || n.source_entity_id != request.source_entity_id {
                tracing::warn!(entity_id = entity.handle.id.0, "damage script notification has mismatched entity ids");
                continue;
            }
            notifications.push(n);
        }
        if let Some(frame) = frame { frame.commit(entity); }
        for notification in &notifications { entity.status.damage_taken.add(notification.to_gameplay_json()); }
        let health = entity.status.stats.resource("health");
        entity.vitals.health = health;
        // Player death is latched here for the client combat mirror. Monsters
        // must reach Monster::shouldDie -> knockout -> shouldDestroy first;
        // their runtime sets this flag only when it emits the Died event.
        if entity.class == crate::entity::ServerEntityClass::Player && health <= 0.0 {
            entity.death_event_emitted = true;
        }
        Ok(notifications)
    }

    /// Vanilla `LuaComponent::invoke` on an entity's main script context
    /// (Monster `damage`, `shouldDie`, `die`). Returns None when the entity has
    /// no initialized, healthy context or the function is absent. A Lua error
    /// puts the context into the error state, as in Vanilla.
    ///
    /// `tiles` is the live World: Vanilla scripts reach every world callback
    /// from these hooks too (e.g. a `die` that spawns monsters whose `init`
    /// queries `world.rectTileCollision`, P1-13).
    pub fn invoke_entity(
        &mut self,
        entity: &mut ServerEntity,
        world: Arc<GameplayWorldSnapshot>,
        function: &str,
        arguments: JsonValue,
        tiles: Option<&mut dyn crate::gameplay_lua::GameplayTileView>,
    ) -> Result<Option<JsonValue>> {
        Ok(self.invoke_entity_checked(entity, world, function, arguments, tiles)?
            .flatten().filter(|value| !value.is_null()))
    }

    /// `LuaBaseComponent::invoke`: `None` when the function is absent, the
    /// script is not running or it errored; `Some(None)` when it returned nil.
    pub fn invoke_entity_checked(
        &mut self,
        entity: &mut ServerEntity,
        world: Arc<GameplayWorldSnapshot>,
        function: &str,
        arguments: JsonValue,
        tiles: Option<&mut dyn crate::gameplay_lua::GameplayTileView>,
    ) -> Result<Option<Option<JsonValue>>> {
        let _tile_view = TileViewGuard::install(&self.host, tiles)?;
        let Some(spec) = entity.script.clone().filter(|spec| spec.scripted()) else { return Ok(None); };
        let Some(&context_id) = self.contexts.get(&ContextKey::Entity(entity.handle.id.0)) else { return Ok(None); };
        {
            let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            if host.context(context_id)?.failed { return Ok(None); }
            host.current_context = Some(context_id);
            host.current = Some(ExecutionFrame::take_from_entity(
                entity, spec.config.clone(), spec.parameters.clone(), world));
        }
        let result = self.entity_lane_mut().call_context_checked(context_id, function, &arguments);
        let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
        host.unwind_nested();
        let frame = host.current.take();
        host.current_context = None;
        if let Some(frame) = frame { frame.commit(entity); }
        match result {
            Ok(value) => Ok(value.map(|value| value.filter(|value| !value.is_null()))),
            Err(error) => {
                host.context_mut(context_id)?.failed = true;
                entity.script_failed = true;
                crate::starbound_lua::gameplay::report::record_gameplay_error(
                    &format!("{}:{function}:{}", self.world_id, entity.archetype),
                    spec.scripts.first().map(String::as_str).unwrap_or("<unknown>"), &error.to_string());
                tracing::error!(world = %self.world_id, entity_id = entity.handle.id.0, %function, %error,
                    "Rust gameplay Lua invoke failed; entity script enters the error state");
                Ok(None)
            }
        }
    }

    /// Drain entity creations requested by scripts for the World owner.
    pub fn take_scripted_spawns(&mut self) -> Vec<crate::gameplay_lua::ScriptedSpawn> {
        match self.host.lock() {
            Ok(mut host) => {
                let spawns = std::mem::take(&mut host.pending_spawns);
                spawns.into_iter().map(|spawn| {
                    let (id, stagehand) = match &spawn {
                        crate::gameplay_lua::ScriptedSpawn::Monster { id, .. } => (*id, false),
                        // A prepared NPC is published like a prepared Monster (a creature).
                        crate::gameplay_lua::ScriptedSpawn::Npc { id, .. } => (*id, false),
                        crate::gameplay_lua::ScriptedSpawn::Stagehand { id, .. } => (*id, true),
                        _ => return spawn,
                    };
                    if let Some(entity) = host.prepared_spawns.remove(&id) {
                        if let Some(context) = host.messaging.entity_contexts.get(&id.0).into_iter().flatten()
                            .find(|context| host.contexts.get(context).is_some_and(|state| state.lane == GameplayLuaLane::Entity)) {
                            self.contexts.insert(ContextKey::Entity(id.0), *context);
                        }
                        let entity = Box::new(entity);
                        return if stagehand {
                            crate::gameplay_lua::ScriptedSpawn::PreparedStagehand { entity }
                        } else {
                            crate::gameplay_lua::ScriptedSpawn::PreparedMonster { entity }
                        };
                    }
                    spawn
                }).collect()
            }
            Err(_) => Vec::new(),
        }
    }

    /// Drain `world.setProperty` writes for the World owner to commit.
    pub fn take_region_signals(&mut self) -> Vec<[i32; 4]> {
        match self.host.lock() {
            Ok(mut host) => std::mem::take(&mut host.region_signals),
            Err(_) => Vec::new(),
        }
    }

    pub fn take_property_writes(&mut self) -> Vec<(String, JsonValue)> {
        match self.host.lock() {
            Ok(mut host) => std::mem::take(&mut host.property_writes).into_iter().collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn context_count(&self) -> usize {
        self.contexts.len()
    }

    pub fn tick_entity(
        &mut self,
        entity: &mut ServerEntity,
        world: Arc<GameplayWorldSnapshot>,
        step: u64,
        dt: f32,
        tiles: Option<&mut dyn crate::gameplay_lua::GameplayTileView>,
        arena: Option<&mut messaging::ServerEntityMap>,
    ) -> Result<()> {
        if entity.script_failed {
            return Ok(());
        }
        let _tile_view = TileViewGuard::install(&self.host, tiles)?;
        // Other server entities, for synchronous entity messages. `entity`
        // itself must already be detached from this map.
        let _arena = ArenaGuard::install(&self.host, arena)?;
        let Some((context_id, spec)) = self.ensure_entity_initialized(entity, world.clone())? else {
            return Ok(());
        };
        self.update_entity_context(entity, world, step, dt, context_id, spec)
    }

    /// Whether the entity's script context exists (its `init` has run).
    pub fn entity_initialized(&self, entity_id: i32) -> bool {
        self.contexts.contains_key(&ContextKey::Entity(entity_id))
    }

    /// `Entity::init` only: Vanilla `WorldServer::addEntity` runs a script's
    /// `init` as soon as the entity is added, even where nothing is
    /// simulated (a dungeon NPC's `npc.setUniqueId` in bmain `init`, so
    /// `findUniqueEntity` finds it from anywhere). `update` waits for the
    /// entity to be active.
    pub fn init_entity(
        &mut self,
        entity: &mut ServerEntity,
        world: Arc<GameplayWorldSnapshot>,
        tiles: Option<&mut dyn crate::gameplay_lua::GameplayTileView>,
        arena: Option<&mut messaging::ServerEntityMap>,
    ) -> Result<()> {
        if entity.script_failed {
            return Ok(());
        }
        let _tile_view = TileViewGuard::install(&self.host, tiles)?;
        let _arena = ArenaGuard::install(&self.host, arena)?;
        self.ensure_entity_initialized(entity, world)?;
        Ok(())
    }

    fn ensure_entity_initialized(
        &mut self,
        entity: &mut ServerEntity,
        world: Arc<GameplayWorldSnapshot>,
    ) -> Result<Option<(u64, crate::gameplay_lua::EntityScriptSpec)>> {
        let Some(spec) = entity.script.clone().filter(|spec| spec.scripted()) else {
            return Ok(None);
        };
        let key = ContextKey::Entity(entity.handle.id.0);
        let initial_frame = (!self.contexts.contains_key(&key)).then(|| {
            ExecutionFrame::from_entity(
                entity,
                spec.config.clone(),
                spec.parameters.clone(),
                world.clone(),
            )
        });
        let (context_id, initialized_frame) = match self.ensure_context_with_storage(
            key,
            GameplayLuaLane::Entity,
            spec.context,
            entity.handle.id.0,
            spec.scripts.as_ref(),
            spec.config.clone(),
            spec.initial_update_delta,
            None,
            initial_frame,
            entity.script_storage.clone(),
        ) {
            Ok(created) => created,
            Err(error) => {
                entity.script_failed = true;
                crate::starbound_lua::gameplay::report::record_gameplay_error(
                    &format!("{}:init:{}", self.world_id, entity.archetype),
                    spec.scripts.first().map(String::as_str).unwrap_or("<unknown>"), &error.to_string());
                tracing::error!(
                    world = %self.world_id,
                    entity_id = entity.handle.id.0,
                    archetype = %entity.archetype,
                    %error,
                    "Rust gameplay Lua entity init failed; entity marked for Vanilla-style script-error death"
                );
                return Ok(None);
            }
        };
        if let Some(frame) = initialized_frame {
            frame.commit(entity);
        }
        Ok(Some((context_id, spec)))
    }

    fn update_entity_context(
        &mut self,
        entity: &mut ServerEntity,
        world: Arc<GameplayWorldSnapshot>,
        step: u64,
        dt: f32,
        context_id: u64,
        spec: crate::gameplay_lua::EntityScriptSpec,
    ) -> Result<()> {
        let (due, script_dt, clear_controls) = {
            let host = self
                .host
                .lock()
                .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            let context = host.context(context_id)?;
            (
                context.due(step),
                context.update_delta as f32 * WORLD_TIMESTEP,
                context.controls.auto_clear,
            )
        };

        if due {
            // Monster::update: `if (m_scriptComponent.updateReady()) m_physicsForces.set({});`
            if let Some(creature) = entity.creature.as_mut() {
                creature.physics_forces.clear();
                creature.physics_force_regions.clear();
            }
            {
                let mut host = self
                    .host
                    .lock()
                    .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
                if clear_controls {
                    host.context_mut(context_id)?.controls.clear();
                }
                host.current_context = Some(context_id);
                host.current = Some(ExecutionFrame::take_from_entity(
                    entity,
                    spec.config.clone(),
                    spec.parameters.clone(),
                    world.clone(),
                ));
            }
            let update = self.entity_lane_mut().update_context(context_id, script_dt);
            let mut host = self
                .host
                .lock()
                .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            host.unwind_nested();
            let frame = host.current.take();
            host.current_context = None;
            if host.take_entity_failure(entity.handle.id.0) {
                // A message handler of this entity raised (Vanilla setError).
                entity.script_failed = true;
            }
            match update {
                Ok(()) => {
                    host.note_update(context_id, step)?;
                    if let Some(frame) = frame {
                        frame.commit(entity);
                    }
                }
                Err(error) => {
                    // Return the moved state; like Vanilla, mutations made by
                    // callbacks before the error remain applied.
                    if let Some(frame) = frame {
                        frame.commit(entity);
                    }
                    host.context_mut(context_id)?.failed = true;
                    entity.script_failed = true;
                    crate::starbound_lua::gameplay::report::record_gameplay_error(
                        &format!("{}:update:{}", self.world_id, entity.archetype),
                        spec.scripts.first().map(String::as_str).unwrap_or("<unknown>"), &error.to_string());
                    tracing::error!(
                        world = %self.world_id,
                        entity_id = entity.handle.id.0,
                        archetype = %entity.archetype,
                        %error,
                        "Rust gameplay Lua entity update failed; entity marked for Vanilla-style script-error death"
                    );
                }
            }
        }

        if !entity.script_failed {
            self.apply_held_controls(entity, context_id, dt, &world)?;
        }
        Ok(())
    }

    /// Environment phase of `StatusController::tickMaster`: persistent
    /// "entities" and "environment" categories, ephemeral weather effects.
    /// Unknown unique effects are skipped with a warning (Vanilla throws).
    fn apply_status_environment(
        &self,
        entity: &mut ServerEntity,
        sample: &crate::entity::environment::StatusEnvironmentSample,
    ) -> Result<()> {
        use crate::entity::status::PersistentStatusEffect;
        let database = self.root.entities().status_effects_arc();
        let known = |effects: &[PersistentStatusEffect]| -> Vec<PersistentStatusEffect> {
            effects.iter().filter(|effect| match effect {
                PersistentStatusEffect::Unique(name) => {
                    let ok = database.get(name).is_some();
                    if !ok { tracing::warn!(effect = %name, "environment status effect is not a known unique effect"); }
                    ok
                }
                PersistentStatusEffect::Modifier(_) => true,
            }).cloned().collect()
        };
        entity.status.set_persistent_effects(database.as_ref(), "entities", known(&sample.entities))?;
        if let Some(effects) = sample.environment.as_ref() {
            entity.status.set_persistent_effects(database.as_ref(), "environment", known(effects))?;
        }
        for effect in &sample.weather {
            if database.get(&effect.effect).is_none() {
                tracing::warn!(effect = %effect.effect, "weather status effect is not a known unique effect");
                continue;
            }
            entity.status.add_ephemeral_effect(database.as_ref(), effect.clone(), None)?;
        }
        Ok(())
    }

    /// Vanilla `ToolUser::tick` + `ActiveItem::update` (master) for the
    /// server ActiveItems in an NPC's hands, then
    /// `ToolUser::setupHumanoidHandItems` (holding / two-handed / facing).
    /// The entity script's current `storage` table (for persistence).
    pub fn entity_storage(&mut self, entity_id: i32) -> Result<Option<JsonValue>> {
        let Some(id) = self.contexts.get(&ContextKey::Entity(entity_id)).copied() else { return Ok(None); };
        self.entity_lane_mut().context_storage(id)
    }

    pub fn tick_npc_tools(
        &mut self,
        entity: &mut ServerEntity,
        world: Arc<GameplayWorldSnapshot>,
        step: u64,
        dt: f32,
        tiles: Option<&mut dyn crate::gameplay_lua::GameplayTileView>,
    ) -> Result<()> {
        let entity_id = entity.handle.id.0;
        // Npc::update: chat emote detection (EmoteProcessor).
        if let Some(npc) = entity.creature.as_mut().and_then(|c| c.npc.as_mut()) {
            if std::mem::take(&mut npc.chat_updated) {
                let emote = crate::entity::npc::detect_emote(&self.root, &npc.chat_message);
                if emote != "Idle" { let _ = npc.add_emote(emote); }
            }
        }
        // Npc::update: `armor` persistent effects unless disableWornArmor.
        let pending = entity.creature.as_mut().and_then(|c| c.npc.as_mut())
            .and_then(|n| if n.disable_worn_armor { n.pending_armor_effects.take(); None } else { n.pending_armor_effects.take() });
        if let Some(effects) = pending {
            let database = self.root.entities().status_effects_arc();
            if let Err(error) = entity.status.set_persistent_effects(database.as_ref(), "armor", effects) {
                tracing::warn!(entity_id, %error, "NPC armor status effects rejected");
            }
        }
        let Some(npc) = entity.creature.as_ref().and_then(|c| c.npc.as_ref()) else { return Ok(()); };
        let generations = [npc.active_items[0].as_ref().map(|i| i.generation), npc.active_items[1].as_ref().map(|i| i.generation)];
        // Uninit contexts of items that left the hands.
        let stale: Vec<ContextKey> = self.contexts
            .range(ContextKey::ActiveItem(entity_id, 0, 0)..=ContextKey::ActiveItem(entity_id, 1, u64::MAX))
            .map(|(key, _)| key).filter(|key| match key {
            ContextKey::ActiveItem(id, hand, generation) => *id == entity_id && generations[*hand as usize] != Some(*generation),
            _ => false,
        }).cloned().collect();
        for key in stale {
            if let Some(id) = self.contexts.remove(&key) {
                let _ = self.status_lane_mut().destroy_context(id);
                if let Ok(mut host) = self.host.lock() { host.remove_context(id); }
            }
        }
        // canUseTool: not lounging (shouldDie is checked by the entity tick).
        let suppressed = entity.movement_runtime.actor.as_ref().is_some_and(|a| a.anchor_state.is_some())
            || entity.status.unique_effects().any(|effect| effect.tool_usage_suppressed);
        // The way to the aim, for hands whose item turns its holder.
        let items = self.root.items();
        let aimed = [0, 1].map(|hand| {
            let turns = !npc.hands[hand].is_empty() && items.item_type(npc.hands[hand].name()).is_ok_and(crate::item::ItemType::turns_to_aim);
            turns.then(|| if npc.aim[0] < 0.0 { -1 } else { 1 }) // the aim is relative
        });
        if generations.iter().all(Option::is_none) {
            if let Some(direction) = aimed[0].or(aimed[1]).filter(|_| !suppressed) { entity.face(direction); }
            if let Some(npc) = entity.creature.as_mut().and_then(|c| c.npc.as_mut()) {
                npc.pose.primary_holding = false;
                npc.pose.alt_holding = false;
                npc.pose.two_handed = false;
            }
            return Ok(());
        }
        let _tile_view = TileViewGuard::install(&self.host, tiles)?;
        // Vanilla: ToolUser::setItems initializes both hand items before
        // ToolUser::tick updates either. In particular the primary hand may
        // synchronously invoke the alt script on its very first update.
        for hand in 0..2usize {
            let Some(npc) = entity.creature.as_ref().and_then(|c| c.npc.as_ref()) else { break; };
            let Some(item) = npc.active_items[hand].as_ref() else { continue; };
            if hand == 1 && npc.active_items[0].as_ref().is_some_and(|p| p.two_handed) { continue; }
            if item.script_failed || item.scripts.is_empty() { continue; }
            let config = item.instance.clone();
            let scripts = item.scripts.clone();
            let delta = item.script_delta;
            let storage = item.instance.get("scriptStorage").cloned().unwrap_or(JsonValue::Null);
            let generation = item.generation;
            let hand_name = if hand == 0 { "primary" } else { "alt" };
            let key = ContextKey::ActiveItem(entity_id, hand as u8, generation);
            let frame = (!self.contexts.contains_key(&key))
                .then(|| ExecutionFrame::from_entity(entity, config.clone(), config.clone(), world.clone()));
            let (_, frame) = match self.ensure_context_with_storage(
                key, GameplayLuaLane::Status, ScriptContextKind::ActiveItem, entity_id, &scripts, config.clone(), delta,
                Some(hand_name.to_owned()), frame, storage,
            ) {
                Ok(value) => value,
                Err(error) => {
                    tracing::error!(entity_id, hand = hand_name, %error, "ActiveItem Lua init failed");
                    if let Some(item) = entity.creature.as_mut().and_then(|c| c.npc.as_mut()).and_then(|n| n.active_items[hand].as_mut()) {
                        item.script_failed = true;
                    }
                    continue;
                }
            };
            if let Some(frame) = frame { frame.commit(entity); }
        }
        for hand in 0..2usize {
            let Some(npc) = entity.creature.as_ref().and_then(|c| c.npc.as_ref()) else { break; };
            let Some(item) = npc.active_items[hand].as_ref() else { continue; };
            if hand == 1 && npc.active_items[0].as_ref().is_some_and(|p| p.two_handed) { continue; }
            if item.script_failed || item.scripts.is_empty() { continue; }
            let primary_two_handed = npc.active_items[0].as_ref().is_some_and(|p| p.two_handed);
            let fire_mode = if suppressed { 0 } else if hand == 0 {
                if npc.firing[0] { 1 } else if npc.firing[1] && primary_two_handed { 2 } else { 0 }
            } else if npc.firing[1] { 1 } else { 0 };
            let shifting = npc.shifting;
            let config = item.instance.clone();
            let hand_name = if hand == 0 { "primary" } else { "alt" };
            let key = ContextKey::ActiveItem(entity_id, hand as u8, item.generation);
            let Some(id) = self.contexts.get(&key).copied() else { continue; };
            let mode_name = crate::entity::active_item::FIRE_MODES[fire_mode];
            let changed = entity.creature.as_mut().and_then(|c| c.npc.as_mut()).and_then(|n| n.active_items[hand].as_mut())
                .map(|item| { let changed = item.current_fire_mode != fire_mode; item.current_fire_mode = fire_mode; changed })
                .unwrap_or(false);
            let due = { let host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay host lock poisoned"))?; host.context(id)?.due(step) };
            let mut result: Result<()> = Ok(());
            if (changed && fire_mode != 0) || due {
                {
                    let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay host lock poisoned"))?;
                    if host.context(id)?.controls.auto_clear && due { host.context_mut(id)?.controls.clear(); }
                    host.current_context = Some(id);
                    host.current = Some(ExecutionFrame::take_from_entity(entity, config.clone(), config.clone(), world.clone()));
                }
                if changed && fire_mode != 0 {
                    result = self.status_lane_mut().call_context(id, "activate", &json!([mode_name, shifting, {}])).map(|_| ());
                }
                if result.is_ok() && due {
                    // script.setUpdateDelta can change the cadence at runtime.
                    let script_dt = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay host lock poisoned"))?
                        .context(id)?.update_delta as f32 * WORLD_TIMESTEP;
                    result = self.status_lane_mut().update_context_args(id, script_dt, mode_name, shifting);
                }
                let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay host lock poisoned"))?;
                host.unwind_nested();
                let frame = host.current.take();
                host.current_context = None;
                if let Some(frame) = frame { frame.commit(entity); }
                if due { host.context_mut(id)?.last_update_step = Some(step); }
                if let Err(error) = &result {
                    host.context_mut(id)?.failed = true;
                    tracing::error!(entity_id, hand = hand_name, %error, "ActiveItem Lua update failed");
                }
            }
            if result.is_err() {
                if let Some(item) = entity.creature.as_mut().and_then(|c| c.npc.as_mut()).and_then(|n| n.active_items[hand].as_mut()) {
                    item.script_failed = true;
                }
            }
            // Vanilla: ActiveItem::update retains storage every master tick,
            // including ticks where scriptDelta suppresses update().
            let retain_storage = entity.creature.as_ref().and_then(|c| c.npc.as_ref())
                .and_then(|npc| npc.active_items[hand].as_ref())
                .is_some_and(|item| !item.script_failed
                    && item.instance.get("retainScriptStorageInItem").and_then(JsonValue::as_bool) == Some(true));
            if retain_storage {
                if let Some(storage) = self.status_lane_mut().context_storage(id)? {
                    if let Some(item) = entity.creature.as_mut().and_then(|c| c.npc.as_mut())
                        .and_then(|npc| npc.active_items[hand].as_mut()) {
                        item.set_instance_value("scriptStorage", storage);
                    }
                }
            }
            let held = { let host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay host lock poisoned"))?; host.context(id)?.controls.clone() };
            perform_controls(entity, &held, None)?;
        }
        // ActiveItem::update: m_itemAnimator.update; setupHumanoidHandItems.
        let mut face = None;
        if let Some(npc) = entity.creature.as_mut().and_then(|c| c.npc.as_mut()) {
            let primary_two = npc.active_items[0].as_ref().is_some_and(|p| p.two_handed);
            let mut primary = (false, false);
            let mut alt = false;
            for hand in 0..2 {
                if let Some(item) = npc.active_items[hand].as_mut() {
                    item.animator.tick(dt)?;
                    if suppressed { continue; }
                    if hand == 0 || item.two_handed_grip {
                        primary = (item.holding_item, item.two_handed_grip);
                    } else if !primary_two {
                        alt = item.holding_item;
                    }
                    if face.is_none() { face = item.facing_direction; }
                } else if !suppressed && face.is_none() && (hand == 0 || !primary_two) {
                    face = aimed[hand];
                }
            }
            npc.pose.primary_holding = primary.0;
            npc.pose.two_handed = primary.1;
            npc.pose.alt_holding = alt;
        }
        if let Some(direction) = face { entity.face(direction); }
        entity.mark_dirty();
        Ok(())
    }

    pub fn tick_status(
        &mut self,
        entity: &mut ServerEntity,
        world: Arc<GameplayWorldSnapshot>,
        step: u64,
        dt: f32,
        tiles: Option<&mut dyn crate::gameplay_lua::GameplayTileView>,
        environment: Option<&crate::entity::environment::StatusEnvironmentSample>,
    ) -> Result<Vec<String>> {
        // Status scripts may use world tile callbacks like entity scripts.
        let _tile_view = TileViewGuard::install(&self.host, tiles)?;
        entity.status.tick_stats(dt)?;
        // StatusController::tickMaster: liquid status effects (data-driven,
        // from the liquid's `statusEffects`, e.g. slime) while submerged.
        if !entity.status.stats.stat_positive("statusImmunity") {
            if let Some(mc) = entity.movement_runtime.actor.as_deref().map(|a| &a.mc) {
                if mc.liquid_percentage > entity.status.minimum_liquid_status_effect_percentage {
                    if let Some(liquid) = self.root.gameplay().liquid(mc.liquid_id) {
                        let effects = liquid.status_effects.clone();
                        let database = self.root.entities().status_effects_arc();
                        for effect in effects.iter() {
                            let effect = crate::entity::status::EphemeralStatusEffect::from_json(effect)?;
                            if database.get(&effect.effect).is_none() {
                                // Vanilla throws from uniqueEffectConfig; Flux keeps the
                                // entity alive and reports the asset error once per tick.
                                tracing::warn!(liquid = mc.liquid_id, effect = %effect.effect, "liquid status effect is not a known unique effect");
                                continue;
                            }
                            entity.status.add_ephemeral_effect(database.as_ref(), effect, None)?;
                        }
                    }
                }
            }
        }
        if let Some(sample) = environment {
            self.apply_status_environment(entity, sample)?;
        }
        if let Some(creature) = entity.creature.as_mut() {
            creature.refresh_effect_animators(&entity.status, &self.root)?;
        }
        let entity_id = entity.handle.id.0;
        let mut scripts = Vec::new();
        if !entity.status.primary_script_sources.is_empty() {
            scripts.push((
                ContextKey::StatusPrimary(entity_id),
                None,
                entity.status.primary_script_sources.clone(),
                Arc::new(json!({})),
                entity.status.primary_script_delta,
            ));
        }
        for effect in entity.status.unique_effects_with_ended() {
            if !effect.definition.scripts.is_empty() {
                let def = &effect.definition;
                scripts.push((
                    ContextKey::StatusEffect(entity_id, def.name.to_string()),
                    Some(def.name.to_string()),
                    def.scripts.clone(),
                    def.effect_config.clone(),
                    def.script_delta,
                ));
            }
        }
        for (key, name, sources, config, delta) in scripts {
            let frame = (!self.contexts.contains_key(&key)).then(|| {
                ExecutionFrame::from_entity(entity, config.clone(), config.clone(), world.clone())
            });
            let created = self.ensure_context(
                key,
                GameplayLuaLane::Status,
                ScriptContextKind::Status,
                entity_id,
                &sources,
                config.clone(),
                delta,
                name.clone(),
                frame,
            );
            let (id, frame) = match created {
                Ok(value) => value,
                Err(error) => {
                    tracing::error!(entity_id, ?name, %error, "status Lua init failed");
                    if let Some(name) = name {
                        entity.status.mark_unique_effect_for_retirement(&name);
                    } else {
                        entity.script_failed = true;
                    }
                    continue;
                }
            };
            if let Some(frame) = frame {
                frame.commit(entity);
            }
            // Ended since the last tick: Vanilla removed it on the spot, so
            // it gets its onExpire and uninit below but no further update.
            if name.as_deref().and_then(|name| entity.status.unique_effect(name)).is_some_and(|effect| effect.retiring) {
                continue;
            }
            let script_dt = {
                let mut host = self
                    .host
                    .lock()
                    .map_err(|_| anyhow::anyhow!("gameplay host lock poisoned"))?;
                let context = host.context(id)?;
                if !context.due(step) {
                    // LuaActorMovementComponent::update: performControls runs
                    // every tick, held controls persist between updates.
                    let held = context.controls.clone();
                    drop(host);
                    perform_controls(entity, &held, None)?;
                    continue;
                }
                let script_dt = context.update_delta as f32 * WORLD_TIMESTEP;
                if context.controls.auto_clear {
                    host.context_mut(id)?.controls.clear();
                }
                script_dt
            };
            {
                let mut host = self
                    .host
                    .lock()
                    .map_err(|_| anyhow::anyhow!("gameplay host lock poisoned"))?;
                host.current_context = Some(id);
                host.current = Some(ExecutionFrame::take_from_entity(
                    entity,
                    config.clone(),
                    config,
                    world.clone(),
                ));
            }
            let result = self.status_lane_mut().update_context(id, script_dt);
            let mut host = self
                .host
                .lock()
                .map_err(|_| anyhow::anyhow!("gameplay host lock poisoned"))?;
            host.unwind_nested();
            let frame = host.current.take();
            host.current_context = None;
            if host.take_entity_failure(entity_id) {
                entity.script_failed = true;
            }
            match result {
                Ok(()) => {
                    host.note_update(id, step)?;
                    if let Some(frame) = frame {
                        frame.commit(entity);
                    }
                }
                Err(error) => {
                    if let Some(frame) = frame {
                        frame.commit(entity);
                    }
                    host.context_mut(id)?.failed = true;
                    tracing::error!(entity_id, ?name, archetype = %entity.archetype, %error, "status Lua update failed");
                    if let Some(name) = name {
                        entity.status.mark_unique_effect_for_retirement(&name);
                    } else {
                        entity.script_failed = true;
                    }
                }
            }
            let held = host.context(id)?.controls.clone();
            drop(host);
            perform_controls(entity, &held, None)?;
        }
        let retired = entity.status.finish_effect_tick(dt)?;
        for name in &retired {
            if let Some(id) = self
                .contexts
                .remove(&ContextKey::StatusEffect(entity_id, name.clone()))
            {
                let effect = entity
                    .status
                    .unique_effect(name)
                    .context("retiring status effect missing")?;
                let config = effect.definition.effect_config.clone();
                {
                    let mut host = self
                        .host
                        .lock()
                        .map_err(|_| anyhow::anyhow!("gameplay host lock poisoned"))?;
                    host.current_context = Some(id);
                    host.current = Some(ExecutionFrame::from_entity(
                        entity,
                        config.clone(),
                        config,
                        world.clone(),
                    ));
                }
                // StatusController::removeUniqueEffect: onExpire for every end
                // of an effect (time, removal, blocking), not only for time.
                if let Err(error) = self.status_lane_mut().expire_context(id) {
                    tracing::warn!(entity_id, %name, %error, "status onExpire failed");
                }
                if let Err(error) = self.status_lane_mut().destroy_context(id) {
                    tracing::warn!(entity_id, %name, %error, "status uninit failed");
                }
                let mut host = self
                    .host
                    .lock()
                    .map_err(|_| anyhow::anyhow!("gameplay host lock poisoned"))?;
                host.unwind_nested();
                if let Some(frame) = host.current.take() {
                    frame.commit(entity);
                }
                host.current_context = None;
                host.remove_context(id);
            }
            if let Some(effect) = entity.status.take_retiring_unique_effect(name) {
                entity
                    .status
                    .cleanup_unique_effect_modifier_groups(&effect)?;
            }
        }
        Ok(retired)
    }

    pub(crate) fn remove_entity_with_peers(
        &mut self,
        entity: &mut ServerEntity,
        world: Arc<GameplayWorldSnapshot>,
        peers: &mut messaging::ServerEntityMap,
    ) -> Result<()> {
        let _arena = ArenaGuard::install(&self.host, Some(peers))?;
        self.remove_entity(entity, world)
    }

    pub fn remove_entity(
        &mut self,
        entity: &mut ServerEntity,
        world: Arc<GameplayWorldSnapshot>,
    ) -> Result<()> {
        let entity_id = entity.handle.id.0;
        let keys = self
            .contexts
            .keys()
            .filter(|key| match key {
                ContextKey::Entity(id) | ContextKey::StatusPrimary(id) => *id == entity_id,
                ContextKey::StatusEffect(id, _) => *id == entity_id,
                ContextKey::ActiveItem(id, _, _) => *id == entity_id,
                ContextKey::Object(_) | ContextKey::Projectile(_) => false,
            })
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            if let Some(id) = self.contexts.remove(&key) {
                let (lane, effect_name) = {
                    let host = self
                        .host
                        .lock()
                        .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
                    (
                        host.context(id)?.lane,
                        host.context(id)?.effect_name.clone(),
                    )
                };
                let script = entity.script.clone();
                let config = if lane == GameplayLuaLane::Status {
                    effect_name
                        .as_deref()
                        .and_then(|name| entity.status.unique_effect(name))
                        .map(|effect| effect.definition.effect_config.clone())
                        .unwrap_or_else(|| Arc::new(json!({})))
                } else {
                    script
                        .as_ref()
                        .map(|spec| spec.config.clone())
                        .unwrap_or_else(|| Arc::new(json!({})))
                };
                let parameters = script
                    .as_ref()
                    .map(|spec| spec.parameters.clone())
                    .unwrap_or_else(|| Arc::new(JsonValue::Object(JsonMap::new())));
                {
                    let mut host = self
                        .host
                        .lock()
                        .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
                    host.current_context = Some(id);
                    host.current = Some(ExecutionFrame::from_entity(
                        entity,
                        config,
                        parameters,
                        world.clone(),
                    ));
                }
                let destroy = match lane {
                    GameplayLuaLane::Entity => self.entity_lane_mut().destroy_context(id),
                    GameplayLuaLane::Status => self.status_lane_mut().destroy_context(id),
                };
                let mut host = self
                    .host
                    .lock()
                    .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
                host.unwind_nested();
                let frame = host.current.take();
                host.current_context = None;
                if let Some(frame) = frame {
                    frame.commit(entity);
                }
                match destroy {
                    // The main script's storage after uninit is what
                    // diskStore keeps (LuaStorableComponent).
                    Ok(Some(storage)) if key == ContextKey::Entity(entity_id) && storage.is_object() => {
                        entity.script_storage = storage;
                    }
                    Ok(_) => {}
                    Err(error) => tracing::warn!(
                        world = %self.world_id,
                        entity_id,
                        context_id = id,
                        context = ?key,
                        archetype = %entity.archetype,
                        %error,
                        "gameplay Lua uninit failed during authoritative entity removal"
                    ),
                }
                host.remove_context(id);
            }
        }
        Ok(())
    }

    pub fn entity_uses_native_behavior(&self, entity_id: i32) -> bool {
        let Some(context_id) = self.contexts.get(&ContextKey::Entity(entity_id)).copied() else {
            return false;
        };
        self.host
            .lock()
            .ok()
            .and_then(|host| {
                host.contexts
                    .get(&context_id)
                    .map(|context| context.native_behavior)
            })
            .unwrap_or(false)
    }

    /// Called once per World tick, between scripts. A whole collection takes
    /// tens of milliseconds in a crowded World: in slices it never lands on
    /// the one tick whose scripts happen to allocate the last bytes.
    pub fn collect_garbage_slice(&mut self) {
        const BUDGET: std::time::Duration = std::time::Duration::from_micros(400);
        for lane in [GameplayLuaLane::Entity, GameplayLuaLane::Status] {
            let lane = match lane {
                GameplayLuaLane::Entity => self.entity_lane_mut(),
                GameplayLuaLane::Status => self.status_lane_mut(),
            };
            lane.lua.idle_gc(BUDGET);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_context(
        &mut self,
        key: ContextKey,
        lane: GameplayLuaLane,
        context: ScriptContextKind,
        entity_id: i32,
        scripts: &[String],
        config: Arc<JsonValue>,
        update_delta: u32,
        effect_name: Option<String>,
        initial_frame: Option<ExecutionFrame>,
    ) -> Result<(u64, Option<ExecutionFrame>)> {
        self.ensure_context_with_storage(
            key, lane, context, entity_id, scripts, config, update_delta, effect_name, initial_frame,
            JsonValue::Object(JsonMap::new()),
        )
    }

    /// `ensure_context` with the script `storage` restored from disk.
    #[allow(clippy::too_many_arguments)]
    fn ensure_context_with_storage(
        &mut self,
        key: ContextKey,
        lane: GameplayLuaLane,
        context: ScriptContextKind,
        entity_id: i32,
        scripts: &[String],
        config: Arc<JsonValue>,
        update_delta: u32,
        effect_name: Option<String>,
        initial_frame: Option<ExecutionFrame>,
        storage: JsonValue,
    ) -> Result<(u64, Option<ExecutionFrame>)> {
        if let Some(id) = self.contexts.get(&key).copied() {
            return Ok((id, None));
        }
        let id = {
            let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            host.next_context_id = host.next_context_id.max(self.next_context_id.saturating_sub(1));
            host.allocate_context_id()?
        };
        self.next_context_id = id.checked_add(1).context("gameplay Lua context id space exhausted")?;
        let sources = script_descriptors(scripts);
        let request = json!({
            "id": id,
            "context": context.name(),
            "entityId": entity_id,
            // Projectile and status scripts are no LuaStorableComponents.
            "storage": match (context, storage) {
                (ScriptContextKind::Projectile | ScriptContextKind::Status, _) => JsonValue::Null,
                (_, storage @ JsonValue::Object(_)) => storage,
                _ => JsonValue::Object(JsonMap::new()),
            },
            "callbackSet": callback_set(context, ContextVariant::of(context, effect_name.as_deref(), initial_frame.as_ref())),
            "scripts": sources,
        });
        {
            let mut host = self
                .host
                .lock()
                .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            host.contexts.insert(
                id,
                ContextState {
                    id,
                    lane,
                    context,
                    entity_id,
                    update_delta,
                    last_update_step: None, early: 0,
                    controls: HeldMovementControls::vanilla_default(),
                    failed: false,
                    initialized: false,
                    effect_name,
                    item_generation: match &key { ContextKey::ActiveItem(_, _, generation) => Some(*generation), _ => None },
                    native_behavior: false,
                    path: PathState::default(),
                    base_movement: initial_frame.as_ref().map(|frame| frame.movement.clone()),
                    handlers: BTreeSet::new(),
                },
            );
        }
        if let Some(frame) = initial_frame {
            let mut host = self
                .host
                .lock()
                .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            host.current_context = Some(id);
            host.current = Some(frame);
        }
        let create = match lane {
            GameplayLuaLane::Entity => self.entity_lane_mut().create_context(&request),
            GameplayLuaLane::Status => self.status_lane_mut().create_context(&request),
        };
        let initialized_frame = {
            let mut host = self
                .host
                .lock()
                .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            host.unwind_nested();
            let frame = host.current.take();
            host.current_context = None;
            frame
        };
        if let Err(error) = create {
            self.host
                .lock()
                .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?
                .remove_context(id);
            return Err(error);
        }
        {
            let mut host = self
                .host
                .lock()
                .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            host.context_mut(id)?.initialized = true;
            host.index_context(id);
        }
        self.contexts.insert(key, id);
        Ok((id, initialized_frame))
    }

    fn apply_held_controls(
        &self,
        entity: &mut ServerEntity,
        context_id: u64,
        dt: f32,
        world: &GameplayWorldSnapshot,
    ) -> Result<()> {
        let mut host = self
            .host
            .lock()
            .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
        entity.movement_runtime.path_moved = None;
        if path_tick(&mut host, context_id, entity, world, dt)? {
            return Ok(());
        }
        let context = host.context(context_id)?;
        let controls = &context.controls;
        if let Some(movement) = controls
            .parameters
            .as_deref()
            .or(context.base_movement.as_ref())
        {
            entity.movement = movement.clone();
            entity.movement_runtime.mass = movement.movement.mass;
            entity.movement_runtime.collision_bounds = movement.collision_bounds;
            if let Some(creature) = entity.creature.as_mut() {
                creature.polygon = movement.polygon.clone();
            }
        }
        let _ = dt;
        perform_controls(entity, controls, context.base_movement.as_ref())?;

        Ok(())
    }

    #[cfg(feature = "rustlua")]
    fn entity_lane_mut(&mut self) -> &mut SharedLane {
        &mut self.entity_lane
    }
    #[cfg(feature = "rustlua")]
    fn status_lane_mut(&mut self) -> &mut SharedLane {
        &mut self.status_lane
    }
}

/// The scripts of a context request; the VM loads and caches their sources.
fn script_descriptors(scripts: &[String]) -> Vec<JsonValue> {
    scripts.iter().map(|path| json!({"path": path})).collect()
}

/// Names the callbacks a context gets. A VM asks for a set once
/// (`message.__callbacks`) and keeps it.
fn callback_set(context: ScriptContextKind, variant: ContextVariant) -> String {
    format!("{}{}", context.name(), match variant {
        ContextVariant::Normal => "",
        ContextVariant::PrimaryStatus => ":primary",
        ContextVariant::PhysicsObject => ":physics",
        ContextVariant::AnimatedEffect => ":animated",
    })
}

/// What a context's callbacks depend on besides its kind.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ContextVariant {
    Normal,
    /// StatusController's primary script: no `effect`, `config`, `animator`
    /// or `behavior` (mod code tests `if effect then` to tell them apart).
    PrimaryStatus,
    /// `PhysicsObject::init` adds `physics`; plain Objects have none.
    PhysicsObject,
    /// A status effect with an `animationConfig` has an `animator`.
    AnimatedEffect,
}

impl ContextVariant {
    fn of(context: ScriptContextKind, effect_name: Option<&str>, frame: Option<&ExecutionFrame>) -> Self {
        match context {
            ScriptContextKind::Status if effect_name.is_none() => Self::PrimaryStatus,
            ScriptContextKind::Status if frame.and_then(|frame| frame.creature.as_ref()).zip(effect_name)
                .is_some_and(|(creature, effect)| creature.effect_animators.contains_key(effect)) => Self::AnimatedEffect,
            ScriptContextKind::Object if frame.and_then(|frame| frame.object.as_ref()).is_some_and(|object| object.physics.is_some()) => Self::PhysicsObject,
            _ => Self::Normal,
        }
    }
    fn lacks(self, context: ScriptContextKind) -> &'static [&'static str] {
        match self {
            Self::PrimaryStatus => &["effect", "config", "animator", "behavior"],
            Self::AnimatedEffect => &["behavior"],
            Self::Normal if context == ScriptContextKind::Status => &["animator", "behavior"],
            Self::Normal if context == ScriptContextKind::Object => &["physics"],
            _ => &[],
        }
    }
}

/// The callbacks of a running context, by namespace.
fn context_callbacks(contract: LuaApiContract, context: ScriptContextKind, variant: ContextVariant) -> JsonValue {
    let mut callbacks = callback_manifest(contract, context);
    if let Some(namespaces) = callbacks.as_object_mut() {
        for namespace in variant.lacks(context) { namespaces.remove(*namespace); }
    }
    callbacks
}

fn callback_manifest(contract: LuaApiContract, context: ScriptContextKind) -> JsonValue {
    const NAMESPACES: &[&str] = &[
        "config",
        "entity",
        "mcontroller",
        "status",
        "monster",
        "npc",
        "world",
        "behavior",
        "animator",
        "effect",
        "object",
        "physics",
        "projectile",
        "activeItem",
        "item",
        "stagehand",
        "vehicle",
    ];
    let mut result = JsonMap::new();
    for namespace in NAMESPACES {
        let names = contract
            .callback_names(namespace)
            .filter(|name| callback_applicable(context, namespace, name))
            .map(|name| JsonValue::String(name.to_owned()))
            .collect::<Vec<_>>();
        if !names.is_empty() {
            result.insert((*namespace).to_owned(), JsonValue::Array(names));
        }
    }
    JsonValue::Object(result)
}

fn callback_applicable(context: ScriptContextKind, namespace: &str, name: &str) -> bool {
    match namespace {
        "projectile" => context == ScriptContextKind::Projectile,
        // Projectiles get makeMovementControllerCallbacks, not the actor set.
        "mcontroller" if matches!(context, ScriptContextKind::Projectile | ScriptContextKind::Vehicle) =>
            projectile::MOVEMENT_CONTROLLER_CALLBACKS.contains(&name),
        // The plain controller's own; LuaActorMovementComponent has none.
        "mcontroller" if matches!(name, "accelerate" | "applyParameters" | "approachVelocity" | "approachVelocityAlongAngle"
            | "approachXVelocity" | "approachYVelocity" | "collisionBoundBox" | "force" | "localBoundBox" | "parameters"
            | "resetParameters" | "rotate") => false,
        "status" if matches!(context, ScriptContextKind::Projectile | ScriptContextKind::Vehicle) => false,
        "vehicle" => context == ScriptContextKind::Vehicle,
        "effect" => context == ScriptContextKind::Status,
        "activeItem" | "item" => context == ScriptContextKind::ActiveItem,
        "monster" => context == ScriptContextKind::Monster,
        "npc" => context == ScriptContextKind::Npc,
        "object" | "physics" => context == ScriptContextKind::Object,
        "stagehand" => context == ScriptContextKind::Stagehand,
        "mcontroller" | "status" => !matches!(context, ScriptContextKind::Object | ScriptContextKind::Stagehand),
        "animator" => matches!(
            context,
            ScriptContextKind::Monster | ScriptContextKind::Status | ScriptContextKind::Object
                | ScriptContextKind::ActiveItem | ScriptContextKind::Vehicle
        ),
        "behavior" => matches!(
            context,
            ScriptContextKind::Monster | ScriptContextKind::Npc | ScriptContextKind::Status | ScriptContextKind::Stagehand
        ),
        _ => true,
    }
}

fn dispatch(
    host: &mut HostState,
    context_id: u64,
    qualified: &str,
    args: &[JsonValue],
) -> Result<JsonValue> {
    let (namespace, name) = qualified
        .split_once('.')
        .with_context(|| format!("malformed gameplay Lua callback '{qualified}'"))?;
    if namespace == "message" && name.starts_with("__") {
        return messaging::dispatch_message(host, context_id, name, args);
    }
    if namespace == "behavior" && name == "__tree" {
        return dispatch_behavior(host, context_id, name, args);
    }
    if namespace == "world" && matches!(name, "__pathFinderExplore" | "__pathFinderResult") {
        return dispatch_path_finder(host, context_id, name, args);
    }
    let context_kind = host.context(context_id)?.context;
    if namespace == "status" && matches!(name,"__recordSelfDamage"|"__adminProtected"|"__damageRequest") && context_kind == ScriptContextKind::Status {
        return dispatch_status(host, context_id, name, args);
    }
    match callback_owner(context_kind, namespace, name) {
        CallbackOwner::ExternalProvider => {
            bail!("callback {qualified} is owned by an external provider")
        }
        CallbackOwner::Deferred037Combat => {
            bail!("callback {qualified} is deferred to Flux 0.37 combat")
        }
        CallbackOwner::Future => bail!("callback {qualified} has no qualified Rust primitive yet"),
        CallbackOwner::Rust => {}
    }
    let converted = match super::signatures::convert(qualified, args)? {
        super::signatures::Call::Run(args) => args,
        super::signatures::Call::Answer(answer) => return Ok(answer),
    };
    let args = &*converted;
    if context_kind == ScriptContextKind::Projectile {
        match namespace {
            "projectile" => return projectile::dispatch_projectile(host, context_id, name, args),
            "config" => return projectile::dispatch_projectile_config(host, context_id, name, args),
            "mcontroller" => return projectile::dispatch_projectile_mcontroller(host, context_id, name, args),
            _ => {}
        }
    }
    if context_kind == ScriptContextKind::Vehicle {
        match namespace {
            "vehicle" => return vehicle::dispatch_vehicle(host, context_id, name, args),
            "config" => return vehicle::dispatch_vehicle_config(host, context_id, name, args),
            "mcontroller" => return vehicle::dispatch_vehicle_mcontroller(host, context_id, name, args),
            "animator" => return vehicle::dispatch_vehicle_animator(host, context_id, name, args),
            _ => {}
        }
    }
    if context_kind == ScriptContextKind::ActiveItem {
        match namespace {
            "activeItem" | "item" | "animator" | "config" => return dispatch_active_item(host, context_id, namespace, name, args),
            _ => {}
        }
    }
    if context_kind == ScriptContextKind::Object {
        match namespace {
            "object" => return object::dispatch_object(host, context_id, name, args),
            "physics" => return object::dispatch_physics(host, context_id, name, args),
            "animator" => return object::dispatch_object_animator(host, context_id, name, args),
            _ => {}
        }
    }
    match namespace {
        "animator" => {
            let status_context = host.context(context_id)?.lane == GameplayLuaLane::Status;
            let effect = host
                .context(context_id)?
                .effect_name
                .clone()
                .unwrap_or_default();
            let creature = host
                .frame_mut(context_id)?
                .creature
                .as_mut()
                .context("animator requires a prepared creature")?;
            if status_context {
                creature
                    .effect_animators
                    .get_mut(&effect)
                    .context("status context has no animator")?
                    .1
                    .callback(name, args)
            } else {
                creature.animator.callback(name, args)
            }
        }
        "effect" => dispatch_effect(host, context_id, name, args),
        "script" => dispatch_script(host, context_id, name, args),
        "config" => dispatch_config(host, context_id, name, args),
        "entity" => dispatch_entity(host, context_id, name, args),
        "mcontroller" if matches!(name, "controlPathMove" | "pathfinding") => dispatch_path(host, context_id, name, args),
        "mcontroller" => dispatch_mcontroller(host, context_id, name, args),
        "status" => dispatch_status(host, context_id, name, args),
        "world" => dispatch_world(host, context_id, name, args),
        "monster" => dispatch_monster(host, context_id, name, args),
        "stagehand" => dispatch_stagehand(host, context_id, name, args),
        "npc" => dispatch_npc(host, context_id, name, args),
        "behavior" => dispatch_behavior(host, context_id, name, args),
        _ => bail!("callback {qualified} is not routed by the Rust gameplay Lua host"),
    }
}

/// `behavior.behavior` tree selection (makeBehaviorLuaCallbacks) and the
/// one-time tree fetch for the in-VM BehaviorState.
fn dispatch_behavior(
    host: &mut HostState,
    id: u64,
    name: &str,
    args: &[JsonValue],
) -> Result<JsonValue> {
    host.context(id)?;
    let root = host.root.clone().context("behavior trees require assets")?;
    match name {
        "behavior" => {
            let config = args.first().context("behavior expects a tree name or config")?;
            let parameters = match args.get(1) {
                None | Some(JsonValue::Null) => JsonMap::new(),
                Some(JsonValue::Object(map)) => map.clone(),
                Some(JsonValue::Array(list)) if list.is_empty() => JsonMap::new(),
                Some(other) => bail!("behavior parameters must be an object, got {other}"),
            };
            Ok(json!(root.behavior().resolve(config, &parameters)?))
        }
        "__tree" => {
            let tree = args.first().and_then(JsonValue::as_u64).context("behavior tree id")?;
            root.behavior().tree_json(tree)
        }
        _ => bail!("unsupported behavior callback {name}"),
    }
}

fn dispatch_script(
    host: &mut HostState,
    id: u64,
    name: &str,
    args: &[JsonValue],
) -> Result<JsonValue> {
    match name {
        "updateDt" => Ok(json!(
            host.context(id)?.update_delta as f32 * WORLD_TIMESTEP
        )),
        "setUpdateDelta" => {
            let delta = u32_arg(args, 0)?;
            host.context_mut(id)?.update_delta = delta;
            Ok(JsonValue::Null)
        }
        _ => bail!("unsupported script callback {name}"),
    }
}

fn dispatch_config(
    host: &mut HostState,
    id: u64,
    name: &str,
    args: &[JsonValue],
) -> Result<JsonValue> {
    match name {
        "getParameter" => {
            let key = &*string_arg(args, 0)?;
            let default = args.get(1).cloned().unwrap_or(JsonValue::Null);
            Ok(json_query(host.frame(id)?.config.as_ref(), key)?
                .cloned()
                .unwrap_or(default))
        }
        _ => bail!("unsupported config callback {name}"),
    }
}

fn dispatch_entity(
    host: &mut HostState,
    id: u64,
    name: &str,
    args: &[JsonValue],
) -> Result<JsonValue> {
    if name == "entityInSight" {
        // EntityCallbacks::entityInSight: !lineTileCollision(target, self).
        let target = i32_arg(args, 0)?;
        let (own, target_position) = {
            let frame = host.frame(id)?;
            (frame.transform.position, frame.world.entity(target).and_then(|other| other.position))
        };
        let Some(target_position) = target_position else { return Ok(json!(false)); };
        let blocked = world_tile_callback(host, id, "lineTileCollision", &[vec_json(target_position), vec_json(own)])?;
        return Ok(json!(!blocked.as_bool().unwrap_or(true)));
    }
    let frame = host.frame(id)?;
    match name {
        // EntityCallbacks::damageTeam.
        "damageTeam" => Ok(frame_team(frame).to_json()),
        // EntityCallbacks::isValidTarget.
        "isValidTarget" => {
            let Some(target) = frame.world.entity(i32_arg(args, 0)?) else { return Ok(json!(false)); };
            let Some(target_team) = target.damage_team else { return Ok(json!(false)); };
            if !frame_team(frame).can_damage(target_team, false) { return Ok(json!(false)); }
            Ok(json!(match target.entity_type {
                "monster" => target.aggressive,
                "npc" => target.aggressive || (frame.entity_type == "npc" && frame.creature.as_ref().is_some_and(|c| c.aggressive)),
                "player" => true,
                _ => false,
            }))
        }
        "id" => Ok(json!(frame.entity_id)),
        "position" => Ok(vec_json(frame.transform.position)),
        "entityType" => Ok(json!(frame.entity_type)),
        "persistent" => Ok(json!(frame.persistent)),
        "uniqueId" => Ok(host
            .frame(id)?
            .unique_id
            .clone()
            .map(JsonValue::String)
            .unwrap_or(JsonValue::Null)),
        "distanceToEntity" => {
            let target = i32_arg(args, 0)?;
            let distance = frame
                .world
                .entity(target)
                .and_then(|other| other.position)
                .map(|other| {
                    Vec2::new(
                        frame
                            .world
                            .geometry
                            .diff_f32(other.x, frame.transform.position.x),
                        other.y - frame.transform.position.y,
                    )
                })
                .unwrap_or_else(|| Vec2::new(0.0, 0.0));
            Ok(vec_json(distance))
        }
        _ => bail!("unsupported entity callback {name}"),
    }
}

/// Own `Entity::getTeam` inside a script frame: the live creature team, else
/// the World snapshot entry (players / status contexts), else Vanilla's
/// default `EntityDamageTeam()`.
fn frame_team(frame: &ExecutionFrame) -> crate::combat::EntityDamageTeam {
    if let Some(p) = frame.projectile.as_ref() { return p.projectile.team; }
    if let Some(c) = frame.creature.as_ref() {
        if let Ok(team) = crate::combat::EntityDamageTeam::from_wire(c.team_type, c.team) { return team; }
    }
    if frame.object.is_some() {
        if let Ok(team) = crate::item::object::object_damage_team(&frame.config) { return team; }
    }
    frame.world.entity(frame.entity_id).and_then(|entity| entity.damage_team).unwrap_or_default()
}

fn dispatch_mcontroller(
    host: &mut HostState,
    id: u64,
    name: &str,
    args: &[JsonValue],
) -> Result<JsonValue> {
    match name {
        "parameters" => Ok(host.frame(id)?.movement.parameters.as_ref().clone()),
        // LuaActorMovementComponent: m_baseParameters, i.e. the actor's
        // configured parameters without this tick's controlParameters.
        "baseParameters" => {
            let context = host.context(id)?;
            match context.base_movement.as_ref() {
                Some(base) => base.script_parameters(),
                None => host.frame(id)?.movement.script_parameters(),
            }
        }
        "rotation" => Ok(json!(host.frame(id)?.movement_runtime.actor.as_ref().map_or(0.0, |a| a.mc.rotation))),
        "stickingDirection" => Ok(host.frame(id)?.movement_runtime.actor.as_ref()
            .and_then(|a| a.mc.sticking_direction).map_or(JsonValue::Null, |d| json!(d))),
        // LuaActorMovementComponent anchorState: (entityId, positionIndex)
        // or nothing (the prelude unpacks the pair).
        "anchorState" => Ok(host.frame(id)?.movement_runtime.actor.as_ref().and_then(|a| a.anchor_state)
            .map_or(JsonValue::Null, |(entity, index)| json!([entity, index]))),
        "setAnchorState" | "resetAnchorState" => {
            let state = if name == "setAnchorState" {
                let entity = args.first().and_then(JsonValue::as_f64).context("setAnchorState requires an entity id")? as i32;
                let index = args.get(1).and_then(JsonValue::as_f64).context("setAnchorState requires a position index")?;
                if index < 0.0 { bail!("setAnchorState position index must be non-negative"); }
                Some((entity, index as usize))
            } else {
                None
            };
            let frame = host.frame_mut(id)?;
            let anchor = state.and_then(|(entity, index)| frame.world.environment.lounge_anchor(entity, index)).map(|l| l.anchor);
            let position = [frame.transform.position.x, frame.transform.position.y];
            let velocity = [frame.transform.velocity.x, frame.transform.velocity.y];
            let facing = frame.transform.facing;
            let movement = frame.movement.clone();
            let amc = frame.movement_runtime.ensure_actor(&movement, position, velocity, facing)?;
            amc.mc.init(frame.world.geometry);
            amc.set_anchor_state(state, anchor)?;
            let p = amc.position();
            frame.transform.position = Vec2::new(p[0], p[1]);
            Ok(JsonValue::Null)
        }
        "liquidId" => Ok(json!(host.frame(id)?.movement_runtime.actor.as_ref().map_or(0, |a| a.mc.liquid_id))),
        "mass" => Ok(json!(host.frame(id)?.movement_runtime.mass)),
        // The collision poly's own bounds; the rotation does not count.
        "boundBox" => {
            let runtime = &host.frame(id)?.movement_runtime;
            Ok(json!(runtime.actor.as_ref().map_or(runtime.collision_bounds, |actor| {
                let b = actor.mc.collision_poly().bound_box();
                [b.min[0], b.min[1], b.max[0], b.max[1]]
            })))
        }
        "collisionBody" | "collisionPoly" => {
            let frame = host.frame(id)?;
            let offset = if name == "collisionBody" {
                frame.transform.position
            } else {
                Vec2::new(0.0, 0.0)
            };
            if let Some(actor) = frame.movement_runtime.actor.as_ref() {
                let mut poly = actor.mc.collision_poly().clone();
                if name == "collisionBody" { poly.rotate(actor.mc.rotation); }
                poly.translate([offset.x, offset.y]);
                return Ok(json!(poly.vertexes));
            }
            let points = frame
                .movement
                .polygon
                .iter()
                .map(|vertex| json!([vertex.x + offset.x, vertex.y + offset.y]))
                .collect::<Vec<_>>();
            Ok(json!(points))
        }
        "collisionBoundBox" => {
            let frame = host.frame(id)?;
            let b = frame.movement_runtime.collision_bounds;
            Ok(json!([
                frame.transform.position.x + b[0],
                frame.transform.position.y + b[1],
                frame.transform.position.x + b[2],
                frame.transform.position.y + b[3]
            ]))
        }
        "localBoundBox" => Ok(json!(host.frame(id)?.movement_runtime.collision_bounds)),
        "position" => Ok(vec_json(host.frame(id)?.transform.position)),
        "xPosition" => Ok(json!(host.frame(id)?.transform.position.x)),
        "yPosition" => Ok(json!(host.frame(id)?.transform.position.y)),
        "velocity" => Ok(vec_json(host.frame(id)?.transform.velocity)),
        "xVelocity" => Ok(json!(host.frame(id)?.transform.velocity.x)),
        "yVelocity" => Ok(json!(host.frame(id)?.transform.velocity.y)),
        "isColliding" => Ok(json!(host.frame(id)?.movement_runtime.colliding)),
        "isNullColliding" => Ok(json!(host.frame(id)?.movement_runtime.null_colliding)),
        "isCollisionStuck" => Ok(json!(host.frame(id)?.movement_runtime.collision_stuck)),
        "liquidPercentage" => Ok(json!(host.frame(id)?.last_liquid_percentage)),
        "onGround" => Ok(json!(host.frame(id)?.movement_runtime.on_ground)),
        "zeroG" => Ok(json!(host.frame(id)?.movement_runtime.zero_g)),
        // ActorMovementController NetElement flags (state after the last
        // master tick, exactly what Vanilla getters return).
        "walking" | "running" | "movingDirection" | "crouching" | "flying" | "falling" | "canJump"
        | "jumping" | "groundMovement" | "liquidMovement" => {
            let frame = host.frame(id)?;
            let Some(a) = frame.movement_runtime.actor.as_deref() else {
                // Before the first physics tick Vanilla's flags are all false
                // and the moving direction is the facing direction.
                return Ok(if name == "movingDirection" { json!(frame.transform.facing) } else { json!(false) });
            };
            Ok(match name {
                "walking" => json!(a.walking),
                "running" => json!(a.running),
                "movingDirection" => json!(a.moving_direction),
                "crouching" => json!(a.crouching),
                "flying" => json!(a.flying),
                "falling" => json!(a.falling),
                "canJump" => json!(a.can_jump),
                "jumping" => json!(a.jumping),
                "groundMovement" => json!(a.ground_movement),
                _ => json!(a.liquid_movement),
            })
        }
        "facingDirection" => Ok(json!(host.frame(id)?.transform.facing)),
        "setPosition" => {
            host.frame_mut(id)?.transform.position = vec2_arg(args, 0)?;
            Ok(JsonValue::Null)
        }
        "setXPosition" => {
            host.frame_mut(id)?.transform.position.x = f32_arg(args, 0)?;
            Ok(JsonValue::Null)
        }
        "setYPosition" => {
            host.frame_mut(id)?.transform.position.y = f32_arg(args, 0)?;
            Ok(JsonValue::Null)
        }
        "translate" => {
            let delta = vec2_arg(args, 0)?;
            let frame = host.frame_mut(id)?;
            frame.transform.position.x += delta.x;
            frame.transform.position.y += delta.y;
            Ok(JsonValue::Null)
        }
        "setVelocity" => {
            host.frame_mut(id)?.transform.velocity = vec2_arg(args, 0)?;
            Ok(JsonValue::Null)
        }
        "setXVelocity" => {
            host.frame_mut(id)?.transform.velocity.x = f32_arg(args, 0)?;
            Ok(JsonValue::Null)
        }
        "setYVelocity" => {
            host.frame_mut(id)?.transform.velocity.y = f32_arg(args, 0)?;
            Ok(JsonValue::Null)
        }
        "addMomentum" => {
            let momentum = vec2_arg(args, 0)?;
            let frame = host.frame_mut(id)?;
            frame.transform.velocity.x += momentum.x / frame.movement_runtime.mass;
            frame.transform.velocity.y += momentum.y / frame.movement_runtime.mass;
            Ok(JsonValue::Null)
        }
        "accelerate" => {
            let a = vec2_arg(args, 0)?;
            let frame = host.frame_mut(id)?;
            frame.transform.velocity.x += a.x * WORLD_TIMESTEP;
            frame.transform.velocity.y += a.y * WORLD_TIMESTEP;
            Ok(JsonValue::Null)
        }
        "force" => {
            let f = vec2_arg(args, 0)?;
            let frame = host.frame_mut(id)?;
            let scale = WORLD_TIMESTEP / frame.movement_runtime.mass;
            frame.transform.velocity.x += f.x * scale;
            frame.transform.velocity.y += f.y * scale;
            Ok(JsonValue::Null)
        }
        "approachVelocity" => {
            let target = vec2_arg(args, 0)?;
            let max_force = f32_arg(args, 1)?;
            let frame = host.frame_mut(id)?;
            let max_delta = max_force / frame.movement_runtime.mass * WORLD_TIMESTEP;
            let dx = target.x - frame.transform.velocity.x;
            let dy = target.y - frame.transform.velocity.y;
            let mag = (dx * dx + dy * dy).sqrt();
            if mag > 0.0 {
                let scale = (max_delta.min(mag)) / mag;
                frame.transform.velocity.x += dx * scale;
                frame.transform.velocity.y += dy * scale;
            }
            Ok(JsonValue::Null)
        }
        "approachXVelocity" => {
            let target = f32_arg(args, 0)?;
            let max_force = f32_arg(args, 1)?;
            let frame = host.frame_mut(id)?;
            let max_delta = max_force / frame.movement_runtime.mass * WORLD_TIMESTEP;
            frame.transform.velocity.x = approach(frame.transform.velocity.x, target, max_delta);
            Ok(JsonValue::Null)
        }
        // MovementController::approachVelocityAlongAngle.
        "approachVelocityAlongAngle" => {
            let (angle, target, max_force) = (f32_arg(args, 0)?, f32_arg(args, 1)?, f32_arg(args, 2)?);
            let positive_only = bool_arg_default(args, 3, false)?;
            let frame = host.frame_mut(id)?;
            let axis = Vec2::new(angle.cos(), angle.sin());
            let along = frame.transform.velocity.x * axis.x + frame.transform.velocity.y * axis.y;
            let diff = target - along;
            if diff != 0.0 && !(positive_only && diff < 0.0) {
                let max_delta = max_force / frame.movement_runtime.mass * WORLD_TIMESTEP;
                let step = diff.signum() * diff.abs().min(max_delta.max(0.0));
                frame.transform.velocity.x += axis.x * step;
                frame.transform.velocity.y += axis.y * step;
            }
            Ok(JsonValue::Null)
        }
        "approachYVelocity" => {
            let target = f32_arg(args, 0)?;
            let max_force = f32_arg(args, 1)?;
            let frame = host.frame_mut(id)?;
            let max_delta = max_force / frame.movement_runtime.mass * WORLD_TIMESTEP;
            frame.transform.velocity.y = approach(frame.transform.velocity.y, target, max_delta);
            Ok(JsonValue::Null)
        }
        "atWorldLimit" => {
            let top = bool_arg(args, 0)?;
            let frame = host.frame(id)?;
            Ok(json!(if top {
                frame.transform.position.y >= frame.world.geometry.height() as f32 - 1.0
            } else {
                frame.transform.position.y <= 0.0
            }))
        }
        "controlAcceleration" => {
            let a = vec2_arg(args, 0)?;
            let slot = &mut host.context_mut(id)?.controls.acceleration;
            let previous = slot.unwrap_or(Vec2::new(0.0, 0.0));
            *slot = Some(Vec2::new(previous.x + a.x, previous.y + a.y));
            Ok(JsonValue::Null)
        }
        "controlForce" => {
            let f = vec2_arg(args, 0)?;
            let slot = &mut host.context_mut(id)?.controls.force;
            let previous = slot.unwrap_or(Vec2::new(0.0, 0.0));
            *slot = Some(Vec2::new(previous.x + f.x, previous.y + f.y));
            Ok(JsonValue::Null)
        }
        "controlApproachVelocity" => {
            host.context_mut(id)?.controls.approach_velocity =
                Some((vec2_arg(args, 0)?, nonnegative_arg(args, 1)?));
            Ok(JsonValue::Null)
        }
        "controlApproachXVelocity" => {
            let (target, force) = (f32_arg(args, 0)?, nonnegative_arg(args, 1)?);
            let controls = &mut host.context_mut(id)?.controls;
            controls.approach_axis_velocity = Some((false, target, force));
            controls.approach_along_angle = Some((0.0, target, force, false));
            Ok(JsonValue::Null)
        }
        "controlApproachYVelocity" => {
            let (target, force) = (f32_arg(args, 0)?, nonnegative_arg(args, 1)?);
            let controls = &mut host.context_mut(id)?.controls;
            controls.approach_axis_velocity = Some((true, target, force));
            controls.approach_along_angle = Some((std::f32::consts::PI / 2.0, target, force, false));
            Ok(JsonValue::Null)
        }
        "controlApproachVelocityAlongAngle" => {
            let angle = f32_arg(args, 0)?;
            let target = f32_arg(args, 1)?;
            let force = nonnegative_arg(args, 2)?;
            let positive_only = bool_arg_default(args, 3, false)?;
            host.context_mut(id)?.controls.approach_along_angle = Some((angle, target, force, positive_only));
            Ok(JsonValue::Null)
        }
        "controlRotation" => {
            host.context_mut(id)?.controls.rotation += f32_arg(args, 0)?;
            Ok(JsonValue::Null)
        }
        // LuaActorMovementComponent setRotation / rotate -> MovementController::setRotation.
        "setRotation" | "rotate" => {
            let angle = f32_arg(args, 0)?;
            let frame = host.frame_mut(id)?;
            let position = [frame.transform.position.x, frame.transform.position.y];
            let velocity = [frame.transform.velocity.x, frame.transform.velocity.y];
            let facing = frame.transform.facing;
            let movement = frame.movement.clone();
            let amc = frame.movement_runtime.ensure_actor(&movement, position, velocity, facing)?;
            // MovementController::rotate(rate): rotation += rate * timestep.
            if name == "rotate" { amc.mc.rotate(angle, WORLD_TIMESTEP); } else { amc.mc.set_rotation(angle); }
            Ok(JsonValue::Null)
        }
        // ActorMovementController::applyParameters: updateParameters(m_baseParameters.merge(p)).
        // resetParameters: resetBaseParameters() = sensibleDefaults().merge({}).
        "applyParameters" | "resetParameters" => {
            let merged = if name == "applyParameters" {
                let overlay = args.first().context("applyParameters requires an object")?;
                if !overlay.is_object() { bail!("applyParameters requires an object"); }
                let context = host.context(id)?;
                let base = match context.base_movement.as_ref() {
                    Some(base) => base.parameters.clone(),
                    None => host.frame(id)?.movement.parameters.clone(),
                };
                crate::entity::movement::merge_actor_movement_parameters(&base, overlay)?
            } else {
                host.root.as_ref().context("resetParameters requires the Rust root")?
                    .entities().default_actor_movement().clone()
            };
            let profile = ActorMovementProfile::from_merged_config(&merged)?;
            host.context_mut(id)?.base_movement = Some(profile.clone());
            let frame = host.frame_mut(id)?;
            frame.movement_runtime.mass = profile.movement.mass;
            frame.movement_runtime.collision_bounds = profile.collision_bounds;
            frame.movement = profile;
            Ok(JsonValue::Null)
        }
        // LuaActorMovementComponent::controlModifiers: combined per call.
        "controlModifiers" => {
            let modifiers = crate::entity::physics::ActorMovementModifiers::from_json(
                args.first().unwrap_or(&JsonValue::Null))?;
            let controls = &mut host.context_mut(id)?.controls;
            controls.modifiers = Some(controls.modifiers.unwrap_or_default().combine(&modifiers));
            Ok(JsonValue::Null)
        }
        "controlParameters" => {
            let overlay = args
                .first()
                .context("controlParameters requires an object")?;
            if !overlay.is_object() {
                bail!("controlParameters requires an object");
            }
            let context = host.context(id)?;
            let base = context
                .controls
                .parameters
                .as_deref()
                .or(context.base_movement.as_ref())
                .context("movement controls require an entity frame")?;
            let merged = crate::entity::movement::merge_actor_movement_parameters(
                &base.parameters,
                overlay,
            )?;
            let profile = ActorMovementProfile::from_merged_config(&merged)?;
            // LuaActorMovementComponent::m_controlParameters (merged overlay).
            let overlay = crate::entity::physics::ActorMovementParameters::from_json(overlay)?;
            let controls = &mut host.context_mut(id)?.controls;
            controls.parameters = Some(Arc::new(profile));
            controls.vanilla_parameters = Some(controls.vanilla_parameters.take().unwrap_or_default().merge(&overlay));
            Ok(JsonValue::Null)
        }
        "controlMove" => {
            let direction = direction_arg(args, 0)?;
            let run = bool_arg_default(args, 1, true)?;
            let controls = &mut host.context_mut(id)?.controls;
            if direction != 0 {
                controls.move_direction = direction;
                controls.run = run;
            }
            Ok(JsonValue::Null)
        }
        "controlFace" => {
            let direction = direction_arg(args, 0)?;
            if direction != 0 {
                host.context_mut(id)?.controls.face_direction = Some(direction);
            }
            Ok(JsonValue::Null)
        }
        "controlDown" => {
            host.context_mut(id)?.controls.down = bool_arg_default(args, 0, true)?;
            Ok(JsonValue::Null)
        }
        "controlCrouch" => {
            host.context_mut(id)?.controls.crouch = bool_arg_default(args, 0, true)?;
            Ok(JsonValue::Null)
        }
        // `m_controlJump = arg` (Maybe<bool>): any call jumps, the argument
        // is ActorMovementController's jumpEvenIfUnable.
        "controlJump" => {
            let anyway = bool_arg_default(args, 0, false)?;
            let controls = &mut host.context_mut(id)?.controls;
            controls.jump = true;
            controls.jump_anyway = anyway;
            Ok(JsonValue::Null)
        }
        "controlHoldJump" => {
            host.context_mut(id)?.controls.hold_jump = true;
            Ok(JsonValue::Null)
        }
        "controlFly" => {
            host.context_mut(id)?.controls.fly = Some(vec2_arg(args, 0)?);
            Ok(JsonValue::Null)
        }
        "autoClearControls" => Ok(json!(host.context(id)?.controls.auto_clear)),
        "setAutoClearControls" => {
            host.context_mut(id)?.controls.auto_clear = bool_arg(args, 0)?;
            Ok(JsonValue::Null)
        }
        "clearControls" => {
            host.context_mut(id)?.controls.clear();
            Ok(JsonValue::Null)
        }
        _ => bail!("unsupported mcontroller callback {name}"),
    }
}

/// `LuaActorMovementComponent::performControls`: push one script
/// component's held controls into the entity's ActorMovementController.
/// Called every tick for the entity script and for every status script,
/// whether or not the script updated this tick (Vanilla `update()` always
/// ends with performControls).
pub(crate) fn perform_controls(
    entity: &mut ServerEntity,
    held: &HeldMovementControls,
    base: Option<&ActorMovementProfile>,
) -> Result<()> {
    let position = [entity.transform.position.x, entity.transform.position.y];
    let velocity = [entity.transform.velocity.x, entity.transform.velocity.y];
    let facing = entity.transform.facing;
    let explicit_base = base.is_some();
    let base = base.unwrap_or(&entity.movement);
    let runtime = &mut entity.movement_runtime;
    runtime.ensure_actor(base, position, velocity, facing)?;
    if explicit_base {
        runtime.set_actor_base(base)?;
    }
    let amc = runtime.actor.as_mut().expect("ensure_actor created the controller");
    let on_ground = amc.mc.on_ground;
    let c = &mut amc.controls;
    c.rotation_rate += held.rotation;
    if let Some(a) = held.acceleration { c.acceleration = [c.acceleration[0] + a.x, c.acceleration[1] + a.y]; }
    if let Some(f) = held.force { c.force = [c.force[0] + f.x, c.force[1] + f.y]; }
    if let Some((target, force)) = held.approach_velocity { c.approach_velocities.push(([target.x, target.y], force)); }
    if let Some(along) = held.approach_along_angle { c.approach_velocity_along_angles.push(along); }
    if let Some(parameters) = held.vanilla_parameters.as_ref() { c.control_parameters(parameters); }
    if let Some(modifiers) = held.modifiers.as_ref() { c.control_modifiers(modifiers); }
    if held.move_direction != 0 { c.control_move(held.move_direction, held.run); }
    if let Some(face) = held.face_direction { c.face = Some(face); }
    if held.down { c.down = true; }
    if held.crouch { c.crouch = true; }
    if held.jump { c.control_jump(held.jump_anyway); }
    if held.hold_jump && !on_ground { c.control_jump(false); }
    if let Some(fly) = held.fly { c.fly = Some([fly.x, fly.y]); }
    Ok(())
}

/// World view for the platformer pathfinder over the live tile view.
struct TilePathWorld<'a> {
    tiles: &'a mut dyn crate::gameplay_lua::GameplayTileView,
    geometry: crate::game::WorldGeometry,
    gravity: f32,
}

impl crate::entity::pathing::PathWorld for TilePathWorld<'_> {
    fn geometry(&self) -> crate::game::WorldGeometry { self.geometry }
    fn tile(&mut self, x: i32, y: i32) -> Result<(u8, Option<(u8, f32)>)> {
        let (tile, liquid) = view_tile(&mut *self.tiles, x, y)?;
        Ok((tile.collision, liquid.filter(|liquid| liquid.liquid_id != 0).map(|liquid| (liquid.liquid_id, liquid.level))))
    }
    // WorldServer::gravity samples Vec2I::round(pos).
    fn gravity(&mut self, position: Vec2<f32>) -> Result<f32> {
        let (tile, _) = view_tile(&mut *self.tiles, position.x.round() as i32, position.y.round() as i32)?;
        Ok(self.tiles.dungeon_gravity(tile.dungeon_id).unwrap_or(self.gravity))
    }
}

fn movement_inputs(cache: &mut Option<(usize, Arc<crate::entity::pathing::MovementInputs>)>, parameters: &Arc<JsonValue>)
    -> Result<Arc<crate::entity::pathing::MovementInputs>> {
    let key = Arc::as_ptr(parameters) as usize;
    if let Some((cached, inputs)) = cache.as_ref() {
        if *cached == key { return Ok(inputs.clone()); }
    }
    let inputs = Arc::new(crate::entity::pathing::MovementInputs::from_parameters(parameters)?);
    *cache = Some((key, inputs.clone()));
    Ok(inputs)
}

fn live_tiles(host: &HostState, what: &str) -> Result<&'static mut dyn crate::gameplay_lua::GameplayTileView> {
    let pointer = host.tiles.0.with_context(|| format!("{what} is only available while an entity script is executing"))?;
    // SAFETY: installed by TileViewGuard for this synchronous tick (see TileViewSlot).
    Ok(unsafe { &mut *pointer })
}

/// ActorMovementController::pathMove.
fn amc_path_move(
    path: &mut PathState,
    world: &mut TilePathWorld,
    actor: &mut crate::entity::pathing::PathActor,
    position: Vec2<f32>,
    parameters: Option<crate::entity::pathing::Parameters>,
) -> Result<Option<(Vec2<f32>, bool)>> {
    let controller = path.controller.get_or_insert_with(Default::default);
    if controller.target_position().is_none() || parameters.as_ref().is_some_and(|p| *p != controller.parameters) {
        if let Some(parameters) = parameters { controller.parameters = parameters; }
        path.amc_result = controller.find_path(world, actor, position)?.map(|result| (position, result));
    }
    controller.find_path(world, actor, position)?;
    if path.amc_result.is_some() { controller.reset(); }
    Ok(path.amc_result.take())
}

/// PathFinder userdata methods `explore(maxExplore)` and `result()`
/// (LuaUserDataMethods<PlatformerAStar::PathFinder>).
fn dispatch_path_finder(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    let handle = args.first().and_then(JsonValue::as_u64).context("PathFinder handle")?;
    let index = host.context(id)?.path.finders.iter().position(|(h, _)| *h == handle)
        .context("PathFinder is no longer alive")?;
    if name == "__pathFinderResult" {
        let finder = &host.context(id)?.path.finders[index].1;
        return Ok(finder.result().map(|edges| JsonValue::Array(edges.iter().map(|edge| edge.to_json()).collect())).unwrap_or(JsonValue::Null));
    }
    let max_explore = match args.get(1) {
        None | Some(JsonValue::Null) => None,
        Some(value) => Some(value.as_f64().context("PathFinder:explore expects a number")?.max(0.0) as u32),
    };
    let tiles = live_tiles(host, "PathFinder:explore")?;
    let (geometry, gravity) = { let world = &host.frame(id)?.world; (world.geometry, world.world_gravity) };
    let mut world = TilePathWorld { tiles, geometry, gravity };
    let finder = &mut host.context_mut(id)?.path.finders[index].1;
    Ok(finder.explore(&mut world, max_explore)?.map(JsonValue::Bool).unwrap_or(JsonValue::Null))
}

/// `mcontroller.controlPathMove` / `mcontroller.pathfinding`
/// (LuaActorMovementComponent + ActorMovementController::pathMove).
fn dispatch_path(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    if name == "pathfinding" {
        return Ok(json!(host.context(id)?.path.controller.as_ref().is_some_and(|c| c.pathfinding())));
    }
    let position = vec2_arg(args, 0)?;
    let run = args.get(1).and_then(JsonValue::as_bool).unwrap_or(false);
    let parameters = match args.get(2) {
        None | Some(JsonValue::Null) => None,
        Some(value) => Some(crate::entity::pathing::Parameters::from_json(value)?),
    };
    {
        let context = host.context_mut(id)?;
        if let Some((target, result)) = context.path.lua_result {
            if target == position {
                context.path.lua_result = None;
                return Ok(json!(result));
            }
        }
        context.path.lua_result = None;
    }
    let tiles = live_tiles(host, "mcontroller.controlPathMove")?;
    let mut path = std::mem::take(&mut host.context_mut(id)?.path);
    let base_parameters = host.context(id)?.base_movement.as_ref().map(|m| m.parameters.clone());
    let result = (|| -> Result<Option<(Vec2<f32>, bool)>> {
        let frame = host.frame_mut(id)?;
        let base = movement_inputs(&mut path.inputs, base_parameters.as_ref().unwrap_or(&frame.movement.parameters))?;
        let active = crate::entity::pathing::MovementInputs::from_parameters(&frame.movement.parameters)?;
        let mut world = TilePathWorld { tiles, geometry: frame.world.geometry, gravity: frame.world.world_gravity };
        let mut actor_position = frame.transform.position;
        let mut actor_velocity = frame.transform.velocity;
        let mut actor = crate::entity::pathing::PathActor {
            position: &mut actor_position,
            velocity: &mut actor_velocity,
            on_ground: frame.movement_runtime.on_ground,
            liquid_movement: frame.last_liquid_percentage >= frame.movement.minimum_liquid_percentage,
            mass: frame.movement.movement.mass,
            base: &base,
            active: &active,
        };
        amc_path_move(&mut path, &mut world, &mut actor, position, parameters)
    })();
    host.context_mut(id)?.path = path;
    let result = result?;
    if result.is_none() {
        host.context_mut(id)?.controls.path_move = Some((position, run));
    }
    Ok(result.map(|(_, value)| json!(value)).unwrap_or(JsonValue::Null))
}

/// Per-tick path movement: LuaActorMovementComponent::performControls
/// (controlPathMove) then ActorMovementController::tickMaster's path branch.
/// Returns true when the PathController moved the actor (physics skipped).
fn path_tick(host: &mut HostState, context_id: u64, entity: &mut ServerEntity, world_snapshot: &GameplayWorldSnapshot, dt: f32) -> Result<bool> {
    let (control, control_face, other_controls) = {
        let controls = &host.context(context_id)?.controls;
        (controls.path_move, controls.face_direction, controls.move_direction != 0 || controls.crouch || controls.down || controls.jump
            || controls.fly.is_some() || controls.approach_velocity.is_some() || controls.approach_axis_velocity.is_some())
    };
    let has_controller = host.context(context_id)?.path.controller.is_some();
    if control.is_none() && !has_controller { return Ok(false); }
    let Some(pointer) = host.tiles.0 else { return Ok(false) };
    // SAFETY: installed by TileViewGuard for this synchronous tick (see TileViewSlot).
    let tiles: &mut dyn crate::gameplay_lua::GameplayTileView = unsafe { &mut *pointer };
    let base_parameters = host.context(context_id)?.base_movement.as_ref().map(|m| m.parameters.clone())
        .unwrap_or_else(|| entity.movement.parameters.clone());
    let mut path = std::mem::take(&mut host.context_mut(context_id)?.path);
    let outcome = (|| -> Result<bool> {
        let base = movement_inputs(&mut path.inputs, &base_parameters)?;
        let active = crate::entity::pathing::MovementInputs::from_parameters(&entity.movement.parameters)?;
        let mut world = TilePathWorld { tiles, geometry: world_snapshot.geometry, gravity: world_snapshot.world_gravity };
        let in_liquid = entity.last_liquid_percentage >= entity.movement.minimum_liquid_percentage;
        let mut position = entity.transform.position;
        let mut velocity = entity.transform.velocity;
        let mut actor = crate::entity::pathing::PathActor {
            position: &mut position, velocity: &mut velocity, on_ground: entity.movement_runtime.on_ground,
            liquid_movement: in_liquid, mass: entity.movement.movement.mass, base: &base, active: &active,
        };
        // performControls: m_pathMoveResult = controlPathMove(target, run).
        let mut amc_control = None;
        if let Some((target, run)) = control {
            if path.lua_result.is_none() {
                let result = amc_path_move(&mut path, &mut world, &mut actor, target, None)?;
                if result.is_none() { amc_control = Some((target, run)); }
                path.lua_result = result;
            }
        }
        // tickMaster: other movement controls override pathing.
        if other_controls { amc_control = None; }
        let Some((target, run)) = amc_control.filter(|_| path.amc_result.is_none()) else {
            if amc_control.is_none() { path.controller = None; }
            return Ok(false);
        };
        let controller = path.controller.get_or_insert_with(Default::default);
        if controller.pathfinding() {
            path.amc_result = controller.find_path(&mut world, &mut actor, target)?.map(|r| (target, r));
            return Ok(false);
        }
        path.amc_result = controller.move_on_path(&mut world, &mut actor, run, dt)?.map(|r| (target, r));
        let action = controller.cur_action();
        let facing = controller.facing();
        drop(actor);
        entity.transform.position = position;
        entity.transform.velocity = velocity;
        // The flags follow in `ActorMovementController::tick_path_moved`.
        entity.movement_runtime.path_moved = Some(crate::entity::physics::PathMove { action, run, facing, face: control_face });
        entity.mark_dirty();
        Ok(true)
    })();
    host.context_mut(context_id)?.path = path;
    outcome
}

fn dispatch_effect(
    host: &mut HostState,
    id: u64,
    name: &str,
    args: &[JsonValue],
) -> Result<JsonValue> {
    let effect_name = host
        .context(id)?
        .effect_name
        .clone()
        .context("effect callback requires unique effect context")?;
    if name == "getParameter" {
        return dispatch_config(host, id, "getParameter", args);
    }
    let frame = host.frame_mut(id)?;
    match name {
        "addStatModifierGroup" => {
            let modifiers = array_arg(args, 0)?
                .iter()
                .map(crate::entity::status::StatModifier::from_json)
                .collect::<Result<Vec<_>>>()?;
            return Ok(json!(
                frame
                    .status
                    .effect_add_modifier_group(&effect_name, modifiers)?
            ));
        }
        "setStatModifierGroup" => {
            let modifiers = array_arg(args, 1)?
                .iter()
                .map(crate::entity::status::StatModifier::from_json)
                .collect::<Result<Vec<_>>>()?;
            frame
                .status
                .effect_set_modifier_group(&effect_name, u32_arg(args, 0)?, modifiers)?;
        }
        "removeStatModifierGroup" => frame
            .status
            .effect_remove_modifier_group(&effect_name, u32_arg(args, 0)?)?,
        _ => {
            let effect = frame
                .status
                .unique_effect_mut(&effect_name)
                .context("effect is no longer active")?;
            match name {
                "name" => return Ok(json!(effect.definition.name.as_ref())),
                "setDuration" => {
                    let seconds = f32_arg(args, 0)?;
                    if let Some(duration) = effect.duration.as_mut() {
                        *duration = seconds;
                    }
                }
                "setToolUsageSuppressed" => effect.tool_usage_suppressed = bool_arg(args, 0)?,
                "duration" => return Ok(json!(effect.duration)),
                "sourceEntity" => {
                    return Ok(match effect.source_entity_id {
                        Some(0) => JsonValue::Null,
                        Some(id) => json!(id),
                        None => json!(frame.entity_id),
                    });
                }
                "modifyDuration" => {
                    if let Some(duration) = effect.duration.as_mut() {
                        let next = *duration + f32_arg(args, 0)?;
                        if !next.is_finite() {
                            bail!("effect duration overflow");
                        }
                        *duration = next;
                    }
                }
                "expire" => {
                    if let Some(duration) = effect.duration.as_mut() {
                        *duration = 0.0;
                    }
                }
                "setParentDirectives" => {
                    effect.parent_directives = args
                        .first()
                        .and_then(JsonValue::as_str)
                        .unwrap_or("")
                        .to_owned()
                }
                _ => bail!("unsupported effect callback {name}"),
            }
        }
    }
    Ok(JsonValue::Null)
}

fn dispatch_status(
    host: &mut HostState,
    id: u64,
    name: &str,
    args: &[JsonValue],
) -> Result<JsonValue> {
    if host.frame(id)?.admin_protected {
        if name=="__adminProtected" {return Ok(json!(true));}
        if matches!(name,"setResource"|"modifyResource"|"setResourcePercentage"|"modifyResourcePercentage"|"consumeResource"|"overConsumeResource") {
            let resource=&*string_arg(args,0)?;
            if matches!(resource,"health"|"energy"|"food"|"breath") {
                let value=f32_arg(args,1)?;
                let stats=&host.frame(id)?.status.stats;
                let current=stats.resource(resource);
                let blocked=match name {
                    "setResource"=>value<current,
                    "setResourcePercentage"=>value<stats.resource_percentage(resource)?.unwrap_or(0.0),
                    "consumeResource"|"overConsumeResource"=>{if value<0.0 {bail!("negative resource consumption");}return Ok(json!(true));},
                    _=>value<0.0,
                };
                if blocked {return Ok(json!(current));}
            }
        }
    }
    match name {
        "__adminProtected" => Ok(json!(false)),
        // DamageRequest(Json) and back: the script gets every field.
        "__damageRequest" => Ok(crate::network::protocol::DamageRequest::from_gameplay_json(args.first().unwrap_or(&JsonValue::Null))?.to_gameplay_json()),
        "__recordSelfDamage" => {
            let target = host.frame(id)?.entity_id;
            let values = array_arg(args, 0)?;
            let mut parsed = Vec::new();
            for value in values {
                let n = crate::network::protocol::DamageNotification::from_gameplay_json(value)?;
                if n.target_entity_id != target { bail!("self damage notification belongs to another entity"); }
                parsed.push(n);
            }
            let status = &mut host.frame_mut(id)?.status;
            for n in parsed {
                // Matches original applyDamageRequest + applySelfDamageRequest observer updates.
                status.damage_taken.add(n.to_gameplay_json());
                status.damage_taken.add(n.to_gameplay_json());
                if status.self_damage_notifications.len() >= 256 { bail!("self damage notification budget exceeded"); }
                status.self_damage_notifications.push(n);
            }
            Ok(JsonValue::Null)
        }
        "damageTakenSince" | "inflictedHitsSince" | "inflictedDamageSince" => {
            let since = args.first().and_then(json_integer).and_then(|value| u64::try_from(value).ok()).unwrap_or(0);
            let status = &host.frame(id)?.status;
            Ok(match name { "damageTakenSince" => status.damage_taken.query(since),
                "inflictedHitsSince" => status.inflicted_hits.query(since), _ => status.inflicted_damage.query(since) })
        }
        "primaryDirectives" => Ok(json!(host.frame(id)?.status.primary_directives)),
        "setPrimaryDirectives" => { host.frame_mut(id)?.status.primary_directives =
            args.first().and_then(JsonValue::as_str).unwrap_or("").to_owned(); Ok(JsonValue::Null) }

        "stat" => Ok(json!(
            host.frame(id)?.status.stats.stat(&*string_arg(args, 0)?)
        )),
        "statPositive" => Ok(json!(
            host.frame(id)?
                .status
                .stats
                .stat_positive(&*string_arg(args, 0)?)
        )),
        "resourceNames" => Ok(JsonValue::Array(
            host.frame(id)?
                .status
                .stats
                .resource_names()
                .map(|name| json!(name))
                .collect(),
        )),
        "isResource" => Ok(json!(
            host.frame(id)?
                .status
                .stats
                .is_resource(&*string_arg(args, 0)?)
        )),
        "resource" => Ok(json!(
            host.frame(id)?.status.stats.resource(&*string_arg(args, 0)?)
        )),
        "resourcePositive" => Ok(json!(
            host.frame(id)?
                .status
                .stats
                .resource_positive(&*string_arg(args, 0)?)
        )),
        "setResource" => {
            host.frame_mut(id)?.status.stats.set_resource(&*string_arg(args, 0)?, f32_arg(args, 1)?)?;
            Ok(JsonValue::Null)
        }
        "modifyResource" => {
            host.frame_mut(id)?.status.stats.modify_resource(&*string_arg(args, 0)?, f32_arg(args, 1)?)?;
            Ok(JsonValue::Null)
        }
        "giveResource" => Ok(json!(
            host.frame_mut(id)?
                .status
                .stats
                .give_resource(&*string_arg(args, 0)?, f32_arg(args, 1)?)?
        )),
        "consumeResource" => {
            Ok(json!(host.frame_mut(id)?.status.stats.consume_resource(
                &*string_arg(args, 0)?,
                f32_arg(args, 1)?
            )?))
        }
        "overConsumeResource" => Ok(json!(
            host.frame_mut(id)?
                .status
                .stats
                .over_consume_resource(&*string_arg(args, 0)?, f32_arg(args, 1)?)?
        )),
        "resourceLocked" => Ok(json!(
            host.frame(id)?
                .status
                .stats
                .resource_locked(&*string_arg(args, 0)?)?
        )),
        "setResourceLocked" => {
            host.frame_mut(id)?
                .status
                .stats
                .set_resource_locked(&*string_arg(args, 0)?, bool_arg(args, 1)?)?;
            Ok(JsonValue::Null)
        }
        "resourceMax" => Ok(host
            .frame(id)?
            .status
            .stats
            .resource_max(&*string_arg(args, 0)?)?
            .map(JsonValue::from)
            .unwrap_or(JsonValue::Null)),
        "resourcePercentage" => Ok(host
            .frame(id)?
            .status
            .stats
            .resource_percentage(&*string_arg(args, 0)?)?
            .map(JsonValue::from)
            .unwrap_or(JsonValue::Null)),
        "setResourcePercentage" => Ok(json!(
            host.frame_mut(id)?
                .status
                .stats
                .set_resource_percentage(&*string_arg(args, 0)?, f32_arg(args, 1)?)?
        )),
        "modifyResourcePercentage" => Ok(json!(
            host.frame_mut(id)?
                .status
                .stats
                .modify_resource_percentage(&*string_arg(args, 0)?, f32_arg(args, 1)?)?
        )),
        "resetResource" => {
            host.frame_mut(id)?
                .status
                .stats
                .reset_resource(&*string_arg(args, 0)?)?;
            Ok(JsonValue::Null)
        }
        "resetAllResources" => {
            host.frame_mut(id)?.status.stats.reset_all_resources()?;
            Ok(JsonValue::Null)
        }
        "statusProperty" => {
            let key = &*string_arg(args, 0)?;
            let default = args.get(1).cloned().unwrap_or(JsonValue::Null);
            Ok(host.frame(id)?.status.status_property(key, default))
        }
        "setStatusProperty" => {
            let key = string_arg(args, 0)?.into_owned();
            let value = args.get(1).cloned().unwrap_or(JsonValue::Null);
            host.frame_mut(id)?.status.set_status_property(key, value);
            Ok(JsonValue::Null)
        }
        "getPersistentEffects" => Ok(host.frame(id)?.status.get_persistent_effects(&*string_arg(args, 0)?)
            .iter().map(PersistentStatusEffect::to_json).collect()),
        "clearPersistentEffects" => {
            let category = string_arg(args, 0)?.into_owned();
            let db = host.status_effects.clone();
            host.frame_mut(id)?.status.set_persistent_effects(
                db.as_ref(),
                &category,
                Vec::new(),
            )?;
            Ok(JsonValue::Null)
        }
        "clearAllPersistentEffects" => {
            let db = host.status_effects.clone();
            host.frame_mut(id)?
                .status
                .clear_all_persistent_effects(db.as_ref())?;
            Ok(JsonValue::Null)
        }
        "addPersistentEffect" => {
            let category = string_arg(args, 0)?.into_owned();
            let effect = PersistentStatusEffect::from_json(
                args.get(1).context("addPersistentEffect requires effect")?,
            )?;
            let db = host.status_effects.clone();
            host.frame_mut(id)?
                .status
                .add_persistent_effects(db.as_ref(), &category, [effect])?;
            Ok(JsonValue::Null)
        }
        "addPersistentEffects" => {
            let category = string_arg(args, 0)?.into_owned();
            let effects = array_arg(args, 1)?
                .iter()
                .map(PersistentStatusEffect::from_json)
                .collect::<Result<Vec<_>>>()?;
            let db = host.status_effects.clone();
            host.frame_mut(id)?
                .status
                .add_persistent_effects(db.as_ref(), &category, effects)?;
            Ok(JsonValue::Null)
        }
        "setPersistentEffects" => {
            let category = string_arg(args, 0)?.into_owned();
            let effects = array_arg(args, 1)?
                .iter()
                .map(PersistentStatusEffect::from_json)
                .collect::<Result<Vec<_>>>()?;
            let db = host.status_effects.clone();
            host.frame_mut(id)?
                .status
                .set_persistent_effects(db.as_ref(), &category, effects)?;
            Ok(JsonValue::Null)
        }
        "addEphemeralEffect" => {
            let (effect, source) = ephemeral_effect_arguments(args)?;
            let db = host.status_effects.clone();
            host.frame_mut(id)?
                .status
                .add_ephemeral_effect(db.as_ref(), effect, source)?;
            Ok(JsonValue::Null)
        }
        "addEphemeralEffects" => {
            let effects = array_arg(args, 0)?
                .iter()
                .map(EphemeralStatusEffect::from_json)
                .collect::<Result<Vec<_>>>()?;
            let source = optional_i32_arg(args, 1)?;
            let db = host.status_effects.clone();
            for effect in effects {
                host.frame_mut(id)?
                    .status
                    .add_ephemeral_effect(db.as_ref(), effect, source)?;
            }
            Ok(JsonValue::Null)
        }
        "removeEphemeralEffect" => {
            host.frame_mut(id)?.status.remove_ephemeral_effect(&*string_arg(args, 0)?);
            Ok(JsonValue::Null)
        }
        "clearEphemeralEffects" => {
            host.frame_mut(id)?.status.clear_ephemeral_effects();
            Ok(JsonValue::Null)
        }
        "uniqueStatusEffectActive" => Ok(json!(
            host.frame(id)?
                .status
                .unique_status_effect_active(&*string_arg(args, 0)?)
        )),
        "activeUniqueStatusEffectSummary" => Ok(serde_json::to_value(
            host.frame(id)?.status.active_unique_effect_summary(),
        )?),
        _ => bail!("unsupported status callback {name}"),
    }
}

fn dispatch_world(
    host: &mut HostState,
    id: u64,
    name: &str,
    args: &[JsonValue],
) -> Result<JsonValue> {
    host.refresh_pending_snapshot()?;
    host.refresh_own_snapshot(name, args)?;
    if let Some(result) = dispatch_world_tiles(host, id, name, args) {
        return result;
    }
    if let Some(result) = world_objects::dispatch_world_objects(host, id, name, args) {
        return result;
    }
    if let Some(result) = world_server::dispatch_world_server(host, id, name, args) {
        return result;
    }
    // ServerWorldCallbacks::setUniqueId: Npc, Monster, Object or Stagehand.
    // Scripts normally name themselves (pettether, capturable); other
    // server entities are reached through the lent arena or this tick's spawns.
    if name == "setUniqueId" {
        let target = i32_arg(args, 0)?;
        let unique = Some(string_arg(args, 1)?.into_owned());
        if host.frame(id)?.entity_id == target {
            host.frame_mut(id)?.unique_id = unique;
            return Ok(JsonValue::Null);
        }
        let key = crate::game::EntityId(target);
        if let Some(entity) = host.prepared_spawns.get_mut(&key) {
            entity.unique_id = unique;
            return Ok(JsonValue::Null);
        }
        if let Some(entity) = host.arena_mut().and_then(|arena| arena.get_mut(&key)) {
            entity.unique_id = unique;
            return Ok(JsonValue::Null);
        }
        bail!("world.setUniqueId: no Npc, Monster, Object or Stagehand {target} reachable from this script");
    }
    if name == "spawnItem" || name == "spawnMonster" || name == "spawnProjectile" || name == "spawnNpc" || name == "spawnStagehand" || name == "spawnVehicle" {
        return world_spawn_callback(host, id, name, args);
    }
    // WorldCallbacks::platformerPathStart: an incremental PathFinder the
    // script explores over later updates (the Lua glue wraps the handle).
    if name == "platformerPathStart" {
        let start = vec2_arg(args, 0)?;
        let end = vec2_arg(args, 1)?;
        let movement = crate::entity::pathing::MovementInputs::from_parameters(args.get(2).context("platformerPathStart expects movement parameters")?)?;
        let search = crate::entity::pathing::Parameters::from_json(args.get(3).unwrap_or(&JsonValue::Null))?;
        let tiles = live_tiles(host, "world.platformerPathStart")?;
        let (geometry, gravity) = { let world = &host.frame(id)?.world; (world.geometry, world.world_gravity) };
        let mut world = TilePathWorld { tiles, geometry, gravity };
        let finder = crate::entity::pathing::PathFinder::new(&mut world, start, end, movement, search)?;
        let path = &mut host.context_mut(id)?.path;
        path.next_finder += 1;
        let handle = path.next_finder;
        path.finders.push_back((handle, Box::new(finder)));
        while path.finders.len() > MAX_CONTEXT_PATH_FINDERS { path.finders.pop_front(); }
        return Ok(json!(handle));
    }
    // WorldCallbacks::findPlatformerPath (synchronous full search).
    if name == "findPlatformerPath" {
        let start = vec2_arg(args, 0)?;
        let end = vec2_arg(args, 1)?;
        let movement = crate::entity::pathing::MovementInputs::from_parameters(args.get(2).context("findPlatformerPath expects movement parameters")?)?;
        let search = crate::entity::pathing::Parameters::from_json(args.get(3).unwrap_or(&JsonValue::Null))?;
        let tiles = live_tiles(host, "world.findPlatformerPath")?;
        let (geometry, gravity) = { let world = &host.frame(id)?.world; (world.geometry, world.world_gravity) };
        let mut world = TilePathWorld { tiles, geometry, gravity };
        let path = crate::entity::pathing::find_path(&mut world, start, end, movement, search)?;
        return Ok(path.map(|edges| JsonValue::Array(edges.iter().map(|edge| edge.to_json()).collect())).unwrap_or(JsonValue::Null));
    }
    if name == "setProperty" {
        host.frame(id)?;
        let key = string_arg(args, 0)?.into_owned();
        let value = args.get(1).cloned().unwrap_or(JsonValue::Null);
        host.property_writes.insert(key, value);
        return Ok(JsonValue::Null);
    }
    if name == "getProperty" {
        let key = &*string_arg(args, 0)?;
        if let Some(value) = host.property_writes.get(key) {
            return Ok(value.clone());
        }
    }
    // WorldCallbacks point/line/rect/polyCollision: CollisionGenerator blocks.
    if matches!(name, "pointCollision" | "lineCollision" | "rectCollision" | "polyCollision" | "resolvePolyCollision") {
        let tiles = live_tiles(host, name)?;
        let (geometry, gravity) = { let world = &host.frame(id)?.world; (world.geometry, world.world_gravity) };
        let mut path_world = TilePathWorld { tiles, geometry, gravity };
        let poly_of = |value: &JsonValue| -> Result<Vec<Vec2<f32>>> {
            value.as_array().context("poly must be a list of points")?.iter().map(|p| {
                let a = p.as_array().context("poly point")?;
                Ok(Vec2::new(a.first().and_then(JsonValue::as_f64).context("x")? as f32, a.get(1).and_then(JsonValue::as_f64).context("y")? as f32))
            }).collect()
        };
        return match name {
            "pointCollision" => {
                let set = crate::entity::pathing::collision_set(&collision_set_arg(args, 1)?);
                Ok(json!(crate::entity::pathing::point_collision(&mut path_world, vec2_arg(args, 0)?, set)?))
            }
            "lineCollision" => {
                let set = crate::entity::pathing::collision_set(&collision_set_arg(args, 2)?);
                Ok(match crate::entity::pathing::line_collision_point(&mut path_world, vec2_arg(args, 0)?, vec2_arg(args, 1)?, set)? {
                    // LuaTupleReturn<point, normal>.
                    Some((p, normal)) => json!([[p.x, p.y], normal.map(|n| json!([n.x, n.y]))]),
                    None => JsonValue::Null,
                })
            }
            "resolvePolyCollision" => {
                let poly = poly_of(args.first().context("resolvePolyCollision requires a poly")?)?;
                let maximum = args.get(2).and_then(JsonValue::as_f64).context("resolvePolyCollision maximumCorrection")? as f32;
                let set = crate::entity::pathing::collision_set(&collision_set_arg(args, 3)?);
                Ok(match crate::entity::pathing::resolve_poly_collision(&mut path_world, &poly, vec2_arg(args, 1)?, maximum, set)? {
                    Some(p) => json!([p.x, p.y]),
                    None => JsonValue::Null,
                })
            }
            "rectCollision" => {
                let [x0, y0, x1, y1] = rect_arg(args, 0)?;
                let set = crate::entity::pathing::collision_set(&collision_set_arg(args, 1)?);
                let poly = [Vec2::new(x0, y0), Vec2::new(x1, y0), Vec2::new(x1, y1), Vec2::new(x0, y1)];
                Ok(json!(crate::entity::pathing::poly_collision_set(&mut path_world, &poly, set)?))
            }
            _ => {
                let mut poly = poly_of(args.first().context("polyCollision requires a poly")?)?;
                if let Some(center) = args.get(1).filter(|v| !v.is_null()) {
                    let c = center.as_array().context("polyCollision center")?;
                    let (cx, cy) = (c.first().and_then(JsonValue::as_f64).unwrap_or(0.0) as f32, c.get(1).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32);
                    for p in &mut poly { p.x += cx; p.y += cy; }
                }
                let set = crate::entity::pathing::collision_set(&collision_set_arg(args, 2)?);
                Ok(json!(crate::entity::pathing::poly_collision_set(&mut path_world, &poly, set)?))
            }
        };
    }
    // WorldCallbacks::spawnTreasure: randomized drops of the pool's items.
    if name == "spawnTreasure" {
        let position = vec2_arg(args, 0)?;
        let pool = string_arg(args, 1)?.into_owned();
        let level = f32_arg(args, 2)?;
        let seed = args.get(3).and_then(JsonValue::as_u64).unwrap_or_else(crate::worldgen::random::process_u64);
        let root = host.root.clone().context("spawnTreasure requires assets")?;
        let items = match root.treasure().create_treasure(&pool, level, seed) {
            Ok(items) => items,
            Err(error) => {
                tracing::warn!(%pool, %error, "Could not spawn treasure from pool");
                return Ok(json!([]));
            }
        };
        let mut ids = Vec::new();
        for item in items {
            let entity = crate::entity::model::reserve_server_entity_id()?;
            host.pending_spawns.push(crate::gameplay_lua::ScriptedSpawn::Item {
                id: entity, descriptor: item.descriptor(), position, velocity: None, intangible_time: None,
            });
            ids.push(entity.0);
        }
        return Ok(json!(ids));
    }
    let frame = host.frame(id)?;
    let world = frame.world.as_ref();
    let hand_index = |args: &[JsonValue]| -> Result<usize> {
        match string_arg(args, 1)?.to_ascii_lowercase().as_str() { "primary" => Ok(0), "alt" => Ok(1), other => bail!("Unknown tool hand {other}") }
    };
    match name {
        // WorldCallbacks::polyContains (WorldGeometry wrap).
        "polyContains" => {
            let points = match args.first() {
                Some(JsonValue::Array(points)) if !points.is_empty() => points,
                // An empty Lua table may arrive as a JSON object.
                Some(JsonValue::Array(_)) => return Ok(json!(false)),
                Some(JsonValue::Object(entries)) if entries.is_empty() => return Ok(json!(false)),
                _ => bail!("polyContains requires a poly"),
            };
            let poly = crate::combat::geometry::Poly::new(points.iter().filter_map(|p| {
                let a = p.as_array()?;
                Some(crate::combat::geometry::v(a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32))
            }).collect());
            let p = vec2_arg(args, 1)?;
            let center = poly.center();
            let x = world.geometry.diff_f32(p.x, center.x) + center.x;
            return Ok(json!(poly.contains(crate::combat::geometry::v(x, p.y))));
        }
        "entityHealth" => return Ok(world.entity(i32_arg(args, 0)?).and_then(|e| e.extra.as_ref()?.health).map_or(JsonValue::Null, |h| json!(h))),
        "entityMouthPosition" => return Ok(world.entity(i32_arg(args, 0)?).and_then(|e| e.extra.as_ref()?.mouth_position).map_or(JsonValue::Null, |p| json!([p.x, p.y]))),
        "entityMetaBoundBox" => return Ok(world.entity(i32_arg(args, 0)?).and_then(|e| e.meta_bound_box.or(e.collision_bounds)).map_or(JsonValue::Null, |b| json!(b))),
        "entityTypeName" => return Ok(world.entity(i32_arg(args, 0)?)
            .filter(|e| matches!(e.entity_type, "monster" | "npc" | "object" | "itemDrop" | "vehicle"))
            .and_then(|e| e.archetype.as_deref().map(|a| json!(a))).unwrap_or(JsonValue::Null)),
        // isNpc(entityId, team): an NPC, optionally of that damage team number.
        "isNpc" => {
            let team = args.get(1).and_then(JsonValue::as_i64);
            return Ok(json!(world.entity(i32_arg(args, 0)?).is_some_and(|e| e.entity_type == "npc"
                && team.is_none_or(|t| e.damage_team.is_some_and(|d| i64::from(d.team) == t)))));
        }
        "entityHandItem" | "entityHandItemDescriptor" => {
            let hand = hand_index(args)?;
            let item = world.entity(i32_arg(args, 0)?).and_then(|e| e.extra.as_ref()?.hand_items.as_ref().map(|h| h[hand].clone()))
                .filter(|d| !d.is_null());
            return Ok(match (name, item) {
                ("entityHandItem", Some(d)) => d.get("name").cloned().unwrap_or(JsonValue::Null),
                (_, Some(d)) => d,
                _ => JsonValue::Null,
            });
        }
        "getNpcScriptParameter" => {
            let key = &*string_arg(args, 1)?;
            let Some(entity) = world.entity(i32_arg(args, 0)?).filter(|e| e.entity_type == "npc") else { return Ok(JsonValue::Null); };
            let value = entity.extra.as_ref().and_then(|x| x.npc_script_config.as_ref())
                .map(|c| json_query(c, key)).transpose()?.flatten().cloned().filter(|v| !v.is_null());
            return Ok(value.or_else(|| args.get(2).cloned()).unwrap_or(JsonValue::Null));
        }
        // ServerWorldCallbacks::regionActive(RectI::integral(region)).
        "regionActive" => return Ok(json!(world.loaded_area.region_active(integral_rect_arg(args, 0)?))),
        _ => {}
    }
    match name {
        "entityAggressive" => Ok(json!(world
            .entity(i32_arg(args, 0)?)
            .is_some_and(|entity| matches!(entity.entity_type, "monster" | "npc") && entity.aggressive))),
        "entityExists" => Ok(json!(world.entity(i32_arg(args, 0)?).is_some())),
        "entityPosition" => Ok(world
            .entity(i32_arg(args, 0)?)
            .and_then(|entity| entity.position)
            .map(vec_json)
            .unwrap_or(JsonValue::Null)),
        "entityVelocity" => Ok(world
            .entity(i32_arg(args, 0)?)
            .and_then(|entity| entity.velocity)
            .map(vec_json)
            .unwrap_or(JsonValue::Null)),
        "entityType" => Ok(world
            .entity(i32_arg(args, 0)?)
            .map(|entity| json!(entity.entity_type))
            .unwrap_or(JsonValue::Null)),
        "getProperty" => {
            let key = &*string_arg(args, 0)?;
            Ok(world
                .properties
                .get(key)
                .cloned()
                .unwrap_or_else(|| args.get(1).cloned().unwrap_or(JsonValue::Null)))
        }
        "distance" => {
            let a = vec2_arg(args, 0)?;
            let b = vec2_arg(args, 1)?;
            Ok(vec_json(Vec2::new(
                world.geometry.diff_f32(a.x, b.x),
                a.y - b.y,
            )))
        }
        "magnitude" => {
            let a = vec2_arg(args, 0)?;
            let d = if args.get(1).is_some_and(|v| !v.is_null()) {
                let b = vec2_arg(args, 1)?;
                Vec2::new(world.geometry.diff_f32(a.x, b.x), a.y - b.y)
            } else {
                a
            };
            Ok(json!((d.x * d.x + d.y * d.y).sqrt()))
        }
        "nearestTo" => {
            // Variant<Vec2F, float> each: the target's kind decides the answer's.
            let source = if args.first().is_some_and(JsonValue::is_number) { Vec2::new(f32_arg(args, 0)?, 0.0) } else { vec2_arg(args, 0)? };
            if args.get(1).is_some_and(JsonValue::is_number) {
                Ok(json!(world.geometry.nearest_to_f32(source.x, f32_arg(args, 1)?)))
            } else {
                let target = vec2_arg(args, 1)?;
                Ok(vec_json(Vec2::new(world.geometry.nearest_to_f32(source.x, target.x), target.y)))
            }
        }
        "xwrap" => {
            if args.first().is_some_and(JsonValue::is_array) {
                let mut p = vec2_arg(args, 0)?;
                p.x = world.geometry.xwrap_f32(p.x);
                Ok(vec_json(p))
            } else {
                Ok(json!(world.geometry.xwrap_f32(f32_arg(args, 0)?)))
            }
        }
        "time" => Ok(json!(world.epoch_time)),
        // Sky::day / timeOfDay / dayLength (DefaultDayLength = 1000).
        "day" => Ok(json!(match world.day_length {
            Some(length) if length > 0.0 => (world.epoch_time / f64::from(length)).floor().max(0.0) as u64,
            _ => 0,
        })),
        "timeOfDay" => Ok(json!(match world.day_length {
            Some(length) if length > 0.0 => world.epoch_time.rem_euclid(f64::from(length)) / f64::from(length),
            _ => 0.0,
        })),
        "dayLength" => Ok(json!(world.day_length.unwrap_or(1000.0))),
        "underground" => {
            let p = vec2_arg(args, 0)?;
            Ok(json!(world.underground_level >= p.y))
        }
        // WorldTemplate::environmentStatusEffects (world-wide list).
        "environmentStatusEffects" => {
            let _ = vec2_arg(args, 0)?;
            Ok(json!(world.environment.environment_status_effects.as_ref()))
        }
        // WorldEntityCallbacks::loungeableOccupied.
        "loungeableOccupied" => {
            let entity = args.first().and_then(JsonValue::as_f64).context("loungeableOccupied requires an entity id")? as i32;
            // Any LoungeableEntity (Objects and Vehicles) with an anchor.
            let anchors = match world.environment.objects.get(&entity) {
                Some(object) => object.lounge_anchors.len(),
                None => world.environment.vehicle_anchors.get(&entity).map_or(0, |a| a.len()),
            };
            Ok(if anchors > 0 {
                json!(world.environment.entities_lounging_in(entity, 0).next().is_some())
            } else {
                JsonValue::Null
            })
        }
        "threatLevel" => Ok(json!(world.threat_level)),
        "gravity" => Ok(json!(world.world_gravity)),
        "breathable" => Ok(json!(world.world_breathable)),
        "size" => Ok(json!([world.geometry.width(), world.geometry.height()])),
        // WorldCallbacks "type": worldParameters()->typeName, else "unknown".
        "type" => Ok(json!(world.template.type_name.as_deref().unwrap_or("unknown"))),
        // ServerWorldCallbacks::fidelity (Flux always runs at High).
        "fidelity" => Ok(json!("high")),
        // ServerWorldCallbacks flyingType / warpPhase (Sky).
        "flyingType" => Ok(json!(world.flying_type)),
        "warpPhase" => Ok(json!(world.warp_phase)),
        "inWorld" => {
            let p = vec2_arg(args, 0)?;
            Ok(json!(p.y >= 0.0 && p.y < world.geometry.height() as f32))
        }
        // WorldServer::isVisibleToPlayer: any client monitoring region
        // intersects the rect (WorldGeometry::rectIntersectsRect).
        "isVisibleToPlayer" => {
            let r = rect_arg(args, 0)?;
            let width = world.geometry.width() as f32;
            Ok(json!(world.environment.client_windows.iter().any(|w| {
                let w = [w[0] as f32, w[1] as f32, w[2] as f32, w[3] as f32];
                let y = w[1] <= r[3] && w[3] >= r[1];
                y && [-width, 0.0, width].iter().any(|shift| w[0] + shift <= r[2] && w[2] + shift >= r[0])
            })))
        }
        // SpatialLogger output: disabled on a dedicated server (no-op).
        // Nothing is drawn on a server, but the color is still converted.
        "debugPoint" | "debugLine" | "debugPoly" => {
            object::color_arg(args.get(if name == "debugLine" { 2 } else { 1 }))?;
            Ok(JsonValue::Null)
        }
        "debugText" => {
            if args.len() < 3 { bail!("Too few arguments to debugText: {}", args.len()); }
            object::color_arg(args.last())?;
            Ok(JsonValue::Null)
        }
        "isServer" => Ok(json!(true)),
        "isClient" => Ok(json!(false)),
        "entityQuery" => gameplay_entity_query(world, args, None),
        "entityLineQuery" => gameplay_entity_line_query(world, args, None),
        "npcLineQuery" => gameplay_entity_line_query(world, args, Some("npc")),
        "objectLineQuery" => gameplay_entity_line_query(world, args, Some("object")),
        "objectQuery" => gameplay_entity_query(world, args, Some("object")),
        // WorldEntityCallbacks::loungeableQuery: LoungeableObjects with an
        // anchor whose first anchor matches the requested orientation.
        "loungeableQuery" => {
            use crate::entity::environment::LoungeOrientation;
            let orientation = match args.get(2).and_then(|o| o.get("orientation")).and_then(JsonValue::as_str).unwrap_or("") {
                "" => LoungeOrientation::None,
                "sit" => LoungeOrientation::Sit,
                "lay" => LoungeOrientation::Lay,
                "stand" => LoungeOrientation::Stand,
                other => bail!("Unsupported loungeableQuery orientation {other}"),
            };
            let ids = gameplay_entity_query(world, args, Some("object"))?;
            let kept: Vec<JsonValue> = ids.as_array().into_iter().flatten().filter(|id| {
                let Some(entity) = id.as_i64() else { return false };
                world.environment.objects.get(&(entity as i32)).is_some_and(|object| match object.lounge_anchors.first() {
                    None => false,
                    Some(_) if orientation == LoungeOrientation::None => true,
                    Some(anchor) => anchor.orientation == orientation,
                })
            }).cloned().collect();
            Ok(JsonValue::Array(kept))
        }
        "itemDropQuery" => gameplay_entity_query(world, args, Some("itemDrop")),
        // ServerWorldCallbacks::players.
        "players" => Ok(JsonValue::Array(
            world.static_entities.values().chain(world.entities.values())
                .filter(|entity| entity.entity_type == "player")
                .map(|entity| entity.id.0)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(|id| json!(id))
                .collect(),
        )),
        "monsterQuery" => gameplay_entity_query(world, args, Some("monster")),
        "npcQuery" => gameplay_entity_query(world, args, Some("npc")),
        "playerQuery" => gameplay_entity_query(world, args, Some("player")),
        "isMonster" => Ok(json!(
            world
                .entity(i32_arg(args, 0)?)
                .is_some_and(|entity| entity.entity_type == "monster"
                    && args.get(1).is_none_or(|wanted| wanted.is_null() || wanted.as_bool() == Some(entity.aggressive)))
        )),
        "monsterType" => Ok(world
            .entity(i32_arg(args, 0)?)
            .filter(|entity| entity.entity_type == "monster")
            .and_then(|entity| entity.archetype.as_ref())
            .map(|archetype| JsonValue::String(archetype.to_string()))
            .unwrap_or(JsonValue::Null)),
        "npcType" => Ok(world
            .entity(i32_arg(args, 0)?)
            .filter(|entity| entity.entity_type == "npc")
            .and_then(|entity| entity.archetype.as_ref())
            .map(|archetype| JsonValue::String(archetype.to_string()))
            .unwrap_or(JsonValue::Null)),
        _ => bail!("unsupported world callback {name}"),
    }
}

/// `WorldCallbacks::spawnItem` / `spawnMonster`. Validation happens now (an
/// invalid request returns nil, as Vanilla's caught exception does); creation
/// is committed by the World owner after the entity tick with the id returned
/// here.
fn world_spawn_callback(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    let step = host.frame(id)?.world.step.0;
    let root = host.root.clone().context("world spawning requires RustRoot")?;
    let mix = |value: u64| {
        let mut z = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    match name {
        "spawnItem" => {
            let position = vec2_arg(args, 1)?;
            let descriptor = match args.first() {
                Some(JsonValue::String(item)) => {
                    let count = match args.get(2) {
                        None | Some(JsonValue::Null) => 1,
                        Some(value) => json_integer(value).filter(|count| *count >= 0)
                            .context("spawnItem count must be a non-negative integer")? as u64,
                    };
                    let parameters = match args.get(3) {
                        None | Some(JsonValue::Null) => JsonValue::Object(JsonMap::new()),
                        Some(value) => value.clone(),
                    };
                    crate::root::ItemDescriptor::new(item, count, parameters)
                }
                Some(spec) => crate::root::ItemDescriptor::parse(spec),
                None => bail!("spawnItem requires an item"),
            };
            let descriptor = match descriptor {
                Ok(descriptor) if descriptor.is_empty() => {
                    tracing::warn!("Could not spawn item, item empty in WorldCallbacks::spawnItem");
                    return Ok(JsonValue::Null);
                }
                Ok(descriptor) if root.items().contains(descriptor.name()) => descriptor,
                // ItemDatabase::itemShared: a broken item is the generic one.
                Ok(descriptor) => {
                    tracing::warn!("Could not instantiate item {:?}", args.first());
                    crate::root::ItemDescriptor::new("perfectlygenericitem", descriptor.count(), JsonValue::Object(JsonMap::new()))?
                }
                Err(_) => {
                    tracing::warn!("Could not spawn item {:?} from gameplay Lua", args.first());
                    return Ok(JsonValue::Null);
                }
            };
            let velocity = match args.get(4) {
                None | Some(JsonValue::Null) => None,
                Some(_) => Some(vec2_arg(args, 4)?),
            };
            let intangible_time = match args.get(5) {
                None | Some(JsonValue::Null) => None,
                Some(_) => Some(f32_arg(args, 5)?),
            };
            let entity = crate::entity::model::reserve_server_entity_id()?;
            host.pending_spawns.push(crate::gameplay_lua::ScriptedSpawn::Item {
                id: entity, descriptor, position, velocity, intangible_time,
            });
            Ok(json!(entity.0))
        }
        // WorldCallbacks::spawnProjectile: unknown types log and return nil.
        "spawnProjectile" => {
            let kind = string_arg(args, 0)?.into_owned();
            let position = vec2_arg(args, 1)?;
            let source = args.get(2).and_then(JsonValue::as_f64).map(|v| v as i32);
            let direction = match args.get(3) { None | Some(JsonValue::Null) => None, Some(_) => Some(vec2_arg(args, 3)?) };
            let track_source = args.get(4).and_then(JsonValue::as_bool).unwrap_or(false);
            let parameters = match args.get(5) { None | Some(JsonValue::Null) => json!({}), Some(v) => v.clone() };
            let db = crate::entity::projectile::ProjectileDatabase::shared(root.assets().as_ref())?;
            if !db.is_projectile(&kind) {
                tracing::warn!(projectile = %kind, "Could not spawn projectile from gameplay Lua: unknown type");
                return Ok(JsonValue::Null);
            }
            let entity = crate::entity::model::reserve_server_entity_id()?;
            host.pending_spawns.push(crate::gameplay_lua::ScriptedSpawn::Projectile {
                id: entity, kind, position, source, direction, track_source, parameters,
            });
            Ok(json!(entity.0))
        }
        "spawnMonster" => {
            let archetype = string_arg(args, 0)?.into_owned();
            let position = vec2_arg(args, 1)?;
            if root.entities().monster(&archetype).is_none() {
                tracing::warn!(monster = %archetype, "Could not spawn Monster from gameplay Lua: unknown type");
                return Ok(JsonValue::Null);
            }
            let entity = crate::entity::model::reserve_server_entity_id()?;
            let mut seed = mix(step ^ (entity.0 as u64).rotate_left(32));
            // Vanilla: {"aggressive": randb()} merged with the given parameters.
            let mut parameters = JsonMap::new();
            parameters.insert("aggressive".into(), JsonValue::Bool(mix(seed) & 1 == 1));
            match args.get(2) {
                None | Some(JsonValue::Null) => {}
                Some(JsonValue::Object(extra)) => {
                    for (key, value) in extra { parameters.insert(key.clone(), value.clone()); }
                }
                Some(_) => bail!("spawnMonster parameters must be an object"),
            }
            // MonsterDatabase::randomMonster: uniqueParameters.seed (a string
            // goes through lexicalCast<uint64_t>; capturable pets store it so).
            match parameters.get("seed") {
                Some(JsonValue::String(text)) => seed = text.trim().parse::<u64>()
                    .with_context(|| format!("spawnMonster seed '{text}' is not an unsigned integer"))?,
                Some(JsonValue::Number(number)) => seed = number.as_u64()
                    .or_else(|| number.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
                    .context("spawnMonster seed must be unsigned")?,
                _ => {}
            }
            let level = parameters.get("level").and_then(JsonValue::as_f64).unwrap_or(1.0) as f32;
            host.pending_spawns.push(crate::gameplay_lua::ScriptedSpawn::Monster {
                id: entity, archetype, position, parameters: JsonValue::Object(parameters), level, seed,
            });
            Ok(json!(entity.0))
        }
        // world.spawnNpc(position, species, npcType, level, seed, overrides).
        "spawnNpc" => {
            let position = vec2_arg(args, 0)?;
            let species = string_arg(args, 1)?.into_owned();
            let type_name = string_arg(args, 2)?.into_owned();
            let level = args.get(3).and_then(JsonValue::as_f64).context("spawnNpc requires a level")? as f32;
            if root.entities().npc(&type_name).is_none() {
                tracing::warn!(npc = %type_name, "Could not spawn NPC from gameplay Lua: unknown type");
                return Ok(JsonValue::Null);
            }
            let entity = crate::entity::model::reserve_server_entity_id()?;
            let seed = match args.get(4) {
                Some(JsonValue::Number(n)) => n.as_u64().or_else(|| n.as_f64().map(|v| v as u64)).unwrap_or(0),
                _ => mix(step ^ (entity.0 as u64).rotate_left(29)),
            };
            let overrides = args.get(5).cloned().filter(|v| !v.is_null()).unwrap_or_else(|| json!({}));
            host.pending_spawns.push(crate::gameplay_lua::ScriptedSpawn::Npc {
                id: entity,
                type_name: type_name.clone(),
                position,
                parameters: json!({"species": species, "typeName": type_name, "level": level, "seed": seed, "parameters": overrides}),
                seed,
            });
            Ok(json!(entity.0))
        }
        // WorldCallbacks::spawnStagehand(position, type, overrides).
        "spawnStagehand" => {
            let position = vec2_arg(args, 0)?;
            let type_name = string_arg(args, 1)?.into_owned();
            let overrides = args.get(2).cloned().filter(|v| !v.is_null()).unwrap_or_else(|| json!({}));
            let Some(config) = root.entities().stagehand_config(&type_name, &overrides) else {
                tracing::error!("Could not spawn Stagehand of type '{type_name}', exception caught: no such stagehand type");
                return Ok(JsonValue::Null);
            };
            let entity = crate::entity::model::reserve_server_entity_id()?;
            host.pending_spawns.push(crate::gameplay_lua::ScriptedSpawn::Stagehand { id: entity, config, position });
            Ok(json!(entity.0))
        }
        // WorldCallbacks::spawnVehicle(name, position, extraConfig). The
        // vehicle joins the World when the script's tick commits.
        "spawnVehicle" => {
            let name = string_arg(args, 0)?.into_owned();
            let position = vec2_arg(args, 1)?;
            let dynamic_config = args.get(2).cloned().filter(|v| !v.is_null()).unwrap_or_else(|| json!({}));
            if root.entities().vehicle(&name).is_none() {
                bail!("No such vehicle named '{name}'");
            }
            let entity = crate::entity::model::reserve_server_entity_id()?;
            host.pending_spawns.push(crate::gameplay_lua::ScriptedSpawn::Vehicle { id: entity, name, position, dynamic_config });
            Ok(json!(entity.0))
        }
        _ => bail!("unsupported world spawn callback {name}"),
    }
}

// ---------------------------------------------------------------------------
// world.* tile / environment callbacks (WorldLuaBindings,
// WorldImpl). Served from the live tile view lent for the call.
// ---------------------------------------------------------------------------

type ViewTile = (crate::world::w2::sector::DenseTile, Option<crate::world::w2::sector::LiquidState>);

const TILE_NULL_MATERIAL: u16 = 65_534;
const TILE_EMPTY_MATERIAL: u16 = 65_535;
const COLLISION_KIND_NAMES: [&str; 6] = ["Null", "None", "Platform", "Dynamic", "Slippery", "Block"];
/// Vanilla `DefaultCollisionSet`: Null, Dynamic, Slippery, Block.
const DEFAULT_COLLISION_SET: [bool; 6] = [true, false, false, true, true, true];

/// Vanilla `WorldTile()` default, returned outside the finite World range.
fn null_view_tile() -> ViewTile {
    let mut tile = crate::world::w2::sector::DenseTile::default();
    tile.foreground_material = TILE_NULL_MATERIAL;
    tile.background_material = TILE_NULL_MATERIAL;
    tile.foreground_mod = u16::MAX;
    tile.background_mod = u16::MAX;
    tile.collision = 0;
    tile.dungeon_id = u16::MAX;
    (tile, None)
}

fn view_tile(
    tiles: &mut dyn crate::gameplay_lua::GameplayTileView,
    x: i32,
    y: i32,
) -> Result<ViewTile> {
    Ok(tiles.view_tile(crate::game::TilePos::new(x, y))?.unwrap_or_else(null_view_tile))
}

fn collision_set_arg(args: &[JsonValue], index: usize) -> Result<[bool; 6]> {
    match args.get(index) {
        None | Some(JsonValue::Null) => Ok(DEFAULT_COLLISION_SET),
        Some(JsonValue::Array(names)) => {
            let mut set = [false; 6];
            for name in names {
                let name = name.as_str().context("collision set entries must be collision kind names")?;
                let kind = COLLISION_KIND_NAMES.iter().position(|candidate| candidate.eq_ignore_ascii_case(name))
                    .with_context(|| format!("unknown collision kind '{name}'"))?;
                set[kind] = true;
            }
            Ok(set)
        }
        // An empty Lua table may arrive as a JSON object.
        Some(JsonValue::Object(entries)) if entries.is_empty() => Ok([false; 6]),
        Some(_) => bail!("argument {} must be a list of collision kind names", index + 1),
    }
}

/// Default collision set (Null, Platform excluded) for engine callers.
pub(crate) const ENGINE_DEFAULT_COLLISION_SET: [bool; 6] = DEFAULT_COLLISION_SET;

/// Vanilla `World::lineTileCollision(begin, end)` with the default collision
/// set, for engine code (DamageManager ray checks) outside Lua.
pub(crate) fn line_tile_collision(
    tiles: &mut dyn crate::gameplay_lua::GameplayTileView,
    geometry: crate::game::WorldGeometry,
    begin: Vec2<f32>,
    end: Vec2<f32>,
) -> Result<bool> {
    let delta = Vec2::new(geometry.diff_f32(end.x, begin.x), end.y - begin.y);
    let clear = for_blocks_along_line(begin, delta, |x, y| {
        Ok(!colliding(&DEFAULT_COLLISION_SET, view_tile(tiles, x, y)?.0.collision))
    })?;
    Ok(!clear)
}

/// Vanilla `World::lineTileCollisionPoint`: first colliding block along the
/// line, the point just off its border and the hit face normal.
pub(crate) fn line_tile_collision_point(
    tiles: &mut dyn crate::gameplay_lua::GameplayTileView,
    geometry: crate::game::WorldGeometry,
    begin: Vec2<f32>,
    end: Vec2<f32>,
    set: &[bool; 6],
) -> Result<Option<(Vec2<f32>, [i32; 2])>> {
    let delta = Vec2::new(geometry.diff_f32(end.x, begin.x), end.y - begin.y);
    let mut block = None;
    let clear = for_blocks_along_line(begin, delta, |x, y| {
        if colliding(set, view_tile(tiles, x, y)?.0.collision) {
            block = Some((x, y));
            Ok(false)
        } else {
            Ok(true)
        }
    })?;
    let Some((block_x, block_y)) = block.filter(|_| !clear) else { return Ok(None); };
    let length = (delta.x * delta.x + delta.y * delta.y).sqrt();
    let direction = if length > 0.0 { Vec2::new(delta.x / length, delta.y / length) } else { Vec2::new(0.0, 0.0) };
    let mut block_position = Vec2::new(block_x as f32, block_y as f32);
    if direction.x < 0.0 { block_position.x += 1.0; }
    if direction.y < 0.0 { block_position.y += 1.0; }
    let mut block_distance = Vec2::new(geometry.diff_f32(block_position.x, begin.x), block_position.y - begin.y);
    if direction.x * block_distance.x < 0.0 { block_distance.x = 0.0; }
    if direction.y * block_distance.y < 0.0 { block_distance.y = 0.0; }
    let delta_x = if direction.x == 0.0 { 0.0 } else { 1.0 / direction.x.abs() };
    let delta_y = if direction.y == 0.0 { 0.0 } else { 1.0 / direction.y.abs() };
    let intersect = Vec2::new(block_distance.x.abs() * delta_x, block_distance.y.abs() * delta_y);
    let normal_x = if intersect.x > intersect.y { 1.0f32.copysign(direction.x) as i32 } else { 0 };
    let normal_y = if intersect.y > intersect.x { 1.0f32.copysign(direction.y) as i32 } else { 0 };
    let distance = intersect.x.max(intersect.y);
    let mut position = Vec2::new(begin.x + direction.x * distance, begin.y + direction.y * distance);
    // Vanilla HACK: keep the point just off the tile border.
    if intersect.x > intersect.y {
        position.x = block_position.x + normal_x as f32 * -0.0001;
    } else {
        position.y = block_position.y + normal_y as f32 * -0.0001;
    }
    Ok(Some((position, [normal_x, normal_y])))
}

fn colliding(set: &[bool; 6], collision: u8) -> bool {
    set.get(usize::from(collision)).copied().unwrap_or(false)
}

fn layer_arg(args: &[JsonValue], index: usize, what: &str) -> Result<bool> {
    match string_arg(args, index)?.to_ascii_lowercase().as_str() {
        "foreground" => Ok(true),
        "background" => Ok(false),
        other => bail!("Unsupported {what} layer {other}"),
    }
}

/// RectI::integral: floor the min corner, ceil the max corner.
pub(super) fn integral_rect_arg(args: &[JsonValue], index: usize) -> Result<[i32; 4]> {
    let [x0, y0, x1, y1] = rect_arg(args, index)?;
    Ok([x0.floor() as i32, y0.floor() as i32, x1.ceil() as i32, y1.ceil() as i32])
}

fn rect_arg(args: &[JsonValue], index: usize) -> Result<[f32; 4]> {
    let values = array_arg(args, index)?;
    if values.len() != 4 {
        bail!("argument {} must be a 4-element rect", index + 1);
    }
    Ok([f32_arg(values, 0)?, f32_arg(values, 1)?, f32_arg(values, 2)?, f32_arg(values, 3)?])
}

fn vec2i_json(x: i32, y: i32) -> JsonValue {
    json!([x, y])
}

/// Port of `forBlocksAlongLine`. The callback
/// returns `Ok(false)` to stop; the result is `false` when stopped early.
fn for_blocks_along_line(
    origin: Vec2<f32>,
    delta: Vec2<f32>,
    mut callback: impl FnMut(i32, i32) -> Result<bool>,
) -> Result<bool> {
    let remote = Vec2::new(origin.x + delta.x, origin.y + delta.y);
    let dx = f64::from(delta.x).abs();
    let dy = f64::from(delta.y).abs();
    let oxfloor = f64::from(origin.x).floor();
    let oyfloor = f64::from(origin.y).floor();
    let rxfloor = f64::from(remote.x).floor();
    let ryfloor = f64::from(remote.y).floor();

    if dx == 0.0 {
        let (x, from, to) = (oxfloor as i32, oyfloor as i32, ryfloor as i32);
        if from < to {
            for y in from..=to { if !callback(x, y)? { return Ok(false); } }
        } else {
            for y in (to..=from).rev() { if !callback(x, y)? { return Ok(false); } }
        }
        return Ok(true);
    }
    if dy == 0.0 {
        let (y, from, to) = (oyfloor as i32, oxfloor as i32, rxfloor as i32);
        if from < to {
            for x in from..=to { if !callback(x, y)? { return Ok(false); } }
        } else {
            for x in (to..=from).rev() { if !callback(x, y)? { return Ok(false); } }
        }
        return Ok(true);
    }

    let mut x = oxfloor as i32;
    let mut y = oyfloor as i32;
    let mut n: i64 = 1;
    let x_inc;
    let y_inc;
    let mut error;
    if delta.x > 0.0 {
        x_inc = 1;
        n += i64::from(rxfloor as i32) - i64::from(x);
        error = (oxfloor + 1.0 - f64::from(origin.x)) * dy;
    } else {
        x_inc = -1;
        n += i64::from(x) - i64::from(rxfloor as i32);
        error = (f64::from(origin.x) - oxfloor) * dy;
    }
    if delta.y > 0.0 {
        y_inc = 1;
        n += i64::from(ryfloor as i32) - i64::from(y);
        error -= (oyfloor + 1.0 - f64::from(origin.y)) * dx;
    } else {
        y_inc = -1;
        n += i64::from(y) - i64::from(ryfloor as i32);
        error -= (f64::from(origin.y) - oyfloor) * dx;
    }
    while n > 0 {
        if !callback(x, y)? { return Ok(false); }
        if error > 0.0 {
            y += y_inc;
            error -= dx;
        } else if error < 0.0 {
            x += x_inc;
            error += dy;
        } else {
            n -= 1;
            y += y_inc;
            x += x_inc;
            error += dy;
            error -= dx;
        }
        n -= 1;
    }
    Ok(true)
}

/// Returns `None` when `name` is not a tile callback handled here.
fn dispatch_world_tiles(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Option<Result<JsonValue>> {
    if !matches!(
        name,
        "material" | "mod" | "materialHueShift" | "modHueShift" | "materialColor" | "liquidAt"
            | "isTileProtected" | "gravity" | "breathable" | "pointTileCollision"
            | "rectTileCollision" | "lineTileCollision" | "lineTileCollisionPoint"
            | "collisionBlocksAlongLine" | "windLevel" | "lightLevel"
    ) {
        return None;
    }
    Some(world_tile_callback(host, id, name, args))
}

fn world_tile_callback(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    let (geometry, world_gravity, world_breathable) = {
        let world = &host.frame(id)?.world;
        (world.geometry, world.world_gravity, world.world_breathable)
    };
    let root = host.root.clone();
    if host.tiles.0.is_none() && matches!(name, "gravity" | "breathable") {
        // No live tile view (e.g. status-effect scripts): World-level values.
        return Ok(if name == "gravity" { json!(world_gravity) } else { json!(world_breathable) });
    }
    let pointer = host.tiles.0
        .with_context(|| format!("world.{name} is only available while an entity script is executing"))?;
    // SAFETY: installed by TileViewGuard for this synchronous call (see TileViewSlot).
    let tiles: &mut dyn crate::gameplay_lua::GameplayTileView = unsafe { &mut *pointer };

    match name {
        // WorldImpl::lightLevel.
        "lightLevel" => {
            use crate::world::cellular_light::{LightCell, LightIntensityCalculator, LightParameters};
            let p = vec2_arg(args, 0)?;
            if p.y < 0.0 || p.y >= geometry.height() as f32 { return Ok(json!(0.0)); }
            let root = root.context("world.lightLevel requires assets")?;
            let parameters = root.assets().read_json("/lighting.config").ok()
                .and_then(|config| config.get("intensity").and_then(LightParameters::from_json))
                .context("/lighting.config:intensity is missing or malformed")?;
            let (environment_light, underground_level) = {
                let world = &host.frame(id)?.world;
                (world.template.sky_light.level(world.epoch_time, world.day_length), world.underground_level)
            };
            let gameplay = root.gameplay();
            let third = |color: [f32; 3]| color.iter().sum::<f32>() / 3.0;
            let mut lighting = LightIntensityCalculator::begin(parameters, [geometry.xwrap_f32(p.x), p.y]);
            let region = lighting.calculation_region();
            for x in region[0]..region[2] {
                for y in region[1]..region[3] {
                    let (tile, liquid) = view_tile(tiles, x, y)?;
                    let material = |id: u16| gameplay.material(id).map(|definition| definition.light);
                    let tile_mod = |id: u16| gameplay.tile_mod(id).map_or(0.0, |definition| third(definition.radiant_light));
                    let foreground = material(tile.foreground_material);
                    let background = material(tile.background_material);
                    // CollisionKind::Dynamic (closed doors) blocks light.
                    let foreground_transparent = foreground.is_none_or(|light| light.foreground_transparent) && tile.collision != 3;
                    let mut light = foreground.map_or(0.0, |light| third(light.radiant)) + tile_mod(tile.foreground_mod);
                    light += liquid.and_then(|liquid| gameplay.liquid(liquid.liquid_id)).map_or(0.0, |liquid| third(liquid.radiant_light));
                    if foreground_transparent {
                        light += background.map_or(0.0, |light| third(light.radiant)) + tile_mod(tile.background_mod);
                        if background.is_none_or(|light| light.background_transparent) && y as f32 > underground_level {
                            light += environment_light;
                        }
                    }
                    lighting.set_cell(x, y, LightCell { light, obstacle: !foreground_transparent });
                }
            }
            for source in tiles.light_sources(region) {
                if source.point_light {
                    lighting.add_point_light(source.position, source.level, source.point_beam, source.beam_angle, source.beam_ambience);
                } else {
                    lighting.add_spread_light(source.position, source.level);
                }
            }
            Ok(json!(lighting.calculate()))
        }
        // WorldImpl::windLevel: no wind inside any material.
        "windLevel" => {
            let p = vec2_arg(args, 0)?;
            let (tile, _) = view_tile(tiles, p.x.floor() as i32, p.y.floor() as i32)?;
            let wind = host.frame(id)?.world.environment.weather_wind;
            Ok(json!(if tile.foreground_material != TILE_EMPTY_MATERIAL || tile.background_material != TILE_EMPTY_MATERIAL { 0.0 } else { wind }))
        }
        "material" => {
            let p = vec2_arg(args, 0)?;
            let foreground = layer_arg(args, 1, "material")?;
            let (tile, _) = view_tile(tiles, p.x.floor() as i32, p.y.floor() as i32)?;
            let material = if foreground { tile.foreground_material } else { tile.background_material };
            Ok(match material {
                TILE_NULL_MATERIAL => JsonValue::Null,
                TILE_EMPTY_MATERIAL => JsonValue::Bool(false),
                material => root.as_ref()
                    .and_then(|root| root.gameplay().material(material).map(|definition| JsonValue::String(definition.name.to_string())))
                    .unwrap_or(JsonValue::Null),
            })
        }
        "mod" => {
            let p = vec2_arg(args, 0)?;
            let foreground = layer_arg(args, 1, "mod")?;
            let (tile, _) = view_tile(tiles, p.x.floor() as i32, p.y.floor() as i32)?;
            let tile_mod = if foreground { tile.foreground_mod } else { tile.background_mod };
            Ok(root.as_ref()
                .and_then(|root| root.gameplay().tile_mod(tile_mod).map(|definition| JsonValue::String(definition.name.to_string())))
                .unwrap_or(JsonValue::Null))
        }
        "materialHueShift" | "modHueShift" | "materialColor" => {
            let p = vec2_arg(args, 0)?;
            let foreground = layer_arg(args, 1, if name == "modHueShift" { "mod" } else { "material" })?;
            let (tile, _) = view_tile(tiles, p.x.floor() as i32, p.y.floor() as i32)?;
            Ok(match (name, foreground) {
                ("materialHueShift", true) => json!(f32::from(tile.foreground_hue)),
                ("materialHueShift", false) => json!(f32::from(tile.background_hue)),
                ("modHueShift", true) => json!(f32::from(tile.foreground_mod_hue)),
                ("modHueShift", false) => json!(f32::from(tile.background_mod_hue)),
                (_, true) => json!(tile.foreground_color),
                (_, false) => json!(tile.background_color),
            })
        }
        "liquidAt" => {
            // Variant<RectF, Vec2I>: nil is the empty Rect.
            if matches!(args.first(), None | Some(JsonValue::Null)) { return Ok(JsonValue::Null); }
            let area = args.first().and_then(JsonValue::as_array)
                .context("world.liquidAt expects a position or rect")?;
            let (liquid, level) = if area.len() == 4 {
                // WorldImpl::liquidLevel(RectF): most common liquid, total level.
                let [x0, y0, x1, y1] = rect_arg(args, 0)?;
                if x1 <= x0 || y1 <= y0 { (0u8, 0.0f32) } else {
                    let mut total_space = 0.0f32;
                    let mut totals: BTreeMap<u8, f32> = BTreeMap::new();
                    let height = geometry.height() as i32;
                    for x in (x0.floor() as i32)..(x1.ceil() as i32) {
                        for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(height) {
                            let overlap_x = ((x + 1) as f32).min(x1) - (x as f32).max(x0);
                            let overlap_y = ((y + 1) as f32).min(y1) - (y as f32).max(y0);
                            let incidence = overlap_x.max(0.0) * overlap_y.max(0.0);
                            total_space += incidence;
                            if let (_, Some(state)) = view_tile(tiles, x, y)? {
                                if state.liquid_id != 0 {
                                    *totals.entry(state.liquid_id).or_default() += state.level.min(1.0) * incidence;
                                }
                            }
                        }
                    }
                    let mut total_level = 0.0f32;
                    let mut maximum = (0u8, 0.0f32);
                    for (liquid, amount) in totals {
                        total_level += amount;
                        if amount > maximum.1 { maximum = (liquid, amount); }
                    }
                    (maximum.0, if total_space > 0.0 { total_level / total_space } else { 0.0 })
                }
            } else {
                let p = vec2_arg(args, 0)?;
                match view_tile(tiles, p.x.floor() as i32, p.y.floor() as i32)?.1 {
                    Some(state) => (state.liquid_id, state.level),
                    None => (0, 0.0),
                }
            };
            Ok(if liquid == 0 { JsonValue::Null } else { json!([liquid, level]) })
        }
        "isTileProtected" => {
            let p = vec2_arg(args, 0)?;
            let (tile, _) = view_tile(tiles, p.x.floor() as i32, p.y.floor() as i32)?;
            Ok(json!(tiles.dungeon_protected(tile.dungeon_id)))
        }
        "gravity" => {
            // WorldServer::gravity samples Vec2I::round(pos).
            let p = vec2_arg(args, 0)?;
            let (tile, _) = view_tile(tiles, p.x.round() as i32, p.y.round() as i32)?;
            Ok(json!(tiles.dungeon_gravity(tile.dungeon_id).unwrap_or(world_gravity)))
        }
        "breathable" => {
            let p = vec2_arg(args, 0)?;
            let (x, y) = (p.x.floor() as i32, p.y.floor() as i32);
            let remainder = p.y - y as f32;
            let (tile, liquid) = view_tile(tiles, x, y)?;
            let environment = tiles.dungeon_breathable(tile.dungeon_id).unwrap_or(world_breathable);
            let liquid_breathable = remainder >= liquid.map_or(0.0, |liquid| liquid.level);
            let foreground_breathable = tile.collision != 5;
            Ok(json!(environment && foreground_breathable && liquid_breathable))
        }
        "pointTileCollision" => {
            let p = vec2_arg(args, 0)?;
            let set = collision_set_arg(args, 1)?;
            let (tile, _) = view_tile(tiles, p.x.floor() as i32, p.y.floor() as i32)?;
            Ok(json!(colliding(&set, tile.collision)))
        }
        "rectTileCollision" => {
            // RectI::integral + TileSectorArray::tileSatisfies (y-clamped).
            let [x0, y0, x1, y1] = rect_arg(args, 0)?;
            let set = collision_set_arg(args, 1)?;
            let height = geometry.height() as i32;
            for x in (x0.floor() as i32)..(x1.ceil() as i32) {
                for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(height) {
                    if colliding(&set, view_tile(tiles, x, y)?.0.collision) {
                        return Ok(json!(true));
                    }
                }
            }
            Ok(json!(false))
        }
        "lineTileCollision" => {
            let begin = vec2_arg(args, 0)?;
            let end = vec2_arg(args, 1)?;
            let set = collision_set_arg(args, 2)?;
            let delta = Vec2::new(geometry.diff_f32(end.x, begin.x), end.y - begin.y);
            let clear = for_blocks_along_line(begin, delta, |x, y| {
                Ok(!colliding(&set, view_tile(tiles, x, y)?.0.collision))
            })?;
            Ok(json!(!clear))
        }
        "lineTileCollisionPoint" => {
            let begin = vec2_arg(args, 0)?;
            let end = vec2_arg(args, 1)?;
            let set = collision_set_arg(args, 2)?;
            Ok(match line_tile_collision_point(tiles, geometry, begin, end, &set)? {
                Some((position, [normal_x, normal_y])) => json!([[position.x, position.y], [normal_x, normal_y]]),
                None => JsonValue::Null,
            })
        }
        "collisionBlocksAlongLine" => {
            let begin = vec2_arg(args, 0)?;
            let end = vec2_arg(args, 1)?;
            let set = collision_set_arg(args, 2)?;
            let maximum = match args.get(3) {
                None | Some(JsonValue::Null) => usize::MAX,
                Some(_) => match i32_arg(args, 3)? { value if value < 0 => usize::MAX, value => value as usize },
            };
            let delta = Vec2::new(geometry.diff_f32(end.x, begin.x), end.y - begin.y);
            let mut blocks = Vec::new();
            for_blocks_along_line(begin, delta, |x, y| {
                if blocks.len() >= maximum { return Ok(false); }
                if colliding(&set, view_tile(tiles, x, y)?.0.collision) { blocks.push(vec2i_json(x, y)); }
                Ok(true)
            })?;
            Ok(JsonValue::Array(blocks))
        }
        _ => bail!("unsupported world tile callback {name}"),
    }
}

enum QueryShape {
    Radius { center: Vec2<f32>, radius: f32 },
    Rect { min: Vec2<f32>, max: Vec2<f32> },
    Line { begin: Vec2<f32>, end: Vec2<f32> },
    Poly(Vec<Vec2<f32>>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueryBoundMode {
    MetaBoundBox,
    CollisionArea,
    Position,
}

const QUERY_ENTITY_TYPES: &[&str] = &[
    "plant", "object", "vehicle", "itemDrop", "plantDrop", "projectile", "stagehand", "monster", "npc", "player",
];

/// `world.entityQuery(pos1, radiusOrPos2, options)`.
fn gameplay_entity_query(
    world: &GameplayWorldSnapshot,
    args: &[JsonValue],
    forced_type: Option<&str>,
) -> Result<JsonValue> {
    let origin = vec2_arg(args, 0)?;
    let area = args
        .get(1)
        .context("entityQuery requires radius or rectangle corner")?;
    let shape = if let Some(radius) = area.as_f64() {
        QueryShape::Radius { center: origin, radius: radius as f32 }
    } else {
        let corner = vec2_arg(args, 1)?;
        QueryShape::Rect {
            min: Vec2::new(origin.x.min(corner.x), origin.y.min(corner.y)),
            max: Vec2::new(origin.x.max(corner.x), origin.y.max(corner.y)),
        }
    };
    gameplay_entity_query_shape(world, shape, args.get(2), forced_type)
}

/// `world.entityLineQuery(pos1, pos2, options)`.
fn gameplay_entity_line_query(
    world: &GameplayWorldSnapshot,
    args: &[JsonValue],
    forced_type: Option<&str>,
) -> Result<JsonValue> {
    let shape = QueryShape::Line { begin: vec2_arg(args, 0)?, end: vec2_arg(args, 1)? };
    gameplay_entity_query_shape(world, shape, args.get(2), forced_type)
}

/// Port of `LuaBindings::entityQueryImpl` over the
/// entities whose position Flux owns. Entities without collision bounds fall
/// back to their position point.
fn gameplay_entity_query_shape(
    world: &GameplayWorldSnapshot,
    shape: QueryShape,
    options: Option<&JsonValue>,
    forced_type: Option<&str>,
) -> Result<JsonValue> {
    let options = options.and_then(JsonValue::as_object);
    let option = |key: &str| options.and_then(|o| o.get(key)).filter(|value| !value.is_null());
    let shape = query_shape_from_options(shape, &option)?;
    // WorldEntityCallbacks::objectQuery `name` filter.
    let object_name = (forced_type == Some("object"))
        .then(|| option("name").and_then(JsonValue::as_str))
        .flatten()
        .filter(|name| !name.is_empty());
    let without = option("withoutEntityId")
        .and_then(json_integer)
        .and_then(|v| i32::try_from(v).ok());
    let mut included: Option<BTreeSet<&str>> = None;
    if let Some(types) = option("includedTypes") {
        let mut set = BTreeSet::new();
        let names: Vec<&JsonValue> = match types {
            JsonValue::Array(values) => values.iter().collect(),
            JsonValue::Object(values) => values.values().collect(),
            _ => bail!("entityQuery includedTypes must be a list of entity type names"),
        };
        for name in names {
            let name = name.as_str().context("entityQuery includedTypes entries must be strings")?;
            // "mobile"/"creature" are compared exactly in Vanilla; entity
            // type names go through the case-insensitive EntityTypeNames.
            match name {
                "mobile" => set.extend(["player", "monster", "npc", "projectile", "itemDrop", "vehicle"]),
                "creature" => set.extend(["player", "monster", "npc"]),
                other => {
                    let known = QUERY_ENTITY_TYPES.iter().find(|candidate| candidate.eq_ignore_ascii_case(other))
                        .with_context(|| format!("unknown entity type '{other}' in includedTypes"))?;
                    set.insert(*known);
                }
            }
        }
        included = Some(set);
    }
    if option("callScript").is_some() {
        bail!("entityQuery option callScript is not supported by the Rust gameplay host yet");
    }
    // Internal to the Lua `callScript` glue: also return the candidates of
    // Vanilla's spatial broad phase (metaBoundBox against the query's
    // bounding rect), each with whether it passes the exact bound test.
    // World::query runs the selector, and so callScript, on all of them.
    let broad_phase = option("__fluxBroadPhase").and_then(JsonValue::as_bool).unwrap_or(false);
    let bound_mode = match option("boundMode").and_then(JsonValue::as_str).map(str::to_ascii_lowercase).as_deref() {
        None => QueryBoundMode::CollisionArea,
        Some("collisionarea") => QueryBoundMode::CollisionArea,
        Some("metaboundbox") => QueryBoundMode::MetaBoundBox,
        Some("position") => QueryBoundMode::Position,
        Some(other) => bail!("unknown entityQuery boundMode '{other}'"),
    };
    let order = option("order").and_then(JsonValue::as_str);
    let geometry = world.geometry;
    let reference = match &shape {
        QueryShape::Radius { center, .. } => *center,
        // The middle: a rect may be wider than half the World.
        QueryShape::Rect { min, max } => Vec2::new((min.x + max.x) * 0.5, min.y),
        QueryShape::Line { begin, .. } => *begin,
        QueryShape::Poly(vertices) => {
            let (min, max) = poly_bound_box(vertices);
            Vec2::new((min.x + max.x) * 0.5, min.y)
        }
    };
    // Vanilla "nearest" ordering origin.
    let nearest_origin = match &shape {
        QueryShape::Radius { center, .. } => *center,
        QueryShape::Rect { min, max } => Vec2::new((min.x + max.x) * 0.5, (min.y + max.y) * 0.5),
        // Line2F::min() is the line's first point.
        QueryShape::Line { begin, .. } => *begin,
        // PolyF::center: the mean of the vertices.
        QueryShape::Poly(vertices) => {
            let n = vertices.len() as f32;
            Vec2::new(vertices.iter().map(|v| v.x).sum::<f32>() / n, vertices.iter().map(|v| v.y).sum::<f32>() / n)
        }
    };
    let line_end = match &shape {
        QueryShape::Line { begin, end } => Vec2::new(begin.x + geometry.diff_f32(end.x, begin.x), end.y),
        _ => reference,
    };
    // The bounding rect of a poly query (World::query's broad phase).
    let poly_bounds = match &shape {
        QueryShape::Poly(vertices) => Some(poly_bound_box(vertices)),
        _ => None,
    };

    let mut matches = Vec::<(i32, f32, bool)>::new();
    // Positioned entities: the per-tick overlay plus static objects. Entries
    // without a position can never match a spatial query.
    let static_positioned = world.static_entities.values()
        .filter(|entity| entity.position.is_some() && !world.entities.contains_key(&entity.id.0));
    for entity in world.entities.values().chain(static_positioned) {
        if Some(entity.id.0) == without {
            continue;
        }
        if let Some(kind) = forced_type {
            if entity.entity_type != kind {
                continue;
            }
        }
        if let Some(types) = &included {
            if !types.contains(entity.entity_type) {
                continue;
            }
        }
        if let Some(name) = object_name {
            if entity.archetype.as_deref() != Some(name) {
                continue;
            }
        }
        let Some(position) = entity.position else {
            continue;
        };
        // Position of the entity's image nearest to the query.
        let near = Vec2::new(reference.x + geometry.diff_f32(position.x, reference.x), position.y);
        let bounds = match bound_mode {
            QueryBoundMode::Position => None,
            QueryBoundMode::CollisionArea => entity.collision_bounds,
            QueryBoundMode::MetaBoundBox => entity.meta_bound_box.or(entity.collision_bounds),
        };
        let (min, max) = match bounds {
            Some([x0, y0, x1, y1]) => (Vec2::new(near.x + x0, near.y + y0), Vec2::new(near.x + x1, near.y + y1)),
            None => (near, near),
        };
        let inside = match &shape {
            QueryShape::Radius { center, radius } => {
                let (center, radius) = (*center, *radius);
                // The broad phase box of a negative radius is empty.
                if radius < 0.0 { continue; }
                let dx = center.x - center.x.clamp(min.x, max.x);
                let dy = center.y - center.y.clamp(min.y, max.y);
                dx * dx + dy * dy <= radius * radius
            }
            QueryShape::Rect { min: qmin, max: qmax } => {
                min.x <= qmax.x && max.x >= qmin.x && min.y <= qmax.y && max.y >= qmin.y
            }
            QueryShape::Line { begin, .. } => segment_intersects_rect(*begin, line_end, min, max),
            // Position: WorldGeometry::polyContains; bounds:
            // polyIntersectsPoly(query, PolyF(rect)) = rectPoly.intersects(query).
            QueryShape::Poly(vertices) => match bounds {
                None => poly_winding_number(vertices, near) != 0,
                Some(_) => poly_sat_intersects(&rect_poly(min, max), vertices),
            },
        };
        let candidate = inside || (broad_phase && {
            let (min, max) = match entity.meta_bound_box.or(entity.collision_bounds) {
                Some([x0, y0, x1, y1]) => (Vec2::new(near.x + x0, near.y + y0), Vec2::new(near.x + x1, near.y + y1)),
                None => (near, near),
            };
            match &shape {
                QueryShape::Radius { center, radius } =>
                    min.x <= center.x + radius && max.x >= center.x - radius
                        && min.y <= center.y + radius && max.y >= center.y - radius,
                QueryShape::Rect { min: qmin, max: qmax } =>
                    min.x <= qmax.x && max.x >= qmin.x && min.y <= qmax.y && max.y >= qmin.y,
                QueryShape::Line { begin, .. } => segment_intersects_rect(*begin, line_end, min, max),
                QueryShape::Poly(_) => {
                    let (qmin, qmax) = poly_bounds.expect("poly query bounds");
                    min.x <= qmax.x && max.x >= qmin.x && min.y <= qmax.y && max.y >= qmin.y
                }
            }
        });
        if candidate {
            let dx = geometry.diff_f32(position.x, nearest_origin.x);
            let dy = position.y - nearest_origin.y;
            matches.push((entity.id.0, dx * dx + dy * dy, inside));
        }
    }
    match order {
        None => {}
        Some("nearest") => matches.sort_by(|a, b| a.1.total_cmp(&b.1)),
        Some("random") => {
            // Vanilla Random::shuffle. Deterministic per World step here.
            let mut state = (world.step.0 ^ 0x9E37_79B9_7F4A_7C15) | 1;
            for index in (1..matches.len()).rev() {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                matches.swap(index, (state % (index as u64 + 1)) as usize);
            }
        }
        Some(other) => bail!("Unsupported query order {other}"),
    }
    if broad_phase {
        return Ok(JsonValue::Array(matches.into_iter().map(|(id, _, inside)| json!([id, inside])).collect()));
    }
    Ok(JsonValue::Array(
        matches.into_iter().map(|(id, _, _)| json!(id)).collect(),
    ))
}

/// Segment / axis-aligned box intersection (Liang-Barsky), edges inclusive.
/// LuaBindings::entityQueryImpl shape choice: the positional arguments set
/// "rect" (or "center"/"radius"), then the first of line, poly, rect, radius
/// in the options is the query.
fn query_shape_from_options<'a>(
    positional: QueryShape,
    option: &dyn Fn(&str) -> Option<&'a JsonValue>,
) -> Result<QueryShape> {
    let point = |value: &JsonValue| -> Result<Vec2<f32>> {
        let v = value.as_array().filter(|v| v.len() == 2).context("query vector must be [x, y]")?;
        Ok(Vec2::new(
            v[0].as_f64().context("query vector x")? as f32,
            v[1].as_f64().context("query vector y")? as f32,
        ))
    };
    if let QueryShape::Line { .. } = positional {
        return Ok(positional);
    }
    if let Some(line) = option("line") {
        let ends = line.as_array().filter(|v| v.len() == 2).context("query line must be [[x, y], [x, y]]")?;
        return Ok(QueryShape::Line { begin: point(&ends[0])?, end: point(&ends[1])? });
    }
    if let Some(poly) = option("poly") {
        let vertices = poly.as_array().context("query poly must be a list of [x, y]")?
            .iter().map(point).collect::<Result<Vec<_>>>()?;
        if vertices.is_empty() {
            // An empty PolyF matches nothing.
            return Ok(QueryShape::Rect { min: Vec2::new(f32::MAX, f32::MAX), max: Vec2::new(f32::MIN, f32::MIN) });
        }
        return Ok(QueryShape::Poly(vertices));
    }
    // The positional rect overrides an option rect; a positional radius loses
    // to an option rect (rect is tested before radius).
    if let QueryShape::Radius { .. } = positional {
        if let Some(rect) = option("rect") {
            let r = rect.as_array().filter(|v| v.len() == 4).context("query rect must be [x0, y0, x1, y1]")?;
            let n = |i: usize| -> Result<f32> { Ok(r[i].as_f64().context("query rect value")? as f32) };
            return Ok(QueryShape::Rect { min: Vec2::new(n(0)?, n(1)?), max: Vec2::new(n(2)?, n(3)?) });
        }
    }
    Ok(positional)
}

fn poly_bound_box(vertices: &[Vec2<f32>]) -> (Vec2<f32>, Vec2<f32>) {
    let mut min = Vec2::new(f32::MAX, f32::MAX);
    let mut max = Vec2::new(f32::MIN, f32::MIN);
    for v in vertices {
        min = Vec2::new(min.x.min(v.x), min.y.min(v.y));
        max = Vec2::new(max.x.max(v.x), max.y.max(v.y));
    }
    (min, max)
}

/// PolyF(RectF): min, (max.x, min.y), max, (min.x, max.y).
fn rect_poly(min: Vec2<f32>, max: Vec2<f32>) -> [Vec2<f32>; 4] {
    [min, Vec2::new(max.x, min.y), max, Vec2::new(min.x, max.y)]
}

/// Polygon::windingNumber.
fn poly_winding_number(vertices: &[Vec2<f32>], p: Vec2<f32>) -> i32 {
    let is_left = |p0: Vec2<f32>, p1: Vec2<f32>, p2: Vec2<f32>| (p1.x - p0.x) * (p2.y - p0.y) - (p2.x - p0.x) * (p1.y - p0.y);
    let mut wn = 0;
    for (i, &first) in vertices.iter().enumerate() {
        let second = vertices[(i + 1) % vertices.len()];
        if first.y <= p.y {
            if second.y > p.y && is_left(first, second, p) > 0.0 {
                wn += 1;
            }
        } else if second.y <= p.y && is_left(first, second, p) < 0.0 {
            wn -= 1;
        }
    }
    wn
}

/// Polygon::satIntersection(p).intersects, `this` = `own`:
/// Vanilla's one-sided projection test, kept exactly.
fn poly_sat_intersects(own: &[Vec2<f32>], other: &[Vec2<f32>]) -> bool {
    let mut overlap = f32::MAX;
    let mut accumulate = |axis: Vec2<f32>| {
        let low = own.iter().map(|v| axis.x * v.x + axis.y * v.y).fold(f32::MAX, f32::min);
        let high = other.iter().map(|v| axis.x * v.x + axis.y * v.y).fold(f32::MIN, f32::max);
        overlap = overlap.min(high - low);
    };
    // Vec2::rot90 is (-y, x).
    let normal = |from: Vec2<f32>, to: Vec2<f32>| -> Option<Vec2<f32>> {
        let side = Vec2::new(from.x - to.x, from.y - to.y);
        let length = (side.x * side.x + side.y * side.y).sqrt();
        (length > 0.0).then(|| Vec2::new(-side.y / length, side.x / length))
    };
    let mut previous = *own.last().expect("own poly");
    for &v in own {
        if let Some(n) = normal(previous, v) {
            accumulate(Vec2::new(-n.x, -n.y));
        }
        previous = v;
    }
    if let Some(&last) = other.last() {
        let mut previous = last;
        for &v in other {
            if let Some(n) = normal(previous, v) {
                accumulate(n);
            }
            previous = v;
        }
    }
    overlap > 0.0
}

fn segment_intersects_rect(begin: Vec2<f32>, end: Vec2<f32>, min: Vec2<f32>, max: Vec2<f32>) -> bool {
    let delta = Vec2::new(end.x - begin.x, end.y - begin.y);
    let mut low = 0.0f32;
    let mut high = 1.0f32;
    for (p, q) in [
        (-delta.x, begin.x - min.x),
        (delta.x, max.x - begin.x),
        (-delta.y, begin.y - min.y),
        (delta.y, max.y - begin.y),
    ] {
        if p == 0.0 {
            if q < 0.0 { return false; }
        } else {
            let t = q / p;
            if p < 0.0 { low = low.max(t); } else { high = high.min(t); }
            if low > high { return false; }
        }
    }
    true
}

/// Stagehand::makeStagehandCallbacks.
fn dispatch_stagehand(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    let frame = host.frame_mut(id)?;
    match name {
        "id" => Ok(json!(frame.entity_id)),
        "position" => Ok(vec_json(frame.transform.position)),
        "setPosition" => {
            let position = vec2_arg(args, 0)?;
            frame.transform.position = position;
            Ok(JsonValue::Null)
        }
        "die" => { frame.stagehand_dead = true; Ok(JsonValue::Null) }
        "typeName" => Ok(json!(frame.config.get("type").and_then(JsonValue::as_str).unwrap_or(frame.archetype.as_str()))),
        "setUniqueId" => {
            frame.unique_id = args.first().and_then(JsonValue::as_str).map(str::to_owned);
            Ok(JsonValue::Null)
        }
        _ => bail!("unsupported stagehand callback {name}"),
    }
}

fn dispatch_monster(
    host: &mut HostState,
    id: u64,
    name: &str,
    args: &[JsonValue],
) -> Result<JsonValue> {
    if matches!(
        name,
        "setDeathParticleBurst"
            | "setPhysicsForces"
            | "setDeathSound"
            | "setName"
            | "say"
            | "sayPortrait"
            | "setDisplayNametag"
            | "setInteractive"
            | "setDamageBar"
            | "setAnimationParameter"
            | "setDamageOnTouch"
            | "setAggressive"
            | "setActiveSkillName"
            | "setDropPool"
            | "setDamageSources"
            | "setDamageParts"
            | "setDamageTeam"
    ) {
        return host
            .frame_mut(id)?
            .creature
            .as_mut()
            .context("monster state not prepared")?
            .callback(name, args);
    }
    match name {
        "seed" => Ok(json!(host.frame(id)?.seed.to_string())),
        "type" => Ok(json!(host.frame(id)?.archetype)),
        "level" => Ok(json!(
            host.frame(id)?
                .creature
                .as_ref()
                .context("monster state not prepared")?
                .level
        )),
        "uniqueParameters" => Ok(host.frame(id)?.parameters.as_ref().clone()),
        "mouthPosition" => {
            let frame = host.frame(id)?;
            let creature = frame
                .creature
                .as_ref()
                .context("monster state not prepared")?;
            let mut offset = creature.mouth_offset;
            if frame.transform.facing < 0 {
                offset.x = -offset.x;
            }
            Ok(vec_json(Vec2::new(
                frame
                    .world
                    .geometry
                    .xwrap_f32(frame.transform.position.x + offset.x),
                frame.transform.position.y + offset.y,
            )))
        }
        "setUniqueId" => {
            host.frame_mut(id)?.unique_id =
                args.first().and_then(JsonValue::as_str).map(str::to_owned);
            Ok(JsonValue::Null)
        }
        "toAbsolutePosition" => Ok(absolute_position(host.frame(id)?, vec2_arg(args, 0)?)),
        "flyTo" => {
            let target = vec2_arg(args, 0)?;
            let (position, geometry) = {
                let frame = host.frame(id)?;
                (frame.transform.position, frame.world.geometry)
            };
            host.context_mut(id)?.controls.fly = Some(Vec2::new(
                geometry.diff_f32(target.x, position.x),
                target.y - position.y,
            ));
            Ok(JsonValue::Null)
        }
        _ => bail!("unsupported monster callback {name}"),
    }
}

fn dispatch_npc(
    host: &mut HostState,
    id: u64,
    name: &str,
    args: &[JsonValue],
) -> Result<JsonValue> {
    // Npc::makeNpcCallbacks.
    let root = host.root.clone();
    let opt_string = |index: usize| -> Option<String> { args.get(index).and_then(JsonValue::as_str).map(str::to_owned) };
    // String::replaceTags(tags, false): unknown tags stay.
    let tagged = |line: &str, tags: Option<&JsonValue>| -> String {
        let mut text = line.to_owned();
        if let Some(tags) = tags.and_then(JsonValue::as_object) {
            for (tag, value) in tags {
                let value = match value { JsonValue::String(v) => v.clone(), JsonValue::Null => continue, other => other.to_string() };
                text = text.replace(&format!("<{tag}>"), &value);
            }
        }
        text
    };
    match name {
        "seed" => return Ok(json!(host.frame(id)?.creature.as_ref().and_then(|c| c.npc.as_ref()).map_or(host.frame(id)?.seed, |n| n.seed))),
        "toAbsolutePosition" => return Ok(absolute_position(host.frame(id)?, vec2_arg(args, 0)?)),
        "setPersistent" => { host.frame_mut(id)?.persistent = bool_arg(args, 0)?; return Ok(JsonValue::Null); }
        "setKeepAlive" => { host.frame_mut(id)?.keep_alive = bool_arg(args, 0)?; return Ok(JsonValue::Null); }
        "setUniqueId" => { host.frame_mut(id)?.unique_id = opt_string(0); return Ok(JsonValue::Null); }
        "energy" => return Ok(json!(host.frame(id)?.status.stats.resource("energy"))),
        "maxEnergy" => return Ok(host.frame(id)?.status.stats.resource_max("energy")?.map_or(JsonValue::Null, |v| json!(v))),
        "aimPosition" => {
            let frame = host.frame(id)?;
            let npc = frame.creature.as_ref().and_then(|c| c.npc.as_ref()).context("npc callbacks require an NPC")?;
            let p = frame.transform.position;
            return Ok(json!([frame.world.geometry.xwrap_f32(p.x + npc.aim[0]), p.y + npc.aim[1]]));
        }
        "setAimPosition" => {
            let target = vec2_arg(args, 0)?;
            let frame = host.frame_mut(id)?;
            let p = frame.transform.position;
            let dx = frame.world.geometry.diff_f32(target.x, p.x);
            let npc = frame.creature.as_mut().and_then(|c| c.npc.as_mut()).context("npc callbacks require an NPC")?;
            npc.aim = [dx, target.y - p.y];
            return Ok(JsonValue::Null);
        }
        "setLounging" => {
            let entity = args.first().and_then(JsonValue::as_f64).context("setLounging requires an entity id")? as i32;
            let index = args.get(1).and_then(JsonValue::as_f64).unwrap_or(0.0).max(0.0) as usize;
            let frame = host.frame(id)?;
            let free = frame.world.environment.lounge_anchor(entity, index).is_some()
                && frame.world.environment.entities_lounging_in(entity, index).next().is_none();
            if !free { return Ok(json!(false)); }
            dispatch_mcontroller(host, id, "setAnchorState", &[json!(entity), json!(index)])?;
            return Ok(json!(true));
        }
        "resetLounging" => { dispatch_mcontroller(host, id, "resetAnchorState", &[])?; return Ok(JsonValue::Null); }
        "isLounging" | "loungingIn" => {
            let frame = host.frame(id)?;
            let state = frame.movement_runtime.actor.as_ref().and_then(|a| a.anchor_state);
            let lounging = state.filter(|(entity, index)| frame.world.environment.lounge_anchor(*entity, *index).is_some());
            return Ok(match name { "isLounging" => json!(lounging.is_some()), _ => lounging.map_or(JsonValue::Null, |(e, _)| json!(e)) });
        }
        _ => {}
    }
    let frame = host.frame_mut(id)?;
    let creature = frame.creature.as_mut().context("npc callbacks require an NPC")?;
    let npc = creature.npc.as_mut().context("npc callbacks require an NPC")?;
    Ok(match name {
        "species" => json!(npc.species),
        "gender" => npc.identity.get("gender").cloned().unwrap_or(json!("male")),
        "humanoidIdentity" => npc.identity.clone(),
        "npcType" => json!(npc.type_name),
        "level" => json!(npc.level),
        "dropPools" => json!(npc.drop_pools),
        "setDropPools" => {
            npc.drop_pools = args.first().and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default();
            JsonValue::Null
        }
        "say" | "sayPortrait" => {
            let line = string_arg(args, 0)?.into_owned();
            let (portrait, tags, config) = if name == "say" {
                (String::new(), args.get(1), args.get(2))
            } else {
                (string_arg(args, 1)?.into_owned(), args.get(2), args.get(3))
            };
            let line = tagged(&line, tags);
            if line.is_empty() { json!(false) } else {
                npc.add_chat_message(line, config.cloned().unwrap_or(JsonValue::Null), portrait);
                json!(true)
            }
        }
        "emote" => { npc.add_emote(&*string_arg(args, 0)?)?; JsonValue::Null }
        "dance" => {
            let root = root.context("npc.dance requires assets")?;
            npc.set_dance(&root, opt_string(0))?;
            JsonValue::Null
        }
        "setInteractive" => { creature.interactive = bool_arg(args, 0)?; JsonValue::Null }
        "setOfferedQuests" => {
            npc.offered_quests_wire = crate::entity::quest_wire::encode_offered_quests(args.first())?;
            npc.offered_quests = args.first().cloned().unwrap_or(json!([]));
            JsonValue::Null
        }
        "setTurnInQuests" => {
            let mut list: Vec<String> = args.first().and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default();
            list.sort();
            list.dedup();
            npc.turn_in_quests = list;
            JsonValue::Null
        }
        "setItemSlot" => {
            let root = root.context("npc.setItemSlot requires assets")?;
            let descriptor = crate::root::ItemDescriptor::parse(args.get(1).unwrap_or(&JsonValue::Null))?;
            json!(npc.set_item_slot(&root, &*string_arg(args, 0)?, descriptor))
        }
        "getItemSlot" => npc.item_slot(&*string_arg(args, 0)?),
        "disableWornArmor" => {
            let disable = bool_arg(args, 0)?;
            if npc.disable_worn_armor && !disable { if let Some(root) = root.as_ref() { npc.refresh_armor_effects(root); } }
            npc.disable_worn_armor = disable;
            JsonValue::Null
        }
        // ToolUser fire state; the hand items act once server ActiveItems exist.
        "beginPrimaryFire" => { npc.firing[0] = true; JsonValue::Null }
        "beginAltFire" => { npc.firing[1] = true; JsonValue::Null }
        "endPrimaryFire" => { npc.firing[0] = false; JsonValue::Null }
        "endAltFire" => { npc.firing[1] = false; JsonValue::Null }
        "setShifting" => { npc.shifting = bool_arg(args, 0)?; JsonValue::Null }
        "setDamageOnTouch" => { creature.damage_on_touch = bool_arg(args, 0)?; JsonValue::Null }
        "setDeathParticleBurst" => { npc.death_particle = opt_string(0); JsonValue::Null }
        "setStatusText" => { npc.status_text = opt_string(0); JsonValue::Null }
        "setDisplayNametag" => { creature.display_nametag = bool_arg(args, 0)?; JsonValue::Null }
        "setDamageTeam" => {
            let team = crate::combat::EntityDamageTeam::from_json(args.first().context("setDamageTeam requires a team")?)?;
            creature.team_type = team.team_type as u8;
            creature.team = team.team;
            JsonValue::Null
        }
        "setAggressive" => { creature.aggressive = bool_arg(args, 0)?; JsonValue::Null }
        _ => bail!("unsupported npc callback {name}"),
    })
}

/// `ActiveItem::makeActiveItemCallbacks`, `makeItemCallbacks`, item
/// `config` (instanceValue) and the item animator, for an NPC hand item.
fn dispatch_active_item(host: &mut HostState, id: u64, namespace: &str, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    let hand = match host.context(id)?.effect_name.as_deref() { Some("alt") => 1usize, _ => 0usize };
    let root = host.root.clone();
    let root = || root.as_ref().context("ActiveItem callbacks require assets");
    let frame = host.frame_mut(id)?;
    let position = frame.transform.position;
    let geometry = frame.world.geometry;
    let entity_id = frame.entity_id;
    let power = frame.status.stats.stat("powerMultiplier");
    let creature = frame.creature.as_mut().context("ActiveItem owner has no actor state")?;
    let team = crate::combat::EntityDamageTeam::from_wire(creature.team_type, creature.team)?;
    let npc = creature.npc.as_mut().context("ActiveItem owner is not an NPC")?;
    let aim = [geometry.xwrap_f32(position.x + npc.aim[0]), position.y + npc.aim[1]];
    let pose = npc.pose;
    let facing = npc.pose.facing;
    let arms = npc.arms.clone();
    let item = npc.active_items[hand].as_deref_mut().context("ActiveItem context without its hand item")?;
    let opt_string = |i: usize| args.get(i).and_then(JsonValue::as_str).map(str::to_owned);
    let num = |i: usize| -> Result<f32> { args.get(i).and_then(JsonValue::as_f64).map(|v| v as f32).context("number argument") };
    let poly_list = |v: Option<&JsonValue>| -> Result<Vec<Vec<[f32; 2]>>> {
        let Some(list) = v.and_then(JsonValue::as_array) else { return Ok(Vec::new()); };
        list.iter().map(|poly| poly.as_array().context("poly must be a list").and_then(|points| points.iter().map(|p| {
            let a = p.as_array().context("poly point")?;
            Ok([a.first().and_then(JsonValue::as_f64).context("x")? as f32, a.get(1).and_then(JsonValue::as_f64).context("y")? as f32])
        }).collect())).collect()
    };
    let sources = |v: Option<&JsonValue>| -> Result<Vec<crate::combat::DamageSource>> {
        match v.and_then(JsonValue::as_array) {
            Some(list) => list.iter().map(crate::combat::DamageSource::from_json).collect(),
            None => Ok(Vec::new()),
        }
    };
    let forces = |v: Option<&JsonValue>| -> Result<Vec<JsonValue>> {
        let list = v.and_then(JsonValue::as_array).cloned().unwrap_or_default();
        // Validate like jsonToPhysicsForceRegion.
        for region in &list { crate::entity::physics::force_regions::ForceRegion::from_json(region)?; }
        Ok(list)
    };
    // aimAngle helpers: toTarget from the hand rotation center.
    let to_target = |target: [f32; 2]| -> [f32; 2] {
        let center = pose.arm_position(&arms, hand, pose.facing, 0.0, [0.0, 0.0]);
        [geometry.diff_f32(target[0], position.x + center[0]), target[1] - (position.y + center[1])]
    };
    match namespace {
        "config" => {
            let key = &*string_arg(args, 0)?;
            let default = args.get(1).cloned().unwrap_or(JsonValue::Null);
            return Ok(json_query(item.instance.as_ref(), key)?.cloned().filter(|v| !v.is_null()).unwrap_or(default));
        }
        "animator" => return item.animator.callback(name, args),
        "item" => {
            let value = |key: &str| item.instance.get(key).cloned().unwrap_or(JsonValue::Null);
            return Ok(match name {
                "name" => json!(item.name),
                "count" => json!(item.count),
                "setCount" => { item.count = args.first().and_then(JsonValue::as_u64).unwrap_or(item.count); json!(0) }
                "maxStack" => item.instance.get("maxStack").cloned().unwrap_or(json!(root()?.items().default_max_stack())),
                "matches" => {
                    let other = crate::root::ItemDescriptor::parse(args.first().unwrap_or(&JsonValue::Null))?;
                    let exact = args.get(1).and_then(JsonValue::as_bool).unwrap_or(false);
                    json!(item.descriptor().matches(&other, exact))
                }
                "consume" => {
                    let n = args.first().and_then(JsonValue::as_u64).unwrap_or(0);
                    if n <= item.count { item.count -= n; json!(true) } else { json!(false) }
                }
                "empty" => json!(item.count == 0),
                "descriptor" => item.descriptor().to_json(),
                "description" => value("description"),
                "friendlyName" => value("shortdescription"),
                "rarity" => json!(match value("rarity").as_str().unwrap_or("common").to_ascii_lowercase().as_str() {
                    "uncommon" => 1, "rare" => 2, "legendary" => 3, "essential" => 4, _ => 0 }),
                "rarityString" => json!(value("rarity").as_str().unwrap_or("common").to_ascii_lowercase()),
                // Item::price is the price of the whole stack.
                "price" => {
                    let price = item.instance.get("price").and_then(JsonValue::as_f64).map_or(root()?.items().default_price(), |price| price as u64);
                    json!(price.saturating_mul(item.count))
                }
                "fuelAmount" => item.instance.get("fuelAmount").cloned().unwrap_or(json!(0)),
                "largeImage" => match value("largeImage").as_str() {
                    Some(image) => json!(crate::assets::AssetReference::relative_to(&item.directory, image)?.join()),
                    None => json!(""),
                },
                "tooltipKind" => item.instance.get("tooltipKind").cloned().unwrap_or(json!("")),
                "category" => item.instance.get("category").cloned().unwrap_or(json!("")),
                "pickupSound" => {
                    let own = item.config.get("pickupSounds").and_then(JsonValue::as_array).filter(|sounds| !sounds.is_empty());
                    let sounds = own.or_else(|| root().ok()?.items().default_pickup_sounds().as_array()).cloned().unwrap_or_default();
                    if sounds.is_empty() { json!("") } else { sounds[(crate::worldgen::random::process_u64() % sounds.len() as u64) as usize].clone() }
                }
                "twoHanded" => json!(item.two_handed),
                "timeToLive" => item.instance.get("timeToLive").cloned().unwrap_or(json!(root()?.items().default_time_to_live())),
                "learnBlueprintsOnPickup" => item.instance.get("learnBlueprintsOnPickup").cloned().unwrap_or(json!([])),
                "hasItemTag" => {
                    let tag = &*string_arg(args, 0)?;
                    json!(item.instance.get("itemTags").and_then(JsonValue::as_array).is_some_and(|t| t.iter().any(|v| v.as_str() == Some(tag))))
                }
                "pickupQuestTemplates" => item.instance.get("pickupQuestTemplates").cloned().unwrap_or(json!([])),
                "iconDrawables" | "dropDrawables" => {
                    let mut drawables = item.icon_drawables(root()?.as_ref())?;
                    // One tile is eight pixels.
                    if name == "dropDrawables" { for drawable in &mut drawables { drawable.scale(1.0 / 8.0); } }
                    drawables.iter().map(|drawable| drawable.to_json()).collect()
                }
                _ => bail!("unsupported item callback {name}"),
            });
        }
        _ => {}
    }
    Ok(match name {
        "ownerEntityId" => json!(entity_id),
        "ownerTeam" => team.to_json(),
        "ownerAimPosition" => json!(aim),
        "ownerPowerMultiplier" => json!(power),
        "fireMode" => json!(crate::entity::active_item::FIRE_MODES[item.current_fire_mode]),
        "hand" => json!(if hand == 0 { "primary" } else { "alt" }),
        "handPosition" => {
            let offset = match args.first() { Some(JsonValue::Array(a)) => [a.first().and_then(JsonValue::as_f64).unwrap_or(0.0) as f32, a.get(1).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32], _ => [0.0, 0.0] };
            json!(pose.hand_position(&arms, hand, item.arm_angle, offset))
        }
        "aimAngleAndDirection" | "aimAngle" => {
            let vertical = num(0)?;
            let target = vec2_arg(args, 1)?;
            let t = to_target([target.x, target.y]);
            let dist = (t[0] * t[0] + t[1] * t[1]).sqrt();
            let adjust = -(if dist > 0.0 { vertical / dist } else { 1.0f32.copysign(vertical) }).clamp(-1.0, 1.0).asin();
            let angle = t[1].atan2(t[0]);
            if name == "aimAngle" { json!(angle + adjust) } else {
                // getAngleSide(angle, false).
                use std::f32::consts::PI;
                let mut a = angle;
                let mut direction = 1;
                if a > PI / 2.0 { direction = -1; a = PI - a; } else if a < -PI / 2.0 { direction = -1; a = -PI - a; }
                json!([a + adjust, direction])
            }
        }
        "setHoldingItem" => { item.holding_item = bool_arg(args, 0)?; JsonValue::Null }
        "setBackArmFrame" => { item.back_arm_frame = opt_string(0); JsonValue::Null }
        "setFrontArmFrame" => { item.front_arm_frame = opt_string(0); JsonValue::Null }
        "setTwoHandedGrip" => { item.two_handed_grip = bool_arg(args, 0)?; JsonValue::Null }
        "setRecoil" => { item.recoil = bool_arg(args, 0)?; JsonValue::Null }
        "setOutsideOfHand" => { item.outside_of_hand = bool_arg(args, 0)?; JsonValue::Null }
        "setArmAngle" => { item.arm_angle = num(0)?; JsonValue::Null }
        // directionOf(float): negative -> Left.
        "setFacingDirection" => { item.facing_direction = Some(if num(0)? < 0.0 { -1 } else { 1 }); JsonValue::Null }
        "setDamageSources" => { item.damage_sources = sources(args.first())?; JsonValue::Null }
        "setItemDamageSources" => { item.item_damage_sources = sources(args.first())?; JsonValue::Null }
        "setShieldPolys" => { item.shield_polys = poly_list(args.first())?; JsonValue::Null }
        "setItemShieldPolys" => { item.item_shield_polys = poly_list(args.first())?; JsonValue::Null }
        "setForceRegions" => { item.force_regions = forces(args.first())?; JsonValue::Null }
        "setItemForceRegions" => { item.item_force_regions = forces(args.first())?; JsonValue::Null }
        "setScriptedAnimationParameter" => {
            item.scripted_animation_parameters.insert(string_arg(args, 0)?.into_owned(), args.get(1).cloned().unwrap_or(JsonValue::Null));
            JsonValue::Null
        }
        "setInventoryIcon" => { item.set_instance_value("inventoryIcon", json!(&*string_arg(args, 0)?)); JsonValue::Null }
        "setInstanceValue" => { item.set_instance_value(&*string_arg(args, 0)?, args.get(1).cloned().unwrap_or(JsonValue::Null)); JsonValue::Null }
        "emote" => { npc.add_emote(&*string_arg(args, 0)?)?; JsonValue::Null }
        // Client / Player-only owner hooks: no server effect for NPC owners.
        "setCursor" | "setCameraFocusEntity" => JsonValue::Null,
        "interact" => {
            let action = args.first().and_then(JsonValue::as_str).unwrap_or("");
            if !INTERACT_ACTIONS.contains(&action) { bail!("Key '{action}' not found in Map::get()"); }
            JsonValue::Null
        }
        // Implemented in the shared-VM prelude so Lua arguments/results keep
        // their types and the host mutex is released before invoking Lua.
        "callOtherHandScript" => bail!("callOtherHandScript requires the shared Lua context adapter"),
        _ => bail!("unsupported activeItem callback {name}"),
    })
}

/// `InteractActionTypeNames`.
const INTERACT_ACTIONS: &[&str] = &[
    "None", "OpenContainer", "SitDown", "OpenCraftingInterface", "OpenSongbookInterface", "OpenNpcCraftingInterface",
    "OpenMerchantInterface", "OpenAiInterface", "OpenTeleportDialog", "ShowPopup", "ScriptPane", "Message",
];

/// `Monster/Npc::getAbsolutePosition`; only the Monster's rotates.
fn absolute_position(frame: &ExecutionFrame, mut p: Vec2<f32>) -> JsonValue {
    if frame.transform.facing < 0 { p.x = -p.x; }
    let rotation = frame.movement_runtime.actor.as_ref().map_or(0.0, |actor| actor.mc.rotation);
    if rotation != 0.0 && frame.creature.as_ref().is_some_and(|creature| creature.npc.is_none()) {
        let (sin, cos) = rotation.sin_cos();
        p = Vec2::new(p.x * cos - p.y * sin, p.x * sin + p.y * cos);
    }
    let base = frame.transform.position;
    vec_json(Vec2::new(frame.world.geometry.xwrap_f32(base.x + p.x), base.y + p.y))
}

fn optional_i32_arg(args: &[JsonValue], index: usize) -> Result<Option<i32>> {
    match args.get(index) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(_) => Ok(Some(i32_arg(args, index)?)),
    }
}
fn ephemeral_effect_arguments(args: &[JsonValue]) -> Result<(EphemeralStatusEffect, Option<i32>)> {
    let effect = string_arg(args, 0)?.into_owned();
    if effect.trim().is_empty() {
        bail!("ephemeral status effect cannot be empty");
    }
    let duration = match args.get(1) {
        None | Some(JsonValue::Null) => None,
        Some(_) => Some(f32_arg(args, 1)?),
    };
    Ok((
        EphemeralStatusEffect { effect, duration },
        optional_i32_arg(args, 2)?,
    ))
}

fn string_arg(args: &[JsonValue], index: usize) -> Result<Cow<'_, str>> {
    args.get(index).and_then(convert::text)
        .with_context(|| format!("argument {} must be a string", index + 1))
}
fn f32_arg(args: &[JsonValue], index: usize) -> Result<f32> {
    let value = args.get(index).and_then(convert::float)
        .with_context(|| format!("argument {} must be numeric", index + 1))? as f32;
    if !value.is_finite() {
        bail!("argument {} must be finite", index + 1)
    }
    Ok(value)
}
fn json_integer(value: &JsonValue) -> Option<i64> { convert::integer(value) }
/// LuaIntConverter<unsigned>: a negative number wraps, so
/// `script.setUpdateDelta(-1)` practically never updates again.
fn u32_arg(args: &[JsonValue], index: usize) -> Result<u32> {
    args.get(index).and_then(json_integer).map(|value| value as u32)
        .with_context(|| format!("argument {} must be an integer", index + 1))
}
/// An entity id or small number. Vanilla narrows without a check, so an
/// impossible value is one that nothing has.
fn i32_arg(args: &[JsonValue], index: usize) -> Result<i32> {
    args.get(index).and_then(json_integer)
        .map(|value| i32::try_from(value).unwrap_or(if value == i64::MIN { i32::MIN } else { value as i32 }))
        .with_context(|| format!("argument {} must be integer", index + 1))
}
fn i8_arg(args: &[JsonValue], index: usize) -> Result<i8> {
    let value = i32_arg(args, index)?;
    i8::try_from(value).context("integer argument outside i8 range")
}
/// LuaConverter<bool>: nil is false, a boolean itself, any other value true.
fn bool_arg(args: &[JsonValue], index: usize) -> Result<bool> {
    Ok(convert::boolean(args.get(index)))
}
/// Maybe<bool>: nil is the default, otherwise LuaConverter<bool>.
fn bool_arg_default(args: &[JsonValue], index: usize, default: bool) -> Result<bool> {
    Ok(match args.get(index) {
        None | Some(JsonValue::Null) => default,
        Some(JsonValue::Bool(value)) => *value,
        Some(_) => true,
    })
}
fn array_arg<'a>(args: &'a [JsonValue], index: usize) -> Result<&'a Vec<JsonValue>> {
    static EMPTY: Vec<JsonValue> = Vec::new();
    match args.get(index) {
        Some(JsonValue::Array(array)) => Ok(array),
        // An empty Lua table has no array/object shape; Vanilla's
        // LuaConverter<JsonArray> accepts it (`status.setPersistentEffects(c, {})`).
        Some(JsonValue::Object(object)) if object.is_empty() => Ok(&EMPTY),
        _ => bail!("argument {} must be an array", index + 1),
    }
}
fn vec2_arg(args: &[JsonValue], index: usize) -> Result<Vec2<f32>> {
    let [x, y] = args.get(index).and_then(convert::vec2)
        .with_context(|| format!("argument {} must be a 2-element vector", index + 1))?;
    if !x.is_finite() || !y.is_finite() {
        bail!("argument {} must be finite", index + 1)
    }
    Ok(Vec2::new(x, y))
}
fn nonnegative_arg(args: &[JsonValue], index: usize) -> Result<f32> {
    let value = f32_arg(args, index)?;
    if value < 0.0 {
        bail!("argument {} must be non-negative", index + 1);
    }
    Ok(value)
}
fn direction_arg(args: &[JsonValue], index: usize) -> Result<i8> {
    match args.get(index) {
        None | Some(JsonValue::Null) => Ok(0),
        _ => {
            let value = f32_arg(args, index)?;
            Ok(if value > 0.0 {
                1
            } else if value < 0.0 {
                -1
            } else {
                0
            })
        }
    }
}
fn vec_json(value: Vec2<f32>) -> JsonValue {
    json!([value.x, value.y])
}
fn approach(current: f32, target: f32, maximum_delta: f32) -> f32 {
    if current < target {
        (current + maximum_delta).min(target)
    } else {
        (current - maximum_delta).max(target)
    }
}

/// `Json::query` with a default: only a malformed path is an error.
fn json_query<'a>(value: &'a JsonValue, path: &str) -> Result<Option<&'a JsonValue>> {
    crate::assets::star_json::find_star_json(value, path)
}

fn envelope<T: Serialize>(result: Result<T>) -> String {
    match result {
        Ok(value) => {
            serde_json::to_string(&json!({"ok":true,"value":value})).unwrap_or_else(|error| {
                format!(r#"{{"ok":false,"error":"host response serialization failed: {error}"}}"#)
            })
        }
        Err(error) => serde_json::to_string(&json!({"ok":false,"error":format!("{error:#}")}))
            .unwrap_or_else(|_| r#"{"ok":false,"error":"host operation failed"}"#.to_owned()),
    }
}

fn decode_lua_response(source: &str, operation: &str) -> Result<Option<JsonValue>> {
    Ok(decode_lua_response_value(source, operation)?.get("value").cloned())
}

/// The whole `{ok, value, absent}` response of a successful call.
fn decode_lua_response_value(source: &str, operation: &str) -> Result<JsonValue> {
    let value: JsonValue = serde_json::from_str(source)
        .with_context(|| format!("decode gameplay Lua {operation} response"))?;
    if value.get("ok").and_then(JsonValue::as_bool) == Some(true) {
        Ok(value)
    } else {
        bail!(
            "gameplay Lua {operation} failed: {}",
            value
                .get("error")
                .and_then(JsonValue::as_str)
                .unwrap_or("unknown Lua error")
        )
    }
}

const SHARED_CONTEXT_PRELUDE: &str = r#"
-- Private library copies: scripts share, and may change, the public ones.
local string, table, math, coroutine, load =
  __sb_private.string, __sb_private.table, __sb_private.math, __sb_private.coroutine, __sb_private.load
local contexts = {}

local function result(ok, value)
  if ok then return __sb_json_encode({ok = true, value = value}) end
  return __sb_json_encode({ok = false, error = tostring(value)})
end

-- Vanilla LuaRoot caches compiled scripts: compile each once per VM, then
-- give every context its own instance over its own globals.
local compiled_scripts = {}
local function script_chunk(ctx, path)
  local template = compiled_scripts[path]
  if not template then
    local descriptor = __sb_host_value(__sb_load_asset_module(path), 3)
    local compile_error
    template, compile_error = load(descriptor.source, '@' .. descriptor.path, 't', {})
    if not template then error(compile_error, 3) end
    compiled_scripts[path] = template
  end
  return __flux_instantiate_chunk(template, ctx.env)
end

-- Vanilla BehaviorState / Blackboard (BehaviorState,
-- LuaGameConverters), run inside the VM next to the Lua node
-- functions. Trees come from the Rust BehaviorDatabase once per tree id.
local behavior_trees = {}
local BEHAVIOR_TYPES = {'json', 'entity', 'position', 'vec2', 'number', 'bool', 'list', 'table', 'string'}

local function behavior_copy(value)
  if type(value) ~= 'table' then return value end
  local copy = {}
  for k, v in pairs(value) do copy[k] = behavior_copy(v) end
  local mt = getmetatable(value)
  if type(mt) == 'table' then
    local mt_copy = {}
    for k, v in pairs(mt) do mt_copy[k] = (k == '__nils' and type(v) == 'table') and behavior_copy(v) or v end
    setmetatable(copy, mt_copy)
  end
  return copy
end

-- LuaConverter<NodeStatus>
local function behavior_status(value)
  if type(value) == 'boolean' then return value and 'success' or 'failure' end
  return 'running'
end
local function behavior_status_lua(status)
  if status == 'success' then return true elseif status == 'failure' then return false end
  return nil
end

local BLACKBOARD = {}
BLACKBOARD.__index = BLACKBOARD

local function board_slot(board, kind)
  local slot = board._board[kind]
  if slot == nil then error('unknown blackboard type ' .. tostring(kind), 3) end
  return slot
end

function BLACKBOARD:get(kind, key) return board_slot(self, kind)[key] end
function BLACKBOARD:set(kind, key, value)
  board_slot(self, kind)[key] = value
  local inputs = self._input[kind][key]
  if inputs then
    for _, input in ipairs(inputs) do self._parameters[input[1]][input[2]] = value end
  end
  -- dumb special case for setting number outputs to vec2 inputs
  if kind == 'number' then
    local vector_inputs = self._vector_input[key]
    if vector_inputs then
      for _, input in ipairs(vector_inputs) do input[2][input[1]] = value end
    end
  end
end
for _, pair in ipairs({{'Entity', 'entity'}, {'Position', 'position'}, {'Vec2', 'vec2'}, {'Number', 'number'},
    {'Bool', 'bool'}, {'List', 'list'}, {'Table', 'table'}, {'String', 'string'}}) do
  local kind = pair[2]
  BLACKBOARD['get' .. pair[1]] = function(self, key) return self._board[kind][key] end
  BLACKBOARD['set' .. pair[1]] = function(self, key, value) return BLACKBOARD.set(self, kind, key, value) end
end

local function new_blackboard()
  local board = setmetatable({_board = {}, _input = {}, _parameters = {}, _vector_input = {}, _ephemeral = {}}, BLACKBOARD)
  for _, kind in ipairs(BEHAVIOR_TYPES) do board._board[kind] = {}; board._input[kind] = {} end
  return board
end

-- Blackboard::parameters
local function board_parameters(board, parameters, node_id)
  local cached = board._parameters[node_id]
  if cached then return cached end
  local result = {}
  for name, parameter in pairs(parameters) do
    if parameter.k ~= nil then
      local inputs = board._input[parameter.t]
      if inputs[parameter.k] == nil then inputs[parameter.k] = {} end
      table.insert(inputs[parameter.k], {node_id, name})
      result[name] = board._board[parameter.t][parameter.k]
    elseif parameter.v ~= nil then
      local value = parameter.v
      if parameter.t == 'vec2' then
        if type(value) ~= 'table' then error(string.format('Vec2 parameter not of array type for key %s', name), 0) end
        local vector = {}
        for i = 1, 2 do
          if type(value[i]) == 'string' then
            local key = value[i]
            if board._vector_input[key] == nil then board._vector_input[key] = {} end
            table.insert(board._vector_input[key], {i, vector})
            vector[i] = board._board.number[key]
          else
            vector[i] = behavior_copy(value[i])
          end
        end
        result[name] = vector
      else
        result[name] = behavior_copy(value)
      end
    end
  end
  board._parameters[node_id] = result
  return result
end

-- Blackboard::setOutput
local function board_set_output(board, node, output)
  for name, out in pairs(node.o or {}) do
    if out.k ~= nil then
      board:set(out.t, out.k, output[name])
      if out.e then board._ephemeral[out.t .. '\0' .. out.k] = {out.t, out.k} end
    end
  end
end

local behavior_run_node

local function behavior_run_action(state, node, holder)
  local ok, first, second
  if holder.s == nil then
    local parameters = board_parameters(state.board, node.p, node.id)
    local thread = coroutine.create(state.functions[node.n])
    ok, first, second = coroutine.resume(thread, parameters, state.board, node.id, state.last_dt)
    if not ok then
      error(string.format('Lua Exception caught running action node %s in behavior %s: %s', node.n, state.tree.name, tostring(first)), 0)
    end
    local status = behavior_status(first)
    if status ~= 'success' and status ~= 'failure' then holder.s = {thread = thread} end
  else
    ok, first, second = coroutine.resume(holder.s.thread, state.last_dt)
    if not ok then
      error(string.format('Lua Exception caught resuming action node %s in behavior %s: %s', node.n, state.tree.name, tostring(first)), 0)
    end
  end
  if type(second) == 'table' then board_set_output(state.board, node, second) end
  return behavior_status(first)
end

local function behavior_run_decorator(state, node, holder)
  local status = 'running'
  if holder.s == nil then
    local parameters = board_parameters(state.board, node.p, node.id)
    local thread = coroutine.create(state.functions[node.n])
    local ok, value = coroutine.resume(thread, parameters, state.board, node.id)
    if not ok then
      error(string.format('Lua Exception caught initializing decorator node %s in behavior %s: %s', node.n, state.tree.name, tostring(value)), 0)
    end
    status = behavior_status(value)
    if status == 'success' or status == 'failure' then return status end
    holder.s = {thread = thread, child = {}}
  end
  local decorator = holder.s
  -- decorator runs its child on yield and is resumed with the child's status
  while status == 'running' do
    local child_status = behavior_run_node(state, node.c, decorator.child)
    if child_status == 'success' or child_status == 'failure' then
      local ok, value = coroutine.resume(decorator.thread, behavior_status_lua(child_status))
      if not ok then
        error(string.format('Lua Exception caught resuming decorator node %s in behavior %s: %s', node.n, state.tree.name, tostring(value)), 0)
      end
      status = behavior_status(value)
    else
      return 'running'
    end
  end
  return status
end

local function composite_state(holder, count, index)
  if holder.s == nil then
    local children = {}
    for i = 1, count do children[i] = {} end
    holder.s = {index = index or 1, children = children}
  end
  return holder.s
end

local function behavior_run_composite(state, node, holder)
  local children = node.c or {}
  local count = #children
  local kind = node.k
  if kind == 'sequence' then
    local composite = composite_state(holder, count)
    while composite.index <= count do
      local status = behavior_run_node(state, children[composite.index], composite.children[composite.index])
      if status == 'failure' or status == 'running' then return status end
      composite.index = composite.index + 1
    end
    return 'success'
  elseif kind == 'selector' then
    local composite = composite_state(holder, count)
    while composite.index <= count do
      local status = behavior_run_node(state, children[composite.index], composite.children[composite.index])
      if status == 'success' or status == 'running' then return status end
      composite.index = composite.index + 1
    end
    return 'failure'
  elseif kind == 'parallel' then
    local composite = composite_state(holder, count)
    local failed, succeeded = 0, 0
    for i = 1, count do
      local status = behavior_run_node(state, children[i], composite.children[i])
      if status == 'success' then succeeded = succeeded + 1 elseif status == 'failure' then failed = failed + 1 end
      if succeeded >= node.s or failed >= node.f then
        return succeeded >= node.s and 'success' or 'failure'
      end
    end
    return 'running'
  elseif kind == 'dynamic' then
    local composite = composite_state(holder, count)
    local i = 1
    while i <= composite.index do
      local child = children[i]
      if child == nil then error('Dynamic node child index out of range', 0) end
      local status = behavior_run_node(state, child, composite.children[i])
      if status == 'failure' and i == composite.index then composite.index = composite.index + 1 end
      if i < composite.index and (status == 'success' or status == 'running') then
        local abandoned = composite.children[composite.index]
        if abandoned then abandoned.s = nil end
        composite.index = i
      end
      if status == 'success' or composite.index > count then return status end
      i = i + 1
    end
    return 'running'
  elseif kind == 'randomize' then
    if count == 0 then error('Randomize node has no children', 0) end
    local composite = composite_state(holder, count, math.random(1, count))
    return behavior_run_node(state, children[composite.index], composite.children[composite.index])
  end
  error('Unable to run composite node type ' .. tostring(kind), 0)
end

behavior_run_node = function(state, node, holder)
  local status
  if node.k == 'action' then status = behavior_run_action(state, node, holder)
  elseif node.k == 'decorator' then status = behavior_run_decorator(state, node, holder)
  else status = behavior_run_composite(state, node, holder) end
  if status ~= 'running' then holder.s = nil end
  return status
end

local BEHAVIOR_STATE = {}
BEHAVIOR_STATE.__index = BEHAVIOR_STATE

-- BehaviorState::run: ephemerals are only managed by the owning behavior.
function BEHAVIOR_STATE:run(dt)
  self.last_dt = dt
  local ephemeral = nil
  if self.owned then
    ephemeral = self.board._ephemeral
    self.board._ephemeral = {}
  end
  local status = behavior_run_node(self, self.tree.root, self.root_holder)
  if ephemeral then
    for id, pair in pairs(ephemeral) do
      if self.board._ephemeral[id] == nil then self.board:set(pair[1], pair[2], nil) end
    end
  end
  return behavior_status_lua(status)
end
function BEHAVIOR_STATE:clear() self.root_holder.s = nil end
function BEHAVIOR_STATE:blackboard() return self.board end

local function new_behavior_state(ctx, tree_id, context, blackboard)
  if type(context) ~= 'table' then error('behavior context must be a table', 3) end
  local tree = behavior_trees[tree_id]
  if tree == nil then
    tree = __flux_gameplay_call_v(ctx.id, 'behavior.__tree', tree_id)
    behavior_trees[tree_id] = tree
  end
  local board = (getmetatable(blackboard) == BLACKBOARD) and blackboard or nil
  local state = setmetatable({tree = tree, board = board or new_blackboard(), owned = board == nil,
    root_holder = {}, functions = {}, last_dt = 0}, BEHAVIOR_STATE)
  local require = context.require
  for _, script in ipairs(tree.scripts or {}) do require(script) end
  for _, name in ipairs(tree.functions or {}) do
    local fn = context[name]
    if type(fn) ~= 'function' then error(string.format('behavior node function %s is not defined', name), 3) end
    state.functions[name] = fn
  end
  return state
end

local function install_callback_namespace(ctx, namespace, names)
  local target = {}
  for _, name in ipairs(names) do
    local qualified = namespace .. '.' .. name
    if namespace == 'world' and name == 'platformerPathStart' then
      -- Vanilla PlatformerAStar::PathFinder userdata: explore(maxExplore)
      -- and result(); the search itself stays in the Rust host.
      target[name] = function(...)
        local handle = __flux_gameplay_call_v(ctx.id, qualified, ...)
        local methods = {
          explore = function(_, maxExplore)
            return __flux_gameplay_call_v(ctx.id, 'world.__pathFinderExplore', handle, maxExplore)
          end,
          result = function(_)
            return __flux_gameplay_call_v(ctx.id, 'world.__pathFinderResult', handle)
          end,
        }
        return setmetatable({}, {__index = methods, __name = 'PathFinder'})
      end
    elseif namespace == 'activeItem' and name == 'callOtherHandScript' then
      target[name] = function(fn, ...)
        return call_other_hand_script(ctx, fn, ...)
      end
    elseif namespace == 'status' and name == 'applySelfDamageRequest' then
      target[name] = function(request)
        if __flux_gameplay_call_v(ctx.id, 'status.__adminProtected') then return end
        if type(ctx.env.applyDamageRequest) ~= 'function' then return end
        request = __flux_gameplay_call_v(ctx.id, 'status.__damageRequest', request)
        local notifications = ctx.env.applyDamageRequest(request) or {}
        __flux_gameplay_call_v(ctx.id, 'status.__recordSelfDamage', notifications)
      end
    elseif namespace == 'status' and (name == 'damageTakenSince' or name == 'inflictedHitsSince' or name == 'inflictedDamageSince') then
      target[name] = function(since)
        local values = __flux_gameplay_call_v(ctx.id, qualified, since)
        return table.unpack(values)
      end
    elseif namespace == 'mcontroller' and name == 'anchorState' then
      target[name] = function()
        local state = __flux_gameplay_call_v(ctx.id, qualified)
        if state then return state[1], state[2] end
      end
    elseif namespace == 'activeItem' and name == 'aimAngleAndDirection' then
      target[name] = function(...)
        local r = __flux_gameplay_call_v(ctx.id, qualified, ...)
        if r then return r[1], r[2] end
      end
    elseif namespace == 'world' and name == 'lineCollision' then
      target[name] = function(...)
        local r = __flux_gameplay_call_v(ctx.id, qualified, ...)
        if r then return r[1], r[2] end
      end
    elseif namespace == 'object' and (name == 'getInputNodeIds' or name == 'getOutputNodeIds') then
      target[name] = function(index)
        local result = {}
        for _, pair in ipairs(__flux_gameplay_call_v(ctx.id, qualified, index) or {}) do
          result[pair[1]] = pair[2]
        end
        return result
      end
    elseif namespace == 'world' and name == 'findUniqueEntity' then
      target[name] = function(unique_id)
        local reply = __flux_gameplay_call_v(ctx.id, qualified, unique_id)
        if reply.ok then return make_promise(ctx.id, true, true, reply.value) end
        return make_promise(ctx.id, true, false, nil, reply.error)
      end
    elseif namespace == 'world' and name == 'enqueuePlacement' then
      target[name] = function(...)
        local reply = __flux_gameplay_call_v(ctx.id, qualified, ...)
        return make_promise(ctx.id, false, false, nil, nil, reply.token)
      end
    elseif namespace == 'world' and name == 'sendEntityMessage' then
      target[name] = function(entity_id, message, ...)
        return send_entity_message(ctx, entity_id, message, ...)
      end
    elseif namespace == 'world' and (name == 'entityQuery' or name == 'entityLineQuery'
        or name == 'objectQuery' or name == 'objectLineQuery' or name == 'npcQuery'
        or name == 'npcLineQuery' or name == 'monsterQuery' or name == 'playerQuery'
        or name == 'itemDropQuery') then
      -- LuaBindings::entityQueryImpl `callScript`: the selector calls the
      -- script of every candidate (side effects included); only local master scripted entities whose result
      -- equals `callScriptResult` (default true) are kept.
      target[name] = function(a, b, options)
        if type(options) ~= 'table' or options.callScript == nil then
          return __flux_gameplay_call_v(ctx.id, qualified, a, b, options)
        end
        local stripped = {}
        for k, v in pairs(options) do stripped[k] = v end
        local fn = stripped.callScript
        local fn_args = stripped.callScriptArgs or {}
        local expected = stripped.callScriptResult
        if expected == nil then expected = true end
        stripped.callScript, stripped.callScriptArgs, stripped.callScriptResult = nil, nil, nil
        stripped.__fluxBroadPhase = true
        local result = {}
        -- Vanilla calls the script on every broad-phase candidate (its
        -- metaBoundBox meets the query's bounding rect) before the exact
        -- bound test, so a notify reaches an entity the query then drops.
        for _, candidate in ipairs(__flux_gameplay_call_v(ctx.id, qualified, a, b, stripped) or {}) do
          local id, inside = candidate[1], candidate[2]
          local ok, value = pcall(call_scripted_entity, ctx, id, fn, table.unpack(fn_args))
          if ok and inside and value == expected then result[#result + 1] = id end
        end
        return result
      end
    elseif namespace == 'world' and (name == 'spawnMonster' or name == 'spawnStagehand' or name == 'spawnNpc') then
      target[name] = function(...)
        local entity_id = __flux_gameplay_call_v(ctx.id, qualified, ...)
        if entity_id == nil then return nil end
        local pending = __flux_gameplay_call_v(ctx.id, 'message.__prepareSpawn', entity_id)
        if pending ~= nil and pending.failed then return nil end
        if pending ~= nil then
          __flux_gameplay_call_v(ctx.id, 'message.__enter', pending.context)
          local called, response = pcall(__flux_context_create, __sb_json_encode(pending.request))
          local initialized = called and __sb_json_decode(response) or {ok=false, error=tostring(response)}
          __flux_gameplay_call_v(pending.context, 'message.__leave', not initialized.ok)
          __flux_gameplay_call_v(ctx.id, 'message.__finishSpawn', pending.context, initialized.error)
        end
        return entity_id
      end
    elseif namespace == 'world' and name == 'callScriptedEntity' then
      target[name] = function(entity_id, fn, ...)
        return call_scripted_entity(ctx, entity_id, fn, ...)
      end
    elseif namespace == 'behavior' and name == 'behavior' then
      target[name] = function(config, parameters, context, blackboard)
        local tree_id = __flux_gameplay_call_v(ctx.id, qualified, config, parameters or {})
        return new_behavior_state(ctx, tree_id, context, blackboard)
      end
    else
      target[name] = function(...)
        return __flux_gameplay_call_v(ctx.id, qualified, ...)
      end
    end
  end
  ctx.env[namespace] = target
end

local callback_sets = {}
function __flux_context_create(request_json)
  local ok, value = pcall(function()
    local request = __sb_json_decode(request_json)
    local ctx = {id = request.id, handlers = {}}
    local env = __sb_new_globals()
    ctx.env = env
    env.self = {}
    env.storage = request.storage
    __sb_install_require(env, function(module) script_chunk(ctx, module)() end)
    env.message = {
      setHandler = function(name, handler)
        if type(name) ~= 'string' then error('message.setHandler expects a message name', 2) end
        if handler ~= nil and type(handler) ~= 'function' then error('message.setHandler expects a function or nil', 2) end
        ctx.handlers[name] = handler
        __flux_gameplay_call_v(ctx.id, 'message.__setHandler', name, handler ~= nil)
      end
    }
    env.script = {
      updateDt = function()
        return __flux_gameplay_call_v(ctx.id, 'script.updateDt')
      end,
      setUpdateDelta = function(delta)
        return __flux_gameplay_call_v(ctx.id, 'script.setUpdateDelta', delta)
      end
    }
    local callbacks = request.callbacks
    if request.callbackSet then
      callbacks = callback_sets[request.callbackSet]
      if not callbacks then
        callbacks = __flux_gameplay_call_v(ctx.id, 'message.__callbacks')
        callback_sets[request.callbackSet] = callbacks
      end
    end
    for namespace, names in pairs(callbacks or {}) do install_callback_namespace(ctx, namespace, names) end
    for _, descriptor in ipairs(request.scripts or {}) do
      local chunk, compile_error
      if descriptor.source then
        chunk, compile_error = load(descriptor.source, '@' .. descriptor.path, 't', env)
        if not chunk then error(compile_error, 2) end
      else
        chunk = script_chunk(ctx, descriptor.path)
      end
      local loaded, load_error = pcall(chunk)
      if not loaded then error(load_error, 2) end
    end
    contexts[ctx.id] = ctx
    if type(env.init) == 'function' then
      local initialized, init_error = pcall(env.init)
      if not initialized then contexts[ctx.id] = nil; error(init_error, 2) end
    end
    return true
  end)
  return result(ok, value)
end

function __flux_context_update(request_json)
  local ok, value = pcall(function()
    local request = __sb_json_decode(request_json)
    local ctx = contexts[request.id]
    if not ctx then error('unknown gameplay Lua context ' .. tostring(request.id), 2) end
    if type(ctx.env.update) == 'function' then ctx.env.update(request.dt) end
    return true
  end)
  return result(ok, value)
end

function __flux_context_update_v(id, dt)
  local ctx = contexts[id]
  if not ctx then return 'unknown gameplay Lua context ' .. tostring(id) end
  local update = ctx.env.update
  if type(update) ~= 'function' then return nil end
  local ok, update_error = pcall(update, dt)
  if ok then return nil end
  return tostring(update_error)
end

function __flux_context_update_args(id, dt, fire_mode, shifting)
  local ctx = contexts[id]
  if not ctx then return 'unknown gameplay Lua context ' .. tostring(id) end
  local update = ctx.env.update
  if type(update) ~= 'function' then return nil end
  local ok, update_error = pcall(update, dt, fire_mode, shifting, {})
  if ok then return nil end
  return tostring(update_error)
end

function __flux_context_call(request_json)
  local absent = false
  local ok, value = pcall(function()
    local request = __sb_json_decode(request_json)
    local ctx = contexts[request.id]
    if not ctx then error('unknown gameplay Lua context', 2) end
    local fn = ctx.env[request['function']]
    if type(fn) ~= 'function' then absent = true return nil end
    return fn(table.unpack(request.arguments or {}))
  end)
  -- LuaContext::invoke: an absent function gives no result, unlike a nil return.
  if ok and absent then return __sb_json_encode({ok = true, absent = true}) end
  return result(ok, value)
end

function __flux_context_expire(id)
  local ok, value = pcall(function()
    local ctx = contexts[id]
    if ctx and type(ctx.env.onExpire) == 'function' then ctx.env.onExpire() end
    return true
  end)
  return result(ok, value)
end

function __flux_context_storage(id)
  local ok, value = pcall(function()
    local ctx = contexts[id]
    if not ctx then return nil end
    return ctx.env.storage
  end)
  return result(ok, value)
end

function __flux_context_destroy(id)
  local ok, value = pcall(function()
    local ctx = contexts[id]
    if not ctx then return nil end
    contexts[id] = nil
    if type(ctx.env.uninit) == 'function' then ctx.env.uninit() end
    local storage = ctx.env.storage
    return storage
  end)
  return result(ok, value)
end
"#;

#[cfg(test)]
mod callback_tests {
    use super::*;
    #[test]
    fn ephemeral_duration_and_source_match_vanilla_argument_order() {
        let (effect, source) =
            ephemeral_effect_arguments(&[json!("poison"), json!(2.5), json!(-42)]).unwrap();
        assert_eq!(effect.duration, Some(2.5));
        assert_eq!(source, Some(-42));
        let (effect, source) =
            ephemeral_effect_arguments(&[json!("poison"), JsonValue::Null, json!(7)]).unwrap();
        assert_eq!(effect.duration, None);
        assert_eq!(source, Some(7));
        // LuaConverter<int>: a plain cast.
        assert_eq!(ephemeral_effect_arguments(&[json!("poison"), json!(1), json!(i64::MAX)]).unwrap().1, Some(-1));
    }
    #[test]
    fn effect_callbacks_are_exposed_only_to_status_contexts() {
        let contract =
            LuaApiContract::resolve(crate::starbound_lua::dialect::LuaApiDialect::Vanilla);
        let status = callback_manifest(contract, ScriptContextKind::Status);
        assert!(
            status["effect"]
                .as_array()
                .unwrap()
                .contains(&json!("duration"))
        );
        assert!(
            callback_manifest(contract, ScriptContextKind::Monster)
                .get("effect")
                .is_none()
        );
    }
}

#[cfg(all(test, feature = "rustlua"))]
mod creature_script_tests {
    use super::*;
    use crate::{
        entity::creature,
        game::{WorldGeometry, WorldStep},
    };

    fn fixture() -> (ServerEntity, Arc<Mutex<HostState>>) {
        let mut entity = creature::tests::sample_entity();
        entity.transform.position = Vec2::new(12.0, 12.0);
        entity.transform.velocity = Vec2::new(0.0, 0.0);
        let world = Arc::new(GameplayWorldSnapshot {
            world_id: "fixture".into(),
            step: WorldStep(0),
            geometry: WorldGeometry::new(64, 64),
            world_gravity: 80.0,
            world_breathable: true,
            epoch_time: 0.0,
            day_length: None,
            underground_level: 0.0,
            world_seed: 0,
            threat_level: 1.0,
            properties: Arc::new(BTreeMap::new()),
            static_entities: Arc::new(BTreeMap::new()),
            entities: BTreeMap::new(),
            environment: Default::default(),
            template: Default::default(), flying_type: "none", warp_phase: "maintain",
            loaded_area: Arc::new(crate::world::loaded_area::LoadedAreaView::everything()),
        });
        let frame =
            ExecutionFrame::from_entity(&entity, Arc::new(json!({})), Arc::new(json!({})), world);
        let mut host = HostState::default();
        host.contexts.insert(
            1,
            ContextState {
                id: 1,
                lane: GameplayLuaLane::Entity,
                context: ScriptContextKind::Monster,
                entity_id: entity.handle.id.0,
                update_delta: 5,
                last_update_step: None, early: 0,
                controls: HeldMovementControls::vanilla_default(),
                failed: false,
                initialized: false,
                effect_name: None,
                item_generation: None,
                native_behavior: false,
                path: PathState::default(),
                base_movement: Some(entity.movement.clone()),
                handlers: BTreeSet::new(),
            },
        );
        host.current_context = Some(1);
        host.current = Some(frame);
        (entity, Arc::new(Mutex::new(host)))
    }

    #[test]
    fn creatures_starting_together_spread_over_their_period() {
        let mut host = HostState::default();
        let (_, fixture) = fixture();
        let template = fixture.lock().unwrap().contexts[&1].clone();
        for id in 1..=40 { host.contexts.insert(id, ContextState { id, update_delta: 10, ..template.clone() }); }
        for id in 1..=39 { assert!(host.context(id).unwrap().due(1)); host.note_update(id, 1).unwrap(); }
        // One that starts alone keeps Vanilla's rhythm.
        host.note_update(40, 5).unwrap();
        let mut updates = BTreeMap::<u64, Vec<u64>>::new();
        for step in 2..=41 {
            let due = (1..=40).filter(|id| host.context(*id).unwrap().due(step)).collect::<Vec<_>>();
            assert!(due.len() <= 9, "{} at once", due.len());
            for id in due { host.note_update(id, step).unwrap(); updates.entry(id).or_default().push(step); }
        }
        assert_eq!(updates[&1], [11, 21, 31, 41]);
        assert_eq!(updates[&40], [15, 25, 35]);
        assert!(updates.values().all(|steps| steps.windows(2).all(|pair| pair[1] - pair[0] == 10)));
    }

    #[test]
    fn opensb_effect_callbacks_follow_the_active_effect() {
        let (_, host) = fixture();
        let mut state = host.lock().unwrap();
        let database = StatusEffectDatabase::test_effect("TestGlow");
        let entry = state.contexts.get_mut(&1).unwrap();
        entry.context = ScriptContextKind::Status;
        entry.effect_name = Some("testglow".into());
        let effect = EphemeralStatusEffect::from_json(&json!("TestGlow")).unwrap();
        state.frame_mut(1).unwrap().status.add_ephemeral_effect(&database, effect, None).unwrap();
        assert_eq!(dispatch_effect(&mut state, 1, "name", &[]).unwrap(), json!("TestGlow"));
        dispatch_effect(&mut state, 1, "setDuration", &[json!(4.5)]).unwrap();
        assert_eq!(dispatch_effect(&mut state, 1, "duration", &[]).unwrap(), json!(4.5));
        dispatch_effect(&mut state, 1, "setToolUsageSuppressed", &[json!(true)]).unwrap();
        let status = &mut state.frame_mut(1).unwrap().status;
        assert!(status.unique_effects().any(|effect| effect.tool_usage_suppressed));
        status.finish_effect_tick(5.0).unwrap();
        assert!(!status.unique_effects().any(|effect| effect.tool_usage_suppressed));
    }

    fn lane(host: Arc<Mutex<HostState>>) -> SharedLane {
        let mut lua = Lua::new(SafeOption::default());
        lua.open_stdlib(Stdlib::All).unwrap();
        // Root/assets are outside this fixture: use the real JSON/callback
        // prelude and advertise no Root callbacks, rather than mocking motion.
        lua.register_function("__sb_root_names", |_arg: String| {
            Ok::<String, luars::LuaError>(envelope(Ok(Vec::<String>::new())))
        })
        .unwrap();
        lua.load(crate::starbound_lua::luars::STARBOUND_LUARS_PRELUDE)
            .exec()
            .unwrap();
        SharedLane::from_installed_lua(lua, host).unwrap()
    }

    #[test]
    fn other_hand_calls_keep_lua_values_owner_mutations_and_item_contexts() {
        let (_, host) = fixture();
        {
            let mut state = host.lock().unwrap();
            let mut npc = crate::entity::npc::tests::sample_state();
            for hand in 0..2 {
                let mut item = crate::entity::active_item::tests::sample_item();
                item.generation = hand as u64 + 1;
                item.set_instance_value("marker", json!(hand + 10));
                npc.active_items[hand] = Some(Box::new(item));
            }
            state.current.as_mut().unwrap().creature.as_mut().unwrap().npc = Some(Box::new(npc));
            let primary = state.contexts.get_mut(&1).unwrap();
            primary.context = ScriptContextKind::ActiveItem;
            primary.lane = GameplayLuaLane::Status;
            primary.effect_name = Some("primary".into());
            primary.item_generation = Some(1);
            primary.initialized = true;
            let mut alt = primary.clone();
            alt.id = 2;
            alt.effect_name = Some("alt".into());
            alt.item_generation = Some(2);
            state.contexts.insert(2, alt);
            state.index_context(1);
            state.index_context(2);
        }
        let contract = LuaApiContract::resolve(crate::starbound_lua::dialect::LuaApiDialect::Vanilla);
        let mut lane = lane(host.clone());
        lane.create_context(&json!({"id":1,"callbacks":callback_manifest(contract,ScriptContextKind::ActiveItem),
            "scripts":[{"path":"/primary-fixture.lua","source":r#"
                function echo(value) assert(activeItem.hand() == 'primary'); return value end
                function exercise()
                  local value = activeItem.callOtherHandScript('nested.probe', {x=7}, nil, false)
                  assert(type(value) == 'function')
                  assert(activeItem.hand() == 'primary' and config.getParameter('marker') == 10)
                  return value()
                end
                function askMissing() return activeItem.callOtherHandScript('notDefined') end
                function askFailing() return activeItem.callOtherHandScript('fail') end
            "#}]})).unwrap();
        lane.create_context(&json!({"id":2,"callbacks":callback_manifest(contract,ScriptContextKind::ActiveItem),
            "scripts":[{"path":"/alt-fixture.lua","source":r#"
                nested = {}
                function nested.probe(...)
                  assert(select('#', ...) == 3)
                  local arg, nothing, flag = ...
                  assert(nothing == nil and flag == false)
                  assert(activeItem.hand() == 'alt' and config.getParameter('marker') == 11)
                  local same = activeItem.callOtherHandScript('echo', arg)
                  assert(same == arg)
                  status.modifyResource('health', -arg.x)
                  activeItem.setInstanceValue('called', true)
                  return function() return arg.x end
                end
                function fail() error('other hand fixture failure') end
            "#}]})).unwrap();
        assert_eq!(lane.call_context(1, "exercise", &json!([])).unwrap(), Some(json!(7)));
        assert_eq!(lane.call_context(1, "askMissing", &json!([])).unwrap(), None);
        {
            let state = host.lock().unwrap();
            assert_eq!(state.current_context, Some(1));
            assert!(state.messaging.nested.is_empty());
            let frame = state.current.as_ref().unwrap();
            assert_eq!(frame.status.stats.resource("health"), 93.0);
            let npc = frame.creature.as_ref().unwrap().npc.as_ref().unwrap();
            assert_eq!(npc.active_items[1].as_ref().unwrap().parameters["called"], json!(true));
            assert!(!state.contexts[&1].failed);
        }
        assert_eq!(lane.call_context(1, "askFailing", &json!([])).unwrap(), None);
        {
            let state = host.lock().unwrap();
            assert!(state.contexts[&2].failed);
            assert!(!state.contexts[&1].failed);
            assert!(state.messaging.failed_entities.is_empty()); // NPC itself survives.
            let npc = state.current.as_ref().unwrap().creature.as_ref().unwrap().npc.as_ref().unwrap();
            assert!(npc.active_items[1].as_ref().unwrap().script_failed);
        }
        // Re-equipping invalidates the old generation even before its Lua
        // context is reaped at the next ToolUser tick.
        {
            let mut state = host.lock().unwrap();
            state.contexts.get_mut(&2).unwrap().failed = false;
            state.current.as_mut().unwrap().creature.as_mut().unwrap().npc.as_mut().unwrap()
                .active_items[1].as_mut().unwrap().generation = 99;
        }
        assert_eq!(lane.call_context(1, "askFailing", &json!([])).unwrap(), None);
    }

    #[test]
    fn admin_lua_blocks_resource_loss_and_self_damage_without_stopping_scripts() {
        let (_,host)=fixture();
        {
            let mut state=host.lock().unwrap();state.contexts.get_mut(&1).unwrap().context=ScriptContextKind::Status;
            state.contexts.get_mut(&1).unwrap().lane=GameplayLuaLane::Status;
            let frame=state.current.as_mut().unwrap();frame.admin_protected=true;
            frame.status=StatusControllerState::from_config(&json!({"resources":{
                "health":{"maxValue":100,"initialValue":100},"energy":{"maxValue":100,"initialValue":100},
                "food":{"maxValue":100,"initialValue":100},"breath":{"maxValue":100,"initialValue":100}}})).unwrap();
        }
        {
            let mut state=host.lock().unwrap();
            for resource in ["health","energy","food","breath"] {
                dispatch(&mut state,1,"status.modifyResource",&json!([resource,-100]).as_array().unwrap()).unwrap();
                dispatch(&mut state,1,"status.setResource",&json!([resource,0]).as_array().unwrap()).unwrap();
                dispatch(&mut state,1,"status.modifyResourcePercentage",&json!([resource,-1]).as_array().unwrap()).unwrap();
                assert_eq!(dispatch(&mut state,1,"status.consumeResource",&json!([resource,50]).as_array().unwrap()).unwrap(),json!(true));
                assert_eq!(state.current.as_ref().unwrap().status.stats.resource(resource),100.0);
            }
        }
        let mut lane=lane(host.clone());let contract=LuaApiContract::resolve(crate::starbound_lua::dialect::LuaApiDialect::Vanilla);
        lane.create_context(&json!({"id":1,"callbacks":callback_manifest(contract,ScriptContextKind::Status),"scripts":[{"path":"/admin-fixture.lua","source":r#"
            function applyDamageRequest(request) error('self damage must not call this for admin') end
            local updates=0
            function update() updates=updates+1;status.applySelfDamageRequest({damage=200});return updates end
        "#}]})).unwrap();
        assert_eq!(lane.call_context(1,"update",&json!([])).unwrap().unwrap(),json!(1));
        assert_eq!(lane.call_context(1,"update",&json!([])).unwrap().unwrap(),json!(2));
        let state=host.lock().unwrap();assert_eq!(state.current.as_ref().unwrap().status.stats.resource("health"),100.0);
        assert!(state.current.as_ref().unwrap().status.self_damage_notifications.is_empty());
    }
    #[test]
    fn primary_damage_and_self_damage_use_rust_resources_and_history() {
        let (_, host) = fixture();
        {
            let mut state = host.lock().unwrap();
            state.contexts.get_mut(&1).unwrap().context = ScriptContextKind::Status;
            state.contexts.get_mut(&1).unwrap().lane = GameplayLuaLane::Status;
            state.current.as_mut().unwrap().status = crate::entity::status::StatusControllerState::from_config(
                &json!({"resources":{"health":{"maxValue":100,"initialValue":100}},
                    "keepDamageNotificationSteps":120})).unwrap();
        }
        let target = host.lock().unwrap().current.as_ref().unwrap().entity_id;
        let mut lane = lane(host.clone());
        let contract = LuaApiContract::resolve(crate::starbound_lua::dialect::LuaApiDialect::Vanilla);
        lane.create_context(&json!({"id":1,"callbacks":callback_manifest(contract, ScriptContextKind::Status),
            "scripts":[{"path":"/damage-fixture.lua","source":format!(r#"
                function applyDamageRequest(request)
                  local before = status.resource('health')
                  status.addEphemeralEffects(request.statusEffects, request.sourceEntityId)
                  status.modifyResource('health', -request.damage)
                  return {{{{sourceEntityId=request.sourceEntityId, targetEntityId={target},
                    position={{0,0}}, damageDealt=request.damage, healthLost=before-status.resource('health'),
                    hitType='Hit', damageSourceKind='physical', targetMaterialKind='organic'}}}}
                end
                function selfHit(request)
                  status.applySelfDamageRequest(request)
                  local events, cursor = status.damageTakenSince(0)
                  return {{health=status.resource('health'), count=#events, cursor=cursor}}
                end
            "#)}]})).unwrap();
        let request = json!({"damage":25,"sourceEntityId":-65536,"statusEffects":[]});
        let result = lane.call_context(1,"applyDamageRequest",&json!([request.clone()])).unwrap().unwrap();
        let notification = crate::network::protocol::DamageNotification::from_gameplay_json(&result[0]).unwrap();
        assert_eq!(notification.health_lost,25.0);
        assert_eq!(notification.target_entity_id,target);
        assert_eq!(host.lock().unwrap().current.as_ref().unwrap().status.stats.resource("health"),75.0);
        let result = lane.call_context(1,"selfHit",&json!([{"damage":25,"sourceEntityId":-65536}])).unwrap().unwrap();
        assert_eq!(result["health"].as_f64(),Some(50.0));
        assert_eq!(result["count"],2);
        assert_eq!(result["cursor"],2);
        assert_eq!(host.lock().unwrap().current.as_ref().unwrap().status.self_damage_notifications.len(),1);
    }
    /// Player::uniqueId is the player's UUID, and an area query may be wider
    /// than half the World.
    #[test]
    fn scripts_find_players_by_uuid_and_query_wide_areas() {
        let (_, host) = fixture();
        let width = {
            let mut state = host.lock().unwrap();
            state.contexts.get_mut(&1).unwrap().initialized = true;
            let world = Arc::make_mut(&mut state.current.as_mut().unwrap().world);
            let width = world.geometry.width() as f32;
            for (id, x) in [(-65536, 0.1), (-131072, 0.9)] {
                crate::gameplay_lua::types::record_player_position(&mut world.entities, id, Vec2::new(width * x, 10.0));
                world.entities.get_mut(&id).unwrap().extra = Some(Arc::new(crate::gameplay_lua::types::GameplayEntityExtra {
                    player: Some((Arc::from(format!("uuid{id}")), Arc::new(json!({})))), ..Default::default()
                }));
            }
            width
        };
        let mut lane = lane(host);
        let contract = LuaApiContract::resolve(crate::starbound_lua::dialect::LuaApiDialect::Vanilla);
        lane.create_context(&json!({"id":1,"callbacks":callback_manifest(contract,ScriptContextKind::Monster),
            "scripts":[{"path":"/player-fixture.lua","source":r#"
                function go(width)
                  return {world.entityUniqueId(-65536), world.loadUniqueEntity('uuid-131072'),
                    world.findUniqueEntity('uuid-65536'):result()[2],
                    #world.playerQuery({width * 0.05, 0}, {width * 0.95, 20}),
                    #world.playerQuery({width * 0.05, 0}, {width * 0.5, 20})}
                end
            "#}]})).unwrap();
        assert_eq!(lane.call_context(1, "go", &json!([width])).unwrap(), Some(json!(["uuid-65536", -131072, 10.0, 2, 1])));
    }
    /// Vanilla: WorldEntityCallbacks::callScriptedEntity reaches Object
    /// scripts (ScriptedEntity::callScript), with the Object as the callee.
    #[test]
    fn call_scripted_entity_enters_a_lent_object_script() {
        struct Lender { object: Option<object::ObjectFrameState>, failed: Option<bool> }
        impl ObjectFrameLender for Lender {
            fn take_object(&mut self, entity_id: i32) -> Option<LentObject> {
                (entity_id == 900).then(|| self.object.take()).flatten()
                    .map(|object| LentObject { object, unique_id: None, config: Arc::new(json!({"marker": 5})) })
            }
            fn return_object(&mut self, _: i32, object: object::ObjectFrameState, _: Option<String>, failed: bool) {
                self.object = Some(object);
                self.failed = Some(failed);
            }
        }
        let mut lender = Lender {
            object: Some(object::ObjectFrameState {
                name: "fixtureobject".into(), direction: 1, tile_position: [3, 4], spaces: vec![[0, 0]],
                meta_bound_box: [-1.0, -1.0, 2.0, 2.0], interactive: false, light_color: [0.0; 4],
                sound_effect_enabled: true, parameters: Default::default(), parameters_changed: false,
                material_spaces: None, input_nodes: Vec::new(), output_nodes: Vec::new(), chat_counter: 0,
                chat_message: String::new(), chat_portrait: String::new(), chat_config: JsonValue::Null,
                scripted_animation_parameters: BTreeMap::new(), animator: None, animation_center_line: 0.0, health: 1.0, smash: None,
                damage_sources: Vec::new(), offered_quests: None, turn_in_quests: None, physics: None,
            }),
            failed: None,
        };
        let (_, host) = fixture();
        {
            let mut state = host.lock().unwrap();
            let caller = state.contexts.get_mut(&1).unwrap();
            caller.initialized = true;
            let mut object = caller.clone();
            object.id = 2;
            object.context = ScriptContextKind::Object;
            object.entity_id = 900;
            state.contexts.insert(2, object);
            state.index_context(1);
            state.index_context(2);
        }
        let _lent = messaging::ObjectLendGuard::install(&host, &mut lender).unwrap();
        let contract = LuaApiContract::resolve(crate::starbound_lua::dialect::LuaApiDialect::Vanilla);
        let mut lane = lane(host.clone());
        lane.create_context(&json!({"id":1,"callbacks":callback_manifest(contract,ScriptContextKind::Monster),
            "scripts":[{"path":"/caller-fixture.lua","source":
                "function go() return world.callScriptedEntity(900, 'ping', 41) end
                 function share() local list = {ids = {}}; local same = world.callScriptedEntity(900, 'add', list)
                   return same == list and list.ids[1] == 900 and #list.ids == 1 end"}]})).unwrap();
        lane.create_context(&json!({"id":2,"callbacks":callback_manifest(contract,ScriptContextKind::Object),
            "scripts":[{"path":"/object-fixture.lua","source":r#"
                function ping(x)
                  assert(entity.id() == 900 and config.getParameter('marker') == 5)
                  object.setInteractive(true)
                  return x + 1
                end
                function add(list) table.insert(list.ids, entity.id()); return list end
            "#}]})).unwrap();
        assert_eq!(lane.call_context(1, "go", &json!([])).unwrap(), Some(json!(42)));
        // Vanilla hands over the tables themselves, not copies.
        assert_eq!(lane.call_context(1, "share", &json!([])).unwrap(), Some(json!(true)));
        let state = host.lock().unwrap();
        assert_eq!(state.current_context, Some(1));
        assert!(state.messaging.nested.is_empty());
        assert_eq!(state.current.as_ref().unwrap().entity_type, "monster");
        drop(state);
        drop(_lent);
        assert_eq!(lender.failed, Some(false));
        assert!(lender.object.unwrap().interactive);
    }
    /// Also without a time budget: the work follows what scripts allocate.
    #[test]
    fn garbage_is_collected_between_scripts() {
        for budget in [1, 0] { garbage_is_collected_within(std::time::Duration::from_millis(budget)); }
    }

    fn garbage_is_collected_within(budget: std::time::Duration) {
        let (_, host) = fixture();
        let mut lane = lane(host);
        lane.lua.load(r#"
            live = {}
            for i = 1, 20000 do live[i] = {i, 'value' .. i} end
            weak = setmetatable({}, {__mode = 'v'})
            function work() for i = 1, 2000 do weak[#weak + 1] = {i}; live[i] = {i, 'value' .. i} end end
        "#).exec().unwrap();
        let used = |lane: &mut SharedLane| lane.lua.load("return collectgarbage('count')").eval::<f64>().unwrap();
        lane.lua.load("collectgarbage()").exec().unwrap();
        let start = used(&mut lane);
        let mut peak = start;
        for _ in 0..600 {
            lane.lua.load("work()").exec().unwrap();
            lane.lua.idle_gc(budget);
            peak = peak.max(used(&mut lane));
        }
        assert!(peak < start * 4.0, "{start} KB grew to {peak} KB");
        assert!(lane.lua.load(r#"
            for i = 1, 20000 do if live[i][1] ~= i or live[i][2] ~= 'value' .. i then return false end end
            return true
        "#).eval::<bool>().unwrap());
    }

    #[test]
    fn chunk_instances_share_code_but_not_globals_or_locals() {
        let (_, host) = fixture();
        let mut lane = lane(host);
        let result: String = lane.lua.load(r#"
            local template = load("local count = 0; function bump() count = count + 1; total = (total or 0) + count; return total end", "@/a.lua", "t", {})
            local a, b = {}, {}
            __flux_instantiate_chunk(template, a)()
            __flux_instantiate_chunk(template, b)()
            a.bump(); a.bump()
            local wrong = pcall(__flux_instantiate_chunk, print, a)
            return a.total .. "," .. b.bump() .. "," .. tostring(bump) .. "," .. tostring(wrong)
        "#).eval().unwrap();
        assert_eq!(result, "3,1,nil,false");
    }

    #[test]
    fn failed_lua_context_does_not_poison_neighbor_globals() {
        let (_entity, host) = fixture();
        let mut lane = lane(host);
        lane.create_context(&json!({"id": 1, "scripts": [{"path":"/bad.lua","source":
            "function init() fixtureLeak = 99 end; function update() error('fixture failure') end"}]})).unwrap();
        assert!(lane.update_context(1, 1.0 / 60.0).is_err());
        lane.create_context(&json!({"id": 2, "scripts": [{"path":"/good.lua","source":
            "function init() assert(fixtureLeak == nil) end; function update() self.steps = (self.steps or 0) + 1 end"}]})).unwrap();
        lane.update_context(2, 1.0 / 60.0).unwrap();
        lane.destroy_context(1).unwrap();
        lane.destroy_context(2).unwrap();
    }
}

#[cfg(all(test, feature = "rustlua"))]
mod death_lifecycle_tests {
    use super::*;
    use crate::{entity::{ai::{NavigationGrid, VisibilityGrid}, runtime::{ClientEntityInterest, EntityWorldEvent, EntityWorldGrid, ServerEntityRuntime}, creature}, game::{TilePos, WorldGeometry, WorldStep}, network::protocol::{DamageRequest, DamageType, HitType}};
    struct EmptyGrid(WorldGeometry);
    impl NavigationGrid for EmptyGrid {
        fn solid(&mut self, _: TilePos) -> Result<bool> { Ok(false) }
        fn platform(&mut self, _: TilePos) -> Result<bool> { Ok(false) }
    }
    impl VisibilityGrid for EmptyGrid { fn blocks_vision(&mut self, _: TilePos) -> Result<bool> { Ok(false) } }
    impl EntityWorldGrid for EmptyGrid {
        fn geometry(&self) -> WorldGeometry { self.0 }
        fn gravity_at(&mut self, _: Vec2<f32>) -> Result<f32> { Ok(0.0) }
        fn liquid_percentage(&mut self, _: Vec2<f32>, _: [f32; 4]) -> Result<f32> { Ok(0.0) }
    }
    /// Exercises the real Lua damage entry point and entity scheduler.
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn lethal_lua_damage_emits_one_death_after_knockout_and_retains_player_latch() {
        let path = std::path::PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let assets = Arc::new(crate::assets::AssetDatabase::discover(&[path], Default::default()).unwrap());
        let root = Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
        let contract = LuaApiContract::resolve(crate::starbound_lua::dialect::LuaApiDialect::Vanilla);
        let geometry = WorldGeometry::new(64, 64);
        let world = Arc::new(GameplayWorldSnapshot {
            world_id: "death-regression".into(), step: WorldStep(0), geometry, world_gravity: 0.0,
            world_breathable: true, epoch_time: 0.0, day_length: None, underground_level: 0.0,
            world_seed: 0, threat_level: 1.0, properties: Arc::new(BTreeMap::new()),
            static_entities: Arc::new(BTreeMap::new()), entities: BTreeMap::new(),
            environment: Default::default(), template: Default::default(), flying_type: "none", warp_phase: "maintain",
            loaded_area: Arc::new(crate::world::loaded_area::LoadedAreaView::everything()),
        });
        let mut lua = WorldGameplayLuaRuntime::new(root.clone(), contract, "death-regression").unwrap();
        let spec = root.entities().monster("poptop").unwrap().spawn_spec_with_parameters(1, Vec2::new(12.0,12.0), json!({}));
        let mut runtime = ServerEntityRuntime::new(geometry).unwrap();
        let (handle, _) = runtime.spawn(spec, WorldStep(0), geometry).unwrap();
        let mut entity = creature::tests::sample_entity();
        entity.handle = handle;
        entity.transform.position = Vec2::new(12.0,12.0);
        entity.transform.velocity = Vec2::new(0.0,0.0);
        entity.movement = runtime.entity(handle.id).unwrap().movement.clone();
        entity.status.primary_script_sources = vec!["/death-regression.lua".into()].into();
        entity.creature.as_mut().unwrap().combat.knockout_time = 2.0/60.0;
        let initial = ExecutionFrame::from_entity(&entity, Arc::new(json!({})), Arc::new(json!({})), world.clone());
        let id = 1;
        {
            let mut host = lua.host.lock().unwrap();
            host.contexts.insert(id, ContextState { id, lane: GameplayLuaLane::Status,
                context: ScriptContextKind::Status, entity_id: handle.id.0, update_delta: 1,
                last_update_step: None, early: 0, controls: HeldMovementControls::vanilla_default(),
                failed: false, initialized: true, effect_name: None, item_generation: None,
                native_behavior: false, base_movement: None, path: Default::default(), handlers: BTreeSet::new() });
            host.current_context = Some(id); host.current = Some(initial);
        }
        lua.status_lane.create_context(&json!({"id":id,"callbacks":callback_manifest(contract, ScriptContextKind::Status),
            "scripts":[{"path":"/death-regression.lua","source":"function applyDamageRequest(request) status.modifyResource('health', -request.damage); return nil end"}]})).unwrap();
        { let mut host = lua.host.lock().unwrap(); host.current = None; host.current_context = None; }
        lua.contexts.insert(ContextKey::StatusPrimary(handle.id.0), id); lua.next_context_id = 2;
        let request = DamageRequest { hit_type: HitType::Hit, damage_type: DamageType::Damage, damage: 100.0,
            knockback_momentum: [0.0,0.0], source_entity_id: -65536, damage_source_kind: "physical".into(), status_effects: vec![] };
        lua.apply_damage(&mut entity, world.clone(), &request).unwrap();
        assert_eq!(entity.status.stats.resource("health"), 0.0);
        assert!(!entity.death_event_emitted, "lethal damage must leave the creature death event pending");
        // Isolate knockout scheduling from unrelated asset AI/status ticks.
        entity.status.primary_script_sources = Arc::from([]);
        *runtime.entity_mut(handle.id).unwrap() = entity;
        runtime.set_client_interest(ClientEntityInterest { connection_id: 1, center: Vec2::new(12.0,12.0), radius: 32.0, window: None, player_entity_id: None }).unwrap();
        let mut grid = EmptyGrid(geometry); let mut deaths = 0;
        for step in 1..=5 {
            let report = runtime.tick(&mut grid, WorldStep(step), 1.0/60.0, None, world.clone()).unwrap();
            let emitted = report.events.iter().filter(|e| matches!(e, EntityWorldEvent::Died { entity_id } if *entity_id == handle.id.0)).count();
            if step < 3 { assert_eq!(emitted, 0, "knockout delay must finish first"); }
            deaths += emitted;
        }
        assert_eq!(deaths, 1, "death emitted exactly once even before removal");
        let mut player = creature::tests::sample_entity(); player.handle = handle;
        player.class = crate::entity::ServerEntityClass::Player;
        player.status.primary_script_sources = vec!["/death-regression.lua".into()].into();
        lua.apply_damage(&mut player, world, &request).unwrap();
        assert!(player.death_event_emitted, "player combat retains its immediate death latch");
    }
}

#[cfg(test)]
mod query_poly_tests {
    use super::*;

    fn v(x: f32, y: f32) -> Vec2<f32> { Vec2::new(x, y) }

    #[test]
    fn winding_number_matches_an_l_shaped_house() {
        // L-shaped (non-convex) room, counter-clockwise.
        let l = [v(0.0, 0.0), v(10.0, 0.0), v(10.0, 4.0), v(4.0, 4.0), v(4.0, 10.0), v(0.0, 10.0)];
        assert_ne!(poly_winding_number(&l, v(2.0, 8.0)), 0);
        assert_ne!(poly_winding_number(&l, v(8.0, 2.0)), 0);
        assert_eq!(poly_winding_number(&l, v(8.0, 8.0)), 0, "the cut-out corner is outside");
        assert_eq!(poly_winding_number(&l, v(-1.0, 2.0)), 0);
    }

    #[test]
    fn sat_matches_vanilla_for_rects_against_a_poly() {
        let square = [v(0.0, 0.0), v(10.0, 0.0), v(10.0, 10.0), v(0.0, 10.0)];
        assert!(poly_sat_intersects(&rect_poly(v(9.0, 9.0), v(11.0, 11.0)), &square));
        assert!(!poly_sat_intersects(&rect_poly(v(11.0, 0.0), v(12.0, 1.0)), &square));
        // Touching edges do not overlap (overlap > 0 is required).
        assert!(!poly_sat_intersects(&rect_poly(v(10.0, 0.0), v(12.0, 1.0)), &square));
    }

    #[test]
    fn option_poly_wins_over_positional_rect_like_vanilla() {
        let options = json!({"poly": [[0, 0], [4, 0], [4, 4], [0, 4]], "boundMode": "Position"});
        let option = |key: &str| options.get(key).filter(|value| !value.is_null());
        let shape = query_shape_from_options(QueryShape::Rect { min: v(1.0, 1.0), max: v(1.0, 1.0) }, &option).unwrap();
        assert!(matches!(shape, QueryShape::Poly(ref p) if p.len() == 4));
        let options = json!({"rect": [0, 0, 2, 2]});
        let option = |key: &str| options.get(key).filter(|value| !value.is_null());
        let shape = query_shape_from_options(QueryShape::Radius { center: v(0.0, 0.0), radius: 1.0 }, &option).unwrap();
        assert!(matches!(shape, QueryShape::Rect { .. }), "an option rect beats a positional radius");
    }
}
