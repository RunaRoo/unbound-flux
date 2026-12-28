//! Server-side movement glue: compiled actor movement profiles and the
//! runtime mirrors of the Vanilla controllers in `entity::physics`
//! (`MovementController` / `ActorMovementController`, ported 1:1 in
//! 0.38.0-alpha.16). The simplified AABB integrator of 0.34-0.38.0-alpha.15
//! is gone: ItemDrops and actors now run the real collision pipeline
//! (CollisionGenerator slopes, SAT separation, platforms, bounce, sticky,
//! slope sliding, liquid buoyancy/friction, rest).

use crate::entity::physics::{ActorMovementController, ActorMovementParameters, MovementController, PhysicsScratch, PhysicsWorld};
use anyhow::{Context, Result, bail};
use std::sync::Arc;
use serde::Serialize;
use serde_json::{Map as JsonMap, Value as JsonValue};

/// Tile collision kind as stored per tile (Vanilla `CollisionKind`).
pub type MovementTileCollision = crate::entity::physics::CollisionKind;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MovementParameters {
    pub mass: f32,
    pub gravity_multiplier: f32,
    pub bounce_factor: f32,
    pub stop_on_first_bounce: bool,
    pub max_movement_per_step: f32,
    pub speed_limit: Option<f32>,
    pub liquid_buoyancy: f32,
    pub air_buoyancy: f32,
    pub air_friction: f32,
    pub liquid_friction: f32,
    pub ground_friction: f32,
    pub collision_enabled: bool,
    pub friction_enabled: bool,
    pub gravity_enabled: bool,
    pub ignore_platform_collision: bool,
    pub rest_duration: i32,
}

/// Canonicalize one ActorMovementParameters JSON layer the same way Vanilla's
/// constructor does before `ActorMovementParameters::merge`. `collisionPoly`
/// is not an independent field: it fills any missing standing/crouching polygon.
fn canonical_actor_movement_layer(config: &JsonValue) -> Result<JsonValue> {
    let Some(object) = config.as_object() else {
        if config.is_null() {
            return Ok(JsonValue::Object(JsonMap::new()));
        }
        bail!("ActorMovementParameters must be an object");
    };
    let mut canonical = object.clone();
    let collision = object.get("collisionPoly").filter(|value| !value.is_null());
    let standing = object
        .get("standingPoly")
        .filter(|value| !value.is_null())
        .or(collision);
    let crouching = object
        .get("crouchingPoly")
        .filter(|value| !value.is_null())
        .or(collision);

    canonical.remove("collisionPoly");
    match standing {
        Some(value) => {
            canonical.insert("standingPoly".into(), value.clone());
        }
        None => {
            canonical.remove("standingPoly");
        }
    }
    match crouching {
        Some(value) => {
            canonical.insert("crouchingPoly".into(), value.clone());
        }
        None => {
            canonical.remove("crouchingPoly");
        }
    }
    Ok(JsonValue::Object(canonical))
}

/// `ActorMovementParameters(config).toJson()`: the known settings with their
/// types, the rest dropped.
pub(crate) fn actor_movement_parameters_json(config: &JsonValue) -> Result<JsonValue> {
    const FLOATS: &[&str] = &[
        "mass", "gravityMultiplier", "liquidBuoyancy", "airBuoyancy", "bounceFactor", "slopeSlidingFactor",
        "maxMovementPerStep", "maximumCorrection", "speedLimit", "stickyForce", "walkSpeed", "runSpeed", "flySpeed",
        "airFriction", "liquidFriction", "minimumLiquidPercentage", "liquidImpedance", "normalGroundFriction",
        "ambulatingGroundFriction", "groundForce", "airForce", "liquidForce", "fallStatusSpeedMin",
        "maximumPlatformCorrection", "maximumPlatformCorrectionVelocityFactor", "groundMovementMinimumSustain",
        "groundMovementMaximumSustain", "groundMovementCheckDistance", "pathExploreRate",
    ];
    const OTHERS: &[&str] = &[
        "stopOnFirstBounce", "enableSurfaceSlopeCorrection", "stickyCollision", "fallThroughSustainFrames",
        "physicsEffectCategories", "collisionEnabled", "frictionEnabled", "gravityEnabled",
    ];
    const JUMP_FLOATS: &[&str] =
        &["jumpSpeed", "jumpControlForce", "jumpInitialPercentage", "jumpHoldTime", "jumpTotalHoldTime", "reJumpDelay"];
    const JUMP_OTHERS: &[&str] = &["multiJump", "autoJump", "collisionCancelled"];
    let float = |value: &JsonValue| value.as_f64().map_or(JsonValue::Null, |number| serde_json::json!(f64::from(number as f32)));
    let pick = |source: &JsonValue, floats: &[&str], others: &[&str]| -> JsonMap<String, JsonValue> {
        let get = |key: &str| source.get(key).filter(|value| !value.is_null());
        floats.iter().filter_map(|key| Some(((*key).to_owned(), float(get(key)?))))
            .chain(others.iter().filter_map(|key| Some(((*key).to_owned(), get(key)?.clone()))))
            .collect()
    };
    let config = canonical_actor_movement_layer(config)?;
    let mut settings = pick(&config, FLOATS, OTHERS);
    for key in ["standingPoly", "crouchingPoly"] {
        if let Some(points) = config.get(key).and_then(JsonValue::as_array) {
            let mut points = points.iter()
                .map(|point| point.as_array().map(|point| point.iter().map(float).collect::<Vec<_>>()).unwrap_or_default())
                .collect::<Vec<_>>();
            // fixInsideOutPoly: Vanilla keeps every polygon clockwise.
            let at = |index: usize, axis: usize| points.get(index).and_then(|point| point.get(axis)).and_then(JsonValue::as_f64).unwrap_or(0.0);
            let side = |from: usize| [at((from + 1) % points.len(), 0) - at(from, 0), at((from + 1) % points.len(), 1) - at(from, 1)];
            if points.len() > 2 && side(1)[0] * side(0)[1] - side(1)[1] * side(0)[0] > 0.0 { points.reverse(); }
            let points = points.into_iter().map(JsonValue::Array).collect();
            settings.insert(key.to_owned(), JsonValue::Array(points));
        }
    }
    for key in ["airJumpProfile", "liquidJumpProfile"] {
        let profile = config.get(key).unwrap_or(&JsonValue::Null);
        settings.insert(key.to_owned(), JsonValue::Object(pick(profile, JUMP_FLOATS, JUMP_OTHERS)));
    }
    Ok(JsonValue::Object(settings))
}

impl ActorMovementProfile {
    /// `mcontroller.baseParameters()`: LuaConverter<ActorMovementParameters>
    /// leaves some settings out, and only the actor's own ones are there.
    pub(crate) fn script_parameters(&self) -> Result<JsonValue> {
        let mut settings = actor_movement_parameters_json(&self.parameters)?;
        if let Some(map) = settings.as_object_mut() {
            for hidden in ["stopOnFirstBounce", "enableSurfaceSlopeCorrection", "pathExploreRate"] { map.remove(hidden); }
            if self.actor.air_buoyancy.is_none() { map.remove("airBuoyancy"); }
        }
        Ok(settings)
    }
}

fn merge_actor_json(base: JsonValue, overlay: JsonValue) -> JsonValue {
    if overlay.is_null() {
        return base;
    }
    match (base, overlay) {
        (JsonValue::Object(mut base), JsonValue::Object(overlay)) => {
            for (key, value) in overlay {
                let current = base.remove(&key).unwrap_or(JsonValue::Null);
                base.insert(key, merge_actor_json(current, value));
            }
            JsonValue::Object(base)
        }
        (_, overlay) => overlay,
    }
}

/// Mirror `ActorMovementParameters::sensibleDefaults().merge(override)`.
///
/// A plain recursive JSON merge is subtly wrong when an override uses
/// `collisionPoly`: Vanilla's constructor first expands that alias into both
/// standing and crouching polygons, then the actor-parameter merge overrides
/// the defaults field-by-field.
pub(crate) fn merge_actor_movement_parameters(
    defaults: &JsonValue,
    overrides: &JsonValue,
) -> Result<JsonValue> {
    let defaults = canonical_actor_movement_layer(defaults)?;
    let overrides = canonical_actor_movement_layer(overrides)?;
    Ok(merge_actor_json(defaults, overrides))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActorMovementProfile {
    /// Effective asset parameters, shared across clones and exposed to Lua.
    #[serde(skip)]
    pub parameters: std::sync::Arc<JsonValue>,
    #[serde(skip)]
    pub polygon: std::sync::Arc<[crate::game::Vec2<f32>]>,
    /// Vanilla `ActorMovementParameters` of the actor layer only
    /// (`/default_actor_movement.config` merged with the entity override).
    #[serde(skip)]
    pub actor: std::sync::Arc<crate::entity::physics::ActorMovementParameters>,
    /// `/default_movement.config` (MovementController sensibleDefaults).
    #[serde(skip)]
    pub movement_defaults: std::sync::Arc<crate::entity::physics::MovementParameters>,
    pub movement: MovementParameters,
    pub collision_bounds: [f32; 4],
    pub walk_speed: f32,
    pub run_speed: f32,
    pub fly_speed: f32,
    pub minimum_liquid_percentage: f32,
    pub liquid_impedance: f32,
    pub normal_ground_friction: f32,
    pub ambulating_ground_friction: f32,
    pub ground_force: f32,
    pub air_force: f32,
    pub liquid_force: f32,
    pub jump_speed: f32,
    pub fall_status_speed_min: f32,
}

impl ActorMovementProfile {
    /// Compile a fully merged `/default_actor_movement.config` + entity override.
    /// This compatibility entry point expects every low-level MovementController
    /// value to be present in `config`; production actor compilation should use
    /// `from_merged_configs` so optional ActorMovementParameters can fall back to
    /// `/default_movement.config` exactly as Vanilla does.
    pub fn from_merged_config(config: &JsonValue) -> Result<Self> {
        Self::from_merged_configs(config, config)
    }

    /// Compile effective actor movement with Vanilla's two-stage defaults.
    ///
    /// `ActorMovementParameters` deliberately stores many low-level physics
    /// fields as `Maybe<T>`.  ActorMovementController passes those optionals to
    /// MovementController, whose already-installed `/default_movement.config`
    /// fills values that the actor layer did not specify.  Keeping the two
    /// layers separate is important: stock `/default_actor_movement.config`
    /// does not define fields such as `airBuoyancy` on every release.
    pub fn from_merged_configs(config: &JsonValue, movement_defaults: &JsonValue) -> Result<Self> {
        let object = config
            .as_object()
            .context("merged ActorMovementParameters must be an object")?;
        let low_level = movement_defaults
            .as_object()
            .context("/default_movement.config must be an object")?;
        let collision = object
            .get("standingPoly")
            .or_else(|| object.get("collisionPoly"))
            .context("ActorMovementParameters requires standingPoly/collisionPoly")?;
        let collision_bounds = polygon_bounds(collision)
            .context("ActorMovementParameters standing polygon is invalid")?;
        let movement = MovementParameters {
            mass: actor_or_movement_f32(object, low_level, "mass", "mass")?,
            gravity_multiplier: actor_or_movement_f32(
                object,
                low_level,
                "gravityMultiplier",
                "gravityMultiplier",
            )?,
            bounce_factor: actor_or_movement_f32(
                object,
                low_level,
                "bounceFactor",
                "bounceFactor",
            )?,
            stop_on_first_bounce: actor_or_movement_bool(
                object,
                low_level,
                "stopOnFirstBounce",
                "stopOnFirstBounce",
            )?,
            max_movement_per_step: actor_or_movement_f32(
                object,
                low_level,
                "maxMovementPerStep",
                "maxMovementPerStep",
            )?,
            speed_limit: actor_or_movement_optional_f32(
                object,
                low_level,
                "speedLimit",
                "speedLimit",
            )?,
            liquid_buoyancy: actor_or_movement_f32(
                object,
                low_level,
                "liquidBuoyancy",
                "liquidBuoyancy",
            )?,
            air_buoyancy: actor_or_movement_f32(object, low_level, "airBuoyancy", "airBuoyancy")?,
            air_friction: actor_or_movement_f32(object, low_level, "airFriction", "airFriction")?,
            liquid_friction: actor_or_movement_f32(
                object,
                low_level,
                "liquidFriction",
                "liquidFriction",
            )?,
            ground_friction: actor_or_movement_f32(
                object,
                low_level,
                "normalGroundFriction",
                "groundFriction",
            )?,
            collision_enabled: actor_or_movement_bool(
                object,
                low_level,
                "collisionEnabled",
                "collisionEnabled",
            )?,
            friction_enabled: actor_or_movement_bool(
                object,
                low_level,
                "frictionEnabled",
                "frictionEnabled",
            )?,
            gravity_enabled: actor_or_movement_bool(
                object,
                low_level,
                "gravityEnabled",
                "gravityEnabled",
            )?,
            // ActorMovementController computes this dynamically from controls;
            // the initial server-side profile starts with the normal value.
            ignore_platform_collision: false,
            // ActorMovementParameters has no restDuration member.  It remains
            // a MovementController default in Vanilla.
            rest_duration: movement_i32(low_level, "restDuration")?.unwrap_or(0),
        };
        // Zero is legal (Vanilla divides by it: any force acts at once).
        if movement.mass < 0.0 {
            bail!("ActorMovementParameters.mass must not be negative");
        }
        let minimum_liquid_percentage = actor_f32(object, "minimumLiquidPercentage")?;
        if !(0.0..=1.0).contains(&minimum_liquid_percentage) {
            bail!("ActorMovementParameters.minimumLiquidPercentage must be inside [0, 1]");
        }
        let jump_profile = object
            .get("airJumpProfile")
            .and_then(JsonValue::as_object)
            .context("ActorMovementParameters.airJumpProfile must be an object")?;
        let normal_ground_friction =
            actor_or_movement_f32(object, low_level, "normalGroundFriction", "groundFriction")?;
        let ambulating_ground_friction = actor_or_movement_f32(
            object,
            low_level,
            "ambulatingGroundFriction",
            "groundFriction",
        )?;
        Ok(Self {
            actor: std::sync::Arc::new(crate::entity::physics::ActorMovementParameters::from_json(config)
                .context("ActorMovementParameters")?),
            movement_defaults: std::sync::Arc::new(crate::entity::physics::MovementParameters::from_json(movement_defaults)
                .context("/default_movement.config")?),
            parameters: std::sync::Arc::new(merge_actor_json(
                movement_defaults.clone(),
                config.clone(),
            )),
            polygon: collision
                .as_array()
                .context("standingPoly must be an array")?
                .iter()
                .map(|point| {
                    let point = point
                        .as_array()
                        .context("polygon vertex must be a vector")?;
                    Ok(crate::game::Vec2::new(
                        point[0].as_f64().context("polygon x")? as f32,
                        point[1].as_f64().context("polygon y")? as f32,
                    ))
                })
                .collect::<Result<Vec<_>>>()?
                .into(),
            movement,
            collision_bounds,
            walk_speed: actor_f32(object, "walkSpeed")?,
            run_speed: actor_f32(object, "runSpeed")?,
            fly_speed: actor_f32(object, "flySpeed")?,
            minimum_liquid_percentage,
            liquid_impedance: actor_f32(object, "liquidImpedance")?,
            normal_ground_friction,
            ambulating_ground_friction,
            ground_force: actor_f32(object, "groundForce")?,
            air_force: actor_f32(object, "airForce")?,
            liquid_force: actor_f32(object, "liquidForce")?,
            jump_speed: actor_f32(jump_profile, "jumpSpeed")?,
            fall_status_speed_min: actor_f32(object, "fallStatusSpeedMin")?,
        })
    }
}

impl MovementParameters {
    /// Equivalent to `MovementParameters::sensibleDefaults().merge(specific)`
    /// for the static-tile subset used by ItemDrop.
    pub fn merged(defaults: &JsonValue, specific: Option<&JsonValue>) -> Result<Self> {
        let defaults = defaults
            .as_object()
            .context("/default_movement.config must be an object")?;
        let specific = match specific {
            Some(JsonValue::Object(value)) => Some(value),
            Some(JsonValue::Null) | None => None,
            Some(_) => bail!("movementSettings must be an object"),
        };
        let parameters = Self {
            mass: merged_f32(defaults, specific, "mass")?,
            gravity_multiplier: merged_f32(defaults, specific, "gravityMultiplier")?,
            bounce_factor: merged_f32(defaults, specific, "bounceFactor")?,
            stop_on_first_bounce: merged_bool(defaults, specific, "stopOnFirstBounce")?,
            max_movement_per_step: merged_f32(defaults, specific, "maxMovementPerStep")?,
            speed_limit: merged_optional_f32(defaults, specific, "speedLimit")?,
            liquid_buoyancy: merged_f32(defaults, specific, "liquidBuoyancy")?,
            air_buoyancy: merged_f32(defaults, specific, "airBuoyancy")?,
            air_friction: merged_f32(defaults, specific, "airFriction")?,
            liquid_friction: merged_f32(defaults, specific, "liquidFriction")?,
            ground_friction: merged_f32(defaults, specific, "groundFriction")?,
            collision_enabled: merged_bool(defaults, specific, "collisionEnabled")?,
            friction_enabled: merged_bool(defaults, specific, "frictionEnabled")?,
            gravity_enabled: merged_bool(defaults, specific, "gravityEnabled")?,
            ignore_platform_collision: merged_bool(defaults, specific, "ignorePlatformCollision")?,
            rest_duration: merged_optional_i32(defaults, specific, "restDuration")?.unwrap_or(0),
        };
        if parameters.mass < 0.0 {
            bail!("MovementParameters.mass must not be negative");
        }
        if parameters.max_movement_per_step < 0.0 {
            bail!("MovementParameters.maxMovementPerStep must be non-negative");
        }
        if parameters.air_friction < 0.0
            || parameters.liquid_friction < 0.0
            || parameters.ground_friction < 0.0
        {
            bail!("MovementParameters friction coefficients must be non-negative");
        }
        Ok(parameters)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ActorControlState {
    pub walking: bool,
    pub running: bool,
    pub moving_direction: i8,
    pub crouching: bool,
    pub flying: bool,
    pub jumping: bool,
    pub dropping: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MovementRuntimeState {
    pub actor_controls: Option<ActorControlState>,
    /// PathController moved the actor this tick (ActorMovementController
    /// tickMaster returns before MovementController physics).
    pub path_moved: Option<crate::entity::physics::PathMove>,
    pub colliding: bool,
    pub collision_stuck: bool,
    pub null_colliding: bool,
    pub on_ground: bool,
    pub zero_g: bool,
    pub mass: f32,
    pub resting: bool,
    pub rest_ticks: i32,
    /// Current collision AABB relative to entity position. ItemDrop starts with
    /// Vanilla's Drawable::boundBoxAll empty fallback until drawable-bound
    /// extraction is promoted server-side.
    pub collision_bounds: [f32; 4],
    /// Vanilla ActorMovementController of a master actor (monster, NPC).
    /// Created on the first physics tick; the fields above mirror it.
    pub actor: Option<Box<ActorMovementController>>,
    /// Vanilla MovementController of a plain physics body (ItemDrop).
    pub mc: Option<Box<MovementController>>,
    /// Base parameters the actor controller was built from (pointer
    /// identity of `ActorMovementProfile::actor`).
    pub actor_base: Option<Arc<ActorMovementParameters>>,
}

impl Default for MovementRuntimeState {
    fn default() -> Self {
        Self {
            actor_controls: None,
            path_moved: None,
            colliding: false,
            collision_stuck: false,
            null_colliding: false,
            on_ground: false,
            zero_g: false,
            mass: 1.0,
            resting: false,
            rest_ticks: 0,
            collision_bounds: [-0.5, -0.5, 0.5, 0.5],
            actor: None,
            mc: None,
            actor_base: None,
        }
    }
}

impl MovementRuntimeState {
    /// The actor's ActorMovementController, created from `profile` (Vanilla
    /// constructs it with the entity and resets base parameters once).
    pub fn ensure_actor(&mut self, profile: &ActorMovementProfile, position: [f32; 2], velocity: [f32; 2], facing: i8)
        -> Result<&mut ActorMovementController>
    {
        if self.actor.is_none() {
            let mut amc = ActorMovementController::new(&profile.movement_defaults, (*profile.actor).clone(), facing)?;
            amc.mc.position = position;
            amc.mc.velocity = velocity;
            self.actor_base = Some(profile.actor.clone());
            self.actor = Some(Box::new(amc));
        }
        Ok(self.actor.as_deref_mut().expect("actor controller was just created"))
    }

    /// `resetBaseParameters` when the configured (base) profile changed.
    pub fn set_actor_base(&mut self, profile: &ActorMovementProfile) -> Result<()> {
        let changed = !self.actor_base.as_ref().is_some_and(|base| Arc::ptr_eq(base, &profile.actor));
        if changed {
            if let Some(actor) = self.actor.as_mut() {
                actor.reset_base_parameters((*profile.actor).clone())?;
            }
            self.actor_base = Some(profile.actor.clone());
        }
        Ok(())
    }

    /// Copy the authoritative MovementController state into the mirrors the
    /// rest of the server (wire, Lua getters, AI) reads.
    pub fn publish(&mut self) {
        let mc = match (self.actor.as_deref(), self.mc.as_deref()) {
            (Some(actor), _) => &actor.mc,
            (None, Some(mc)) => mc,
            (None, None) => return,
        };
        self.colliding = mc.colliding;
        self.collision_stuck = mc.collision_stuck;
        self.null_colliding = mc.null_colliding;
        self.on_ground = mc.on_ground;
        self.zero_g = mc.zero_g;
        self.mass = mc.mass();
        self.resting = mc.resting;
        self.rest_ticks = mc.rest_ticks;
        if !mc.collision_poly().is_null() {
            self.collision_bounds = mc.local_bound_box().to_array();
        }
        if let Some(actor) = self.actor.as_deref() {
            self.actor_controls = Some(ActorControlState {
                walking: actor.walking,
                running: actor.running,
                moving_direction: actor.moving_direction,
                crouching: actor.crouching,
                flying: actor.flying,
                jumping: actor.jumping,
                dropping: false,
            });
        }
    }
}

/// Sync externally changed position/velocity into a MovementController the
/// way Vanilla's setters would (`setPosition` / `setVelocity` wake a resting
/// body), and honour other code clearing `resting` on the mirror.
pub fn sync_into_controller(mc: &mut MovementController, mirror_resting: bool, position: [f32; 2], velocity: [f32; 2]) {
    if !mirror_resting { mc.resting = false; }
    if mc.position != position { mc.set_position(position); }
    if mc.velocity != velocity { mc.set_velocity(velocity); }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct MovementTickResult {
    pub collision_correction: [f32; 2],
}

/// ItemDrop physics: Vanilla `MovementController::tickMaster` with the
/// ItemDrop parameter updates (`collisionPoly` from the drop bounds,
/// `collisionEnabled` / `gravityEnabled` per mode, applied persistently
/// like `applyParameters`).
#[allow(clippy::too_many_arguments)]
pub fn tick_drop_movement(
    defaults: &crate::entity::physics::MovementParameters,
    settings: &crate::entity::physics::MovementParameters,
    runtime: &mut MovementRuntimeState,
    position: &mut [f32; 2],
    velocity: &mut [f32; 2],
    dt: f32,
    world: &mut dyn PhysicsWorld,
    scratch: &mut PhysicsScratch,
    collision_enabled: bool,
    gravity_enabled: bool,
) -> Result<MovementTickResult> {
    if runtime.mc.is_none() {
        let mut mc = MovementController::new(defaults, settings)?;
        mc.position = *position;
        mc.velocity = *velocity;
        runtime.mc = Some(Box::new(mc));
    }
    let resting = runtime.resting;
    let bounds = crate::entity::physics::RectF::from_array(runtime.collision_bounds);
    let mc = runtime.mc.as_mut().expect("MovementController was just created");
    mc.init(world.geometry());
    let update = crate::entity::physics::MovementParameters {
        collision_poly: Some(crate::entity::physics::PolyF::from_rect(&bounds)),
        collision_enabled: Some(collision_enabled),
        gravity_enabled: Some(gravity_enabled),
        ..Default::default()
    };
    if mc.collision_poly() != update.collision_poly.as_ref().expect("set above")
        || mc.parameters().collision_enabled != update.collision_enabled
        || mc.parameters().gravity_enabled != update.gravity_enabled
    {
        mc.apply_parameters(&update)?;
    }
    sync_into_controller(mc, resting, *position, *velocity);
    mc.tick_master(world, scratch, dt)?;
    *position = mc.position;
    *velocity = mc.velocity;
    let correction = mc.collision_correction;
    runtime.publish();
    Ok(MovementTickResult { collision_correction: correction })
}

fn actor_or_movement<'a>(
    actor: &'a JsonMap<String, JsonValue>,
    movement: &'a JsonMap<String, JsonValue>,
    actor_key: &str,
    movement_key: &str,
) -> Option<&'a JsonValue> {
    actor
        .get(actor_key)
        .filter(|value| !value.is_null())
        .or_else(|| movement.get(movement_key).filter(|value| !value.is_null()))
}

fn actor_or_movement_f32(
    actor: &JsonMap<String, JsonValue>,
    movement: &JsonMap<String, JsonValue>,
    actor_key: &str,
    movement_key: &str,
) -> Result<f32> {
    let value = actor_or_movement(actor, movement, actor_key, movement_key).with_context(|| {
        format!(
            "ActorMovementParameters.{actor_key} and MovementParameters.{movement_key} are both missing"
        )
    })?;
    let value = value.as_f64().with_context(|| {
        format!(
            "ActorMovementParameters.{actor_key}/MovementParameters.{movement_key} must be numeric"
        )
    })? as f32;
    if !value.is_finite() {
        bail!("effective movement value {actor_key}/{movement_key} must be finite");
    }
    Ok(value)
}

fn actor_or_movement_optional_f32(
    actor: &JsonMap<String, JsonValue>,
    movement: &JsonMap<String, JsonValue>,
    actor_key: &str,
    movement_key: &str,
) -> Result<Option<f32>> {
    let Some(value) = actor_or_movement(actor, movement, actor_key, movement_key) else {
        return Ok(None);
    };
    let value = value.as_f64().with_context(|| {
        format!(
            "ActorMovementParameters.{actor_key}/MovementParameters.{movement_key} must be numeric"
        )
    })? as f32;
    if !value.is_finite() {
        bail!("effective movement value {actor_key}/{movement_key} must be finite");
    }
    Ok(Some(value))
}

fn actor_or_movement_bool(
    actor: &JsonMap<String, JsonValue>,
    movement: &JsonMap<String, JsonValue>,
    actor_key: &str,
    movement_key: &str,
) -> Result<bool> {
    actor_or_movement(actor, movement, actor_key, movement_key)
        .and_then(JsonValue::as_bool)
        .with_context(|| {
            format!(
                "ActorMovementParameters.{actor_key}/MovementParameters.{movement_key} must be boolean"
            )
        })
}

fn movement_i32(object: &JsonMap<String, JsonValue>, key: &str) -> Result<Option<i32>> {
    let Some(value) = object.get(key).filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let value = value
        .as_i64()
        .with_context(|| format!("MovementParameters.{key} must be integer"))?;
    Ok(Some(i32::try_from(value).with_context(|| {
        format!("MovementParameters.{key} exceeds i32")
    })?))
}

fn actor_f32(object: &JsonMap<String, JsonValue>, key: &str) -> Result<f32> {
    let value = object
        .get(key)
        .with_context(|| format!("ActorMovementParameters.{key} is missing"))?;
    let value = value
        .as_f64()
        .with_context(|| format!("ActorMovementParameters.{key} must be numeric"))?
        as f32;
    if !value.is_finite() {
        bail!("ActorMovementParameters.{key} must be finite");
    }
    Ok(value)
}

fn polygon_bounds(value: &JsonValue) -> Option<[f32; 4]> {
    let points = value.as_array()?;
    // An empty polygon is Vanilla's null collision poly (no collision).
    if points.is_empty() { return Some([0.0; 4]); }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for point in points {
        let point = point.as_array()?;
        let x = point.first()?.as_f64()? as f32;
        let y = point.get(1)?.as_f64()? as f32;
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    (min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite())
        .then_some([min_x, min_y, max_x, max_y])
}

fn merged<'a>(
    defaults: &'a JsonMap<String, JsonValue>,
    specific: Option<&'a JsonMap<String, JsonValue>>,
    key: &str,
) -> Option<&'a JsonValue> {
    specific
        .and_then(|value| value.get(key))
        .filter(|value| !value.is_null())
        .or_else(|| defaults.get(key).filter(|value| !value.is_null()))
}

fn merged_f32(
    defaults: &JsonMap<String, JsonValue>,
    specific: Option<&JsonMap<String, JsonValue>>,
    key: &str,
) -> Result<f32> {
    let value = merged(defaults, specific, key)
        .with_context(|| format!("MovementParameters.{key} is missing from sensible defaults"))?;
    let value = value
        .as_f64()
        .with_context(|| format!("MovementParameters.{key} must be numeric"))?
        as f32;
    if !value.is_finite() {
        bail!("MovementParameters.{key} must be finite");
    }
    Ok(value)
}

fn merged_optional_f32(
    defaults: &JsonMap<String, JsonValue>,
    specific: Option<&JsonMap<String, JsonValue>>,
    key: &str,
) -> Result<Option<f32>> {
    let Some(value) = merged(defaults, specific, key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let value = value
        .as_f64()
        .with_context(|| format!("MovementParameters.{key} must be numeric"))?
        as f32;
    if !value.is_finite() {
        bail!("MovementParameters.{key} must be finite");
    }
    Ok(Some(value))
}

fn merged_bool(
    defaults: &JsonMap<String, JsonValue>,
    specific: Option<&JsonMap<String, JsonValue>>,
    key: &str,
) -> Result<bool> {
    merged(defaults, specific, key)
        .and_then(JsonValue::as_bool)
        .with_context(|| {
            format!(
                "MovementParameters.{key} must be boolean in sensible defaults/specific settings"
            )
        })
}

fn merged_optional_i32(
    defaults: &JsonMap<String, JsonValue>,
    specific: Option<&JsonMap<String, JsonValue>>,
    key: &str,
) -> Result<Option<i32>> {
    let Some(value) = merged(defaults, specific, key) else {
        return Ok(None);
    };
    let value = value
        .as_i64()
        .with_context(|| format!("MovementParameters.{key} must be integer"))?;
    Ok(Some(i32::try_from(value).with_context(|| {
        format!("MovementParameters.{key} exceeds i32")
    })?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parameters() -> MovementParameters {
        MovementParameters {
            mass: 1.0,
            gravity_multiplier: 1.0,
            bounce_factor: 0.0,
            stop_on_first_bounce: false,
            max_movement_per_step: 0.1,
            speed_limit: None,
            liquid_buoyancy: 0.0,
            air_buoyancy: 0.0,
            air_friction: 0.0,
            liquid_friction: 0.0,
            ground_friction: 10.0,
            collision_enabled: true,
            friction_enabled: true,
            gravity_enabled: true,
            ignore_platform_collision: false,
            rest_duration: 5,
        }
    }

    #[test]
    fn actor_collision_poly_alias_overrides_both_default_actor_polygons() {
        let defaults = serde_json::json!({
            "standingPoly": [[-0.5, 0], [0.5, 0], [0.5, 1], [-0.5, 1]],
            "crouchingPoly": [[-0.5, 0], [0.5, 0], [0.5, 0.5], [-0.5, 0.5]],
            "walkSpeed": 2
        });
        let overrides = serde_json::json!({
            "collisionPoly": [[-1, -0.25], [1, -0.25], [1, 0.75], [-1, 0.75]],
            "walkSpeed": 3
        });
        let merged = merge_actor_movement_parameters(&defaults, &overrides).unwrap();
        let expected = &overrides["collisionPoly"];
        assert_eq!(&merged["standingPoly"], expected);
        assert_eq!(&merged["crouchingPoly"], expected);
        assert_eq!(merged["walkSpeed"], 3);
        assert!(merged.get("collisionPoly").is_none());
    }

    #[test]
    fn actor_explicit_polygon_wins_while_collision_alias_fills_the_other_pose() {
        let defaults = serde_json::json!({
            "standingPoly": [[0, 0], [1, 0], [1, 1]],
            "crouchingPoly": [[0, 0], [1, 0], [1, 0.5]]
        });
        let overrides = serde_json::json!({
            "collisionPoly": [[-1, 0], [1, 0], [0, 2]],
            "standingPoly": [[-2, 0], [2, 0], [0, 3]]
        });
        let merged = merge_actor_movement_parameters(&defaults, &overrides).unwrap();
        assert_eq!(merged["standingPoly"], overrides["standingPoly"]);
        assert_eq!(merged["crouchingPoly"], overrides["collisionPoly"]);
    }

    #[test]
    fn actor_optional_low_level_fields_fall_back_to_movement_defaults() {
        let actor = serde_json::json!({
            "standingPoly": [[-0.5, 0], [0.5, 0], [0.5, 1], [-0.5, 1]],
            "walkSpeed": 2,
            "runSpeed": 4,
            "flySpeed": 5,
            "minimumLiquidPercentage": 0.5,
            "liquidImpedance": 0.2,
            "normalGroundFriction": 9,
            "ambulatingGroundFriction": 4,
            "groundForce": 20,
            "airForce": 10,
            "liquidForce": 8,
            "airJumpProfile": {"jumpSpeed": 7},
            "fallStatusSpeedMin": -25
        });
        let low_level = serde_json::json!({
            "mass": 1,
            "gravityMultiplier": 1,
            "liquidBuoyancy": 0.8,
            "airBuoyancy": 0.0,
            "bounceFactor": 0,
            "stopOnFirstBounce": false,
            "maxMovementPerStep": 0.4,
            "speedLimit": null,
            "airFriction": 0.0,
            "liquidFriction": 0.0,
            "groundFriction": 10,
            "collisionEnabled": true,
            "frictionEnabled": true,
            "gravityEnabled": true,
            "restDuration": 5
        });
        let profile = ActorMovementProfile::from_merged_configs(&actor, &low_level).unwrap();
        assert_eq!(profile.movement.air_buoyancy, 0.0);
        assert_eq!(profile.movement.liquid_buoyancy, 0.8);
        assert_eq!(profile.movement.mass, 1.0);
        assert_eq!(profile.movement.rest_duration, 5);
        assert_eq!(profile.normal_ground_friction, 9.0);
        assert_eq!(profile.ambulating_ground_friction, 4.0);
    }
}
