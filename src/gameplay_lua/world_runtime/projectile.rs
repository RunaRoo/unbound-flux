//! Projectile Lua (`Projectile` master script component).
//!
//! Vanilla installs `projectile` (makeProjectileCallbacks), `config`
//! (parameters over the projectile config), `entity` and `mcontroller`
//! (makeMovementControllerCallbacks: the plain MovementController, not the
//! actor controller) next to the shared `world` / `message` / `root` / `sb`.
//! The World owner moves the Projectile into the execution frame for each
//! script call and takes it back afterwards; `projectile.processAction`
//! requests are returned to the World owner, which runs them through the
//! Projectile's action processor right after the call.

use super::*;
use crate::entity::physics::{MovementParameters, PolyF};
use crate::entity::projectile::Projectile;

/// Master Projectile state lent to a script call.
#[derive(Debug, Clone)]
pub struct ProjectileFrameState {
    pub projectile: Projectile,
    /// `projectile.processAction(action)` requests, in call order.
    pub actions: Vec<JsonValue>,
}

impl ExecutionFrame {
    fn for_projectile(entity_id: i32, world: Arc<GameplayWorldSnapshot>, state: ProjectileFrameState) -> Self {
        let p = state.projectile.mc.position;
        let v = state.projectile.mc.velocity;
        let config = state.projectile.config.config.clone();
        Self {
            admin_protected: false,
            stagehand_dead: false,
            creature: None,
            entity_id,
            entity_type: "projectile".to_owned(),
            archetype: state.projectile.type_name().to_owned(),
            seed: 0,
            transform: EntityTransform {
                position: Vec2::new(p[0], p[1]),
                velocity: Vec2::new(v[0], v[1]),
                facing: if v[0] < 0.0 { -1 } else { 1 },
            },
            movement: super::object::inert_movement(),
            movement_runtime: MovementRuntimeState::default(),
            status: StatusControllerState::default(),
            persistent: false,
            keep_alive: false,
            unique_id: None,
            last_liquid_percentage: 0.0,
            parameters: Arc::new(state.projectile.parameters.clone()),
            config,
            world,
            object: None,
            projectile: Some(Box::new(state)),
            vehicle: None,
        }
    }
}

fn projectile_frame(host: &mut HostState, id: u64) -> Result<&mut ProjectileFrameState> {
    host.frame_mut(id)?
        .projectile
        .as_deref_mut()
        .context("projectile callback outside a Projectile execution frame")
}

/// Keep `entity.position` / `entity.velocity` in step with the controller.
fn sync_transform(host: &mut HostState, id: u64) -> Result<()> {
    let frame = host.frame_mut(id)?;
    if let Some(state) = frame.projectile.as_ref() {
        let p = state.projectile.mc.position;
        let v = state.projectile.mc.velocity;
        frame.transform.position = Vec2::new(p[0], p[1]);
        frame.transform.velocity = Vec2::new(v[0], v[1]);
    }
    Ok(())
}

fn v2(args: &[JsonValue], index: usize) -> Result<[f32; 2]> {
    let v = vec2_arg(args, index)?;
    Ok([v.x, v.y])
}

fn rect_json(r: crate::entity::physics::RectF) -> JsonValue { json!(r.to_array()) }
fn poly_json(p: &PolyF) -> JsonValue { p.to_json() }

/// `Projectile::makeProjectileCallbacks`.
pub(super) fn dispatch_projectile(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    let state = projectile_frame(host, id)?;
    let p = &mut state.projectile;
    match name {
        "getParameter" => {
            let key = &*string_arg(args, 0)?;
            Ok(p.get_parameter(key, args.get(1).cloned().unwrap_or(JsonValue::Null)))
        }
        "die" => { p.time_to_live = 0.0; Ok(JsonValue::Null) }
        "sourceEntity" => Ok(if p.source_entity == 0 { JsonValue::Null } else { json!(p.source_entity) }),
        "powerMultiplier" => Ok(json!(p.power_multiplier)),
        "timeToLive" => Ok(json!(p.time_to_live)),
        "setTimeToLive" => { p.time_to_live = f32_arg(args, 0)?; Ok(json!(p.time_to_live)) }
        "collision" => Ok(json!(p.collision)),
        "processAction" => {
            let action = args.first().cloned().context("processAction requires an action")?;
            // The effect waits for the World owner; an unknown command throws here.
            let command = action.as_str().or_else(|| action.get("action").and_then(JsonValue::as_str)).unwrap_or("");
            if !crate::entity::projectile::is_action(command) { bail!("Unknown projectile reap command {command}"); }
            state.actions.push(action);
            Ok(JsonValue::Null)
        }
        "power" => Ok(json!(p.power)),
        "setPower" => { p.power = f32_arg(args, 0)?; Ok(JsonValue::Null) }
        "setReferenceVelocity" => {
            let velocity = match args.first() { None | Some(JsonValue::Null) => None, Some(_) => Some(v2(args, 0)?) };
            p.set_reference_velocity(velocity);
            sync_transform(host, id)?;
            Ok(JsonValue::Null)
        }
        _ => bail!("unsupported projectile callback {name}"),
    }
}

/// `config.getParameter` for a Projectile: parameters, then the config.
pub(super) fn dispatch_projectile_config(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    match name {
        "getParameter" => dispatch_projectile(host, id, name, args),
        _ => bail!("unsupported config callback {name}"),
    }
}

/// `LuaBindings::makeMovementControllerCallbacks` over the Projectile's
/// MovementController.
pub(super) fn dispatch_projectile_mcontroller(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    let defaults = movement_defaults(host, name)?;
    let mc = &mut projectile_frame(host, id)?.projectile.mc;
    let value = movement_controller_callback(mc, defaults, name, args)?;
    sync_transform(host, id)?;
    Ok(value)
}

/// `/default_movement.config` for `resetParameters` (None for other calls).
pub(super) fn movement_defaults(host: &HostState, name: &str) -> Result<Option<JsonValue>> {
    Ok(match name {
        "resetParameters" => Some(host.root.as_ref().context("resetParameters requires the Rust root")?
            .entities().default_movement().clone()),
        _ => None,
    })
}

/// `LuaBindings::makeMovementControllerCallbacks` (the plain
/// MovementController set, shared by Projectiles and Vehicles).
pub(super) fn movement_controller_callback(
    mc: &mut crate::entity::physics::MovementController,
    defaults: Option<JsonValue>,
    name: &str,
    args: &[JsonValue],
) -> Result<JsonValue> {
    let dt = WORLD_TIMESTEP;
    Ok(match name {
        "parameters" => mc.parameters().to_json(),
        "applyParameters" => {
            let parameters = MovementParameters::from_json(args.first().unwrap_or(&JsonValue::Null))?;
            mc.apply_parameters(&parameters)?;
            JsonValue::Null
        }
        "resetParameters" => {
            let defaults = MovementParameters::from_json(&defaults.unwrap_or(JsonValue::Null))?;
            let parameters = MovementParameters::from_json(args.first().unwrap_or(&JsonValue::Null))?;
            mc.reset_parameters(&defaults, &parameters)?;
            JsonValue::Null
        }
        "mass" => json!(mc.mass()),
        "collisionPoly" => poly_json(mc.collision_poly()),
        "position" => json!(mc.position),
        "xPosition" => json!(mc.position[0]),
        "yPosition" => json!(mc.position[1]),
        "velocity" => json!(mc.velocity),
        "xVelocity" => json!(mc.velocity[0]),
        "yVelocity" => json!(mc.velocity[1]),
        "rotation" => json!(mc.rotation),
        "collisionBody" => poly_json(&mc.collision_body()),
        "collisionBoundBox" => rect_json(mc.collision_bound_box()),
        "localBoundBox" => rect_json(mc.local_bound_box()),
        "isColliding" => json!(mc.colliding),
        "isNullColliding" => json!(mc.null_colliding),
        "isCollisionStuck" => json!(mc.collision_stuck),
        "stickingDirection" => mc.sticking_direction.map_or(JsonValue::Null, |d| json!(d)),
        "liquidPercentage" => json!(mc.liquid_percentage),
        "liquidId" => json!(mc.liquid_id),
        "onGround" => json!(mc.on_ground),
        "zeroG" => json!(mc.zero_g),
        "atWorldLimit" => json!(mc.at_world_limit(bool_arg_default(args, 0, false)?)),
        "setPosition" => { mc.set_position(v2(args, 0)?); JsonValue::Null }
        "setXPosition" => { let y = mc.position[1]; mc.set_position([f32_arg(args, 0)?, y]); JsonValue::Null }
        "setYPosition" => { let x = mc.position[0]; mc.set_position([x, f32_arg(args, 0)?]); JsonValue::Null }
        "translate" => { mc.translate(v2(args, 0)?); JsonValue::Null }
        "setVelocity" => { mc.set_velocity(v2(args, 0)?); JsonValue::Null }
        "setXVelocity" => { mc.set_x_velocity(f32_arg(args, 0)?); JsonValue::Null }
        "setYVelocity" => { mc.set_y_velocity(f32_arg(args, 0)?); JsonValue::Null }
        "addMomentum" => { mc.add_momentum(v2(args, 0)?); JsonValue::Null }
        "setRotation" => { mc.set_rotation(f32_arg(args, 0)?); JsonValue::Null }
        "rotate" => { mc.rotate(f32_arg(args, 0)?, dt); JsonValue::Null }
        "accelerate" => { mc.accelerate(v2(args, 0)?, dt); JsonValue::Null }
        "force" => { mc.force(v2(args, 0)?, dt); JsonValue::Null }
        "approachVelocity" => { mc.approach_velocity(v2(args, 0)?, f32_arg(args, 1)?, dt); JsonValue::Null }
        "approachVelocityAlongAngle" => {
            mc.approach_velocity_along_angle(f32_arg(args, 0)?, f32_arg(args, 1)?, f32_arg(args, 2)?,
                bool_arg_default(args, 3, false)?, dt);
            JsonValue::Null
        }
        "approachXVelocity" => { mc.approach_x_velocity(f32_arg(args, 0)?, f32_arg(args, 1)?, dt); JsonValue::Null }
        "approachYVelocity" => { mc.approach_y_velocity(f32_arg(args, 0)?, f32_arg(args, 1)?, dt); JsonValue::Null }
        _ => bail!("unsupported mcontroller callback {name}"),
    })
}

/// `makeMovementControllerCallbacks` names (Projectile `mcontroller`).
pub(super) const MOVEMENT_CONTROLLER_CALLBACKS: &[&str] = &[
    "parameters", "applyParameters", "resetParameters", "mass", "collisionPoly", "position", "xPosition",
    "yPosition", "velocity", "xVelocity", "yVelocity", "rotation", "collisionBody", "collisionBoundBox",
    "localBoundBox", "isColliding", "isNullColliding", "isCollisionStuck", "stickingDirection",
    "liquidPercentage", "liquidId", "onGround", "zeroG", "atWorldLimit", "setPosition", "setXPosition",
    "setYPosition", "translate", "setVelocity", "setXVelocity", "setYVelocity", "addMomentum", "setRotation",
    "rotate", "accelerate", "force", "approachVelocity", "approachVelocityAlongAngle", "approachXVelocity",
    "approachYVelocity",
];

/// One script operation on a Projectile.
pub enum ProjectileScriptCall<'a> {
    /// `m_scriptComponent.update(updateDt())` when due.
    Update { step: u64 },
    /// `m_scriptComponent.invoke(function, args...)`.
    Invoke { function: &'a str, arguments: JsonValue },
}

/// Result of one Projectile script operation.
pub struct ProjectileScriptOutcome {
    pub projectile: Projectile,
    pub actions: Vec<JsonValue>,
    /// Return value of an invoke (`None`: no function, no context or error).
    pub value: Option<JsonValue>,
}

impl WorldGameplayLuaRuntime {
    /// Run one script operation for a scripted Projectile, creating its
    /// context (`init`) on first use. Script errors stop the script
    /// (LuaComponent::setError); the Projectile keeps flying without it.
    #[allow(clippy::too_many_arguments)]
    pub fn run_projectile(
        &mut self,
        entity_id: i32,
        projectile: Projectile,
        world: Arc<GameplayWorldSnapshot>,
        call: ProjectileScriptCall<'_>,
        tiles: Option<&mut dyn crate::gameplay_lua::GameplayTileView>,
        arena: Option<&mut ServerEntityMap>,
    ) -> Result<ProjectileScriptOutcome> {
        let _tiles = TileViewGuard::install(&self.host, tiles)?;
        let _arena = ArenaGuard::install(&self.host, arena)?;
        let key = ContextKey::Projectile(entity_id);
        let mut state = Some(ProjectileFrameState { projectile, actions: Vec::new() });
        if !self.contexts.contains_key(&key) {
            let projectile = &state.as_ref().expect("state present").projectile;
            let scripts = projectile.config.scripts.clone();
            let config = projectile.config.config.clone();
            let update_delta = projectile.script_update_delta();
            let backup = state.clone();
            let frame = ExecutionFrame::for_projectile(entity_id, world.clone(), state.take().expect("state present"));
            match self.ensure_context_with_storage(
                key.clone(), GameplayLuaLane::Entity, ScriptContextKind::Projectile, entity_id,
                &scripts, config, update_delta, None, Some(frame), JsonValue::Null,
            ) {
                Ok((_, returned)) => state = returned.and_then(|mut frame| frame.projectile.take()).map(|b| *b),
                Err(error) => {
                    tracing::error!(world = %self.world_id, entity_id, %error, "Projectile script init failed");
                    crate::starbound_lua::gameplay::report::record_gameplay_error(
                        &format!("{}:init:projectile", self.world_id),
                        scripts.first().map(String::as_str).unwrap_or("<unknown>"),
                        &error.to_string(),
                    );
                    // Remember the failure so the script is not retried.
                    let mut backup = backup.context("Projectile state lost during failed init")?;
                    backup.projectile.script_disabled = true;
                    return Ok(ProjectileScriptOutcome { projectile: backup.projectile, actions: Vec::new(), value: None });
                }
            }
        }
        let state = state.context("Projectile state lost during script init")?;
        let context_id = *self.contexts.get(&key).context("Projectile context disappeared")?;
        let (due, script_dt, failed) = {
            let host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            let context = host.context(context_id)?;
            let due = match call { ProjectileScriptCall::Update { step } => context.due(step), _ => true };
            (due, context.update_delta as f32 * WORLD_TIMESTEP, context.failed)
        };
        if failed || !due {
            return Ok(ProjectileScriptOutcome { projectile: state.projectile, actions: state.actions, value: None });
        }
        {
            let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            host.current_context = Some(context_id);
            host.current = Some(ExecutionFrame::for_projectile(entity_id, world, state));
        }
        let result = match &call {
            ProjectileScriptCall::Update { .. } => self.entity_lane_mut().update_context(context_id, script_dt).map(|()| None),
            ProjectileScriptCall::Invoke { function, arguments } => self.entity_lane_mut().call_context(context_id, function, arguments),
        };
        let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
        host.unwind_nested();
        let mut frame = host.current.take().context("Projectile execution frame lost during script call")?;
        host.current_context = None;
        host.take_entity_failure(entity_id);
        let value = match result {
            Ok(value) => {
                if let ProjectileScriptCall::Update { step } = call {
                    host.context_mut(context_id)?.last_update_step = Some(step);
                }
                value
            }
            Err(error) => {
                host.context_mut(context_id)?.failed = true;
                drop(host);
                tracing::error!(world = %self.world_id, entity_id, %error, "Projectile script failed; script stopped");
                crate::starbound_lua::gameplay::report::record_gameplay_error(
                    &format!("{}:projectile", self.world_id),
                    "<projectile>",
                    &error.to_string(),
                );
                None
            }
        };
        let state = *frame.projectile.take().context("Projectile frame state lost")?;
        Ok(ProjectileScriptOutcome { projectile: state.projectile, actions: state.actions, value })
    }

    /// `Projectile::uninit`: run `uninit` and drop the context.
    pub fn remove_projectile(&mut self, entity_id: i32, projectile: Projectile, world: Arc<GameplayWorldSnapshot>) -> Result<Projectile> {
        let Some(context_id) = self.contexts.remove(&ContextKey::Projectile(entity_id)) else { return Ok(projectile); };
        {
            let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            host.current_context = Some(context_id);
            host.current = Some(ExecutionFrame::for_projectile(entity_id, world, ProjectileFrameState { projectile, actions: Vec::new() }));
        }
        let destroyed = self.entity_lane_mut().destroy_context(context_id);
        let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
        host.unwind_nested();
        let frame = host.current.take();
        host.current_context = None;
        host.take_entity_failure(entity_id);
        host.remove_context(context_id);
        if let Err(error) = destroyed {
            tracing::warn!(world = %self.world_id, entity_id, %error, "Projectile script uninit failed");
        }
        frame.and_then(|mut frame| frame.projectile.take()).map(|state| state.projectile)
            .context("Projectile frame state lost during uninit")
    }
}
