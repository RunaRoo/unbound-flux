//! Port of `ActorMovementController` (ActorJumpProfile,
//! ActorMovementParameters, ActorMovementModifiers and the master tick of
//! ActorMovementController). PathController stays in `entity/pathing.rs`;
//! the path branch of `tickMaster` is `tick_path_moved`.
//!
//! Anchors: `EntityAnchorState` (entity id, position index) is resolved by
//! the World each tick (loungeable Objects today, vehicles later) and passed
//! in as an `EntityAnchor`, exactly what `AnchorableEntity::anchor` returns.

use super::collision::{CollisionKind, CollisionSet};
use super::movement_controller::*;
use super::poly::*;
use anyhow::{Result, bail};
use serde_json::Value as JsonValue;

/// Vanilla `GameTimer`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GameTimer {
    pub time: f32,
    pub timer: f32,
}

impl GameTimer {
    pub fn new(time: f32) -> Self { Self { time, timer: time } }
    /// `tick(dt)`: approach 0 by dt.
    pub fn tick(&mut self, dt: f32) -> bool {
        self.timer = if self.timer > 0.0 { (self.timer - dt).max(0.0) } else { (self.timer + dt).min(0.0) };
        self.timer == 0.0
    }
    pub fn ready(&self) -> bool { self.timer == 0.0 }
}

/// Vanilla `ActorJumpProfile`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ActorJumpProfile {
    pub jump_speed: Option<f32>,
    pub jump_control_force: Option<f32>,
    pub jump_initial_percentage: Option<f32>,
    pub jump_hold_time: Option<f32>,
    pub jump_total_hold_time: Option<f32>,
    pub multi_jump: Option<bool>,
    pub re_jump_delay: Option<f32>,
    pub auto_jump: Option<bool>,
    pub collision_cancelled: Option<bool>,
}

impl ActorJumpProfile {
    pub fn from_json(config: &JsonValue) -> Result<Self> {
        let o = match config {
            JsonValue::Null => return Ok(Self::default()),
            JsonValue::Object(o) => o,
            _ => bail!("ActorJumpProfile must be an object"),
        };
        Ok(Self {
            jump_speed: opt_f32(o, "jumpSpeed")?,
            jump_control_force: opt_f32(o, "jumpControlForce")?,
            jump_initial_percentage: opt_f32(o, "jumpInitialPercentage")?,
            jump_hold_time: opt_f32(o, "jumpHoldTime")?,
            jump_total_hold_time: opt_f32(o, "jumpTotalHoldTime")?,
            multi_jump: opt_bool(o, "multiJump")?,
            re_jump_delay: opt_f32(o, "reJumpDelay")?,
            auto_jump: opt_bool(o, "autoJump")?,
            collision_cancelled: opt_bool(o, "collisionCancelled")?,
        })
    }

    pub fn merge(&self, rhs: &Self) -> Self {
        Self {
            jump_speed: rhs.jump_speed.or(self.jump_speed),
            jump_control_force: rhs.jump_control_force.or(self.jump_control_force),
            jump_initial_percentage: rhs.jump_initial_percentage.or(self.jump_initial_percentage),
            jump_hold_time: rhs.jump_hold_time.or(self.jump_hold_time),
            jump_total_hold_time: rhs.jump_total_hold_time.or(self.jump_total_hold_time),
            multi_jump: rhs.multi_jump.or(self.multi_jump),
            re_jump_delay: rhs.re_jump_delay.or(self.re_jump_delay),
            auto_jump: rhs.auto_jump.or(self.auto_jump),
            collision_cancelled: rhs.collision_cancelled.or(self.collision_cancelled),
        }
    }
}

/// Vanilla `ActorMovementParameters`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ActorMovementParameters {
    pub mass: Option<f32>,
    pub gravity_multiplier: Option<f32>,
    pub liquid_buoyancy: Option<f32>,
    pub air_buoyancy: Option<f32>,
    pub bounce_factor: Option<f32>,
    pub stop_on_first_bounce: Option<bool>,
    pub enable_surface_slope_correction: Option<bool>,
    pub slope_sliding_factor: Option<f32>,
    pub max_movement_per_step: Option<f32>,
    pub maximum_correction: Option<f32>,
    pub speed_limit: Option<f32>,
    pub standing_poly: Option<PolyF>,
    pub crouching_poly: Option<PolyF>,
    pub sticky_collision: Option<bool>,
    pub sticky_force: Option<f32>,
    pub walk_speed: Option<f32>,
    pub run_speed: Option<f32>,
    pub fly_speed: Option<f32>,
    pub air_friction: Option<f32>,
    pub liquid_friction: Option<f32>,
    pub minimum_liquid_percentage: Option<f32>,
    pub liquid_impedance: Option<f32>,
    pub normal_ground_friction: Option<f32>,
    pub ambulating_ground_friction: Option<f32>,
    pub ground_force: Option<f32>,
    pub air_force: Option<f32>,
    pub liquid_force: Option<f32>,
    pub air_jump_profile: ActorJumpProfile,
    pub liquid_jump_profile: ActorJumpProfile,
    pub fall_status_speed_min: Option<f32>,
    pub fall_through_sustain_frames: Option<i32>,
    pub maximum_platform_correction: Option<f32>,
    pub maximum_platform_correction_velocity_factor: Option<f32>,
    pub physics_effect_categories: Option<Vec<String>>,
    pub ground_movement_minimum_sustain: Option<f32>,
    pub ground_movement_maximum_sustain: Option<f32>,
    pub ground_movement_check_distance: Option<f32>,
    pub collision_enabled: Option<bool>,
    pub friction_enabled: Option<bool>,
    pub gravity_enabled: Option<bool>,
    pub path_explore_rate: Option<f32>,
}

impl ActorMovementParameters {
    /// `ActorMovementParameters(Json)`; `collisionPoly` fills both polys.
    pub fn from_json(config: &JsonValue) -> Result<Self> {
        let o = match config {
            JsonValue::Null => return Ok(Self::default()),
            JsonValue::Object(o) => o,
            _ => bail!("ActorMovementParameters must be an object"),
        };
        let collision = opt_poly(o, "collisionPoly")?;
        let standing = opt_poly(o, "standingPoly")?.or_else(|| collision.clone());
        let crouching = opt_poly(o, "crouchingPoly")?.or(collision);
        Ok(Self {
            mass: opt_f32(o, "mass")?,
            gravity_multiplier: opt_f32(o, "gravityMultiplier")?,
            liquid_buoyancy: opt_f32(o, "liquidBuoyancy")?,
            air_buoyancy: opt_f32(o, "airBuoyancy")?,
            bounce_factor: opt_f32(o, "bounceFactor")?,
            stop_on_first_bounce: opt_bool(o, "stopOnFirstBounce")?,
            enable_surface_slope_correction: opt_bool(o, "enableSurfaceSlopeCorrection")?,
            slope_sliding_factor: opt_f32(o, "slopeSlidingFactor")?,
            max_movement_per_step: opt_f32(o, "maxMovementPerStep")?,
            maximum_correction: opt_f32(o, "maximumCorrection")?,
            speed_limit: opt_f32(o, "speedLimit")?,
            standing_poly: standing,
            crouching_poly: crouching,
            sticky_collision: opt_bool(o, "stickyCollision")?,
            sticky_force: opt_f32(o, "stickyForce")?,
            walk_speed: opt_f32(o, "walkSpeed")?,
            run_speed: opt_f32(o, "runSpeed")?,
            fly_speed: opt_f32(o, "flySpeed")?,
            air_friction: opt_f32(o, "airFriction")?,
            liquid_friction: opt_f32(o, "liquidFriction")?,
            minimum_liquid_percentage: opt_f32(o, "minimumLiquidPercentage")?,
            liquid_impedance: opt_f32(o, "liquidImpedance")?,
            normal_ground_friction: opt_f32(o, "normalGroundFriction")?,
            ambulating_ground_friction: opt_f32(o, "ambulatingGroundFriction")?,
            ground_force: opt_f32(o, "groundForce")?,
            air_force: opt_f32(o, "airForce")?,
            liquid_force: opt_f32(o, "liquidForce")?,
            air_jump_profile: ActorJumpProfile::from_json(o.get("airJumpProfile").unwrap_or(&JsonValue::Null))?,
            liquid_jump_profile: ActorJumpProfile::from_json(o.get("liquidJumpProfile").unwrap_or(&JsonValue::Null))?,
            fall_status_speed_min: opt_f32(o, "fallStatusSpeedMin")?,
            fall_through_sustain_frames: opt_i32(o, "fallThroughSustainFrames")?,
            maximum_platform_correction: opt_f32(o, "maximumPlatformCorrection")?,
            maximum_platform_correction_velocity_factor: opt_f32(o, "maximumPlatformCorrectionVelocityFactor")?,
            physics_effect_categories: opt_string_set(o, "physicsEffectCategories")?,
            ground_movement_minimum_sustain: opt_f32(o, "groundMovementMinimumSustain")?,
            ground_movement_maximum_sustain: opt_f32(o, "groundMovementMaximumSustain")?,
            ground_movement_check_distance: opt_f32(o, "groundMovementCheckDistance")?,
            collision_enabled: opt_bool(o, "collisionEnabled")?,
            friction_enabled: opt_bool(o, "frictionEnabled")?,
            gravity_enabled: opt_bool(o, "gravityEnabled")?,
            path_explore_rate: opt_f32(o, "pathExploreRate")?,
        })
    }

    /// `ActorMovementParameters::merge`.
    pub fn merge(&self, rhs: &Self) -> Self {
        Self {
            mass: rhs.mass.or(self.mass),
            gravity_multiplier: rhs.gravity_multiplier.or(self.gravity_multiplier),
            liquid_buoyancy: rhs.liquid_buoyancy.or(self.liquid_buoyancy),
            air_buoyancy: rhs.air_buoyancy.or(self.air_buoyancy),
            bounce_factor: rhs.bounce_factor.or(self.bounce_factor),
            stop_on_first_bounce: rhs.stop_on_first_bounce.or(self.stop_on_first_bounce),
            enable_surface_slope_correction: rhs.enable_surface_slope_correction.or(self.enable_surface_slope_correction),
            slope_sliding_factor: rhs.slope_sliding_factor.or(self.slope_sliding_factor),
            max_movement_per_step: rhs.max_movement_per_step.or(self.max_movement_per_step),
            maximum_correction: rhs.maximum_correction.or(self.maximum_correction),
            speed_limit: rhs.speed_limit.or(self.speed_limit),
            standing_poly: rhs.standing_poly.clone().or_else(|| self.standing_poly.clone()),
            crouching_poly: rhs.crouching_poly.clone().or_else(|| self.crouching_poly.clone()),
            sticky_collision: rhs.sticky_collision.or(self.sticky_collision),
            sticky_force: rhs.sticky_force.or(self.sticky_force),
            walk_speed: rhs.walk_speed.or(self.walk_speed),
            run_speed: rhs.run_speed.or(self.run_speed),
            fly_speed: rhs.fly_speed.or(self.fly_speed),
            air_friction: rhs.air_friction.or(self.air_friction),
            liquid_friction: rhs.liquid_friction.or(self.liquid_friction),
            minimum_liquid_percentage: rhs.minimum_liquid_percentage.or(self.minimum_liquid_percentage),
            liquid_impedance: rhs.liquid_impedance.or(self.liquid_impedance),
            normal_ground_friction: rhs.normal_ground_friction.or(self.normal_ground_friction),
            ambulating_ground_friction: rhs.ambulating_ground_friction.or(self.ambulating_ground_friction),
            ground_force: rhs.ground_force.or(self.ground_force),
            air_force: rhs.air_force.or(self.air_force),
            liquid_force: rhs.liquid_force.or(self.liquid_force),
            air_jump_profile: self.air_jump_profile.merge(&rhs.air_jump_profile),
            liquid_jump_profile: self.liquid_jump_profile.merge(&rhs.liquid_jump_profile),
            fall_status_speed_min: rhs.fall_status_speed_min.or(self.fall_status_speed_min),
            fall_through_sustain_frames: rhs.fall_through_sustain_frames.or(self.fall_through_sustain_frames),
            maximum_platform_correction: rhs.maximum_platform_correction.or(self.maximum_platform_correction),
            maximum_platform_correction_velocity_factor: rhs.maximum_platform_correction_velocity_factor
                .or(self.maximum_platform_correction_velocity_factor),
            physics_effect_categories: rhs.physics_effect_categories.clone().or_else(|| self.physics_effect_categories.clone()),
            ground_movement_minimum_sustain: rhs.ground_movement_minimum_sustain.or(self.ground_movement_minimum_sustain),
            ground_movement_maximum_sustain: rhs.ground_movement_maximum_sustain.or(self.ground_movement_maximum_sustain),
            ground_movement_check_distance: rhs.ground_movement_check_distance.or(self.ground_movement_check_distance),
            collision_enabled: rhs.collision_enabled.or(self.collision_enabled),
            friction_enabled: rhs.friction_enabled.or(self.friction_enabled),
            gravity_enabled: rhs.gravity_enabled.or(self.gravity_enabled),
            path_explore_rate: rhs.path_explore_rate.or(self.path_explore_rate),
        }
    }
}

/// Vanilla `ActorMovementModifiers`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActorMovementModifiers {
    pub ground_movement_modifier: f32,
    pub liquid_movement_modifier: f32,
    pub speed_modifier: f32,
    pub air_jump_modifier: f32,
    pub liquid_jump_modifier: f32,
    pub running_suppressed: bool,
    pub jumping_suppressed: bool,
    pub movement_suppressed: bool,
    pub facing_suppressed: bool,
}

impl Default for ActorMovementModifiers {
    fn default() -> Self {
        Self {
            ground_movement_modifier: 1.0,
            liquid_movement_modifier: 1.0,
            speed_modifier: 1.0,
            air_jump_modifier: 1.0,
            liquid_jump_modifier: 1.0,
            running_suppressed: false,
            jumping_suppressed: false,
            movement_suppressed: false,
            facing_suppressed: false,
        }
    }
}

impl ActorMovementModifiers {
    /// `ActorMovementModifiers(Json)`.
    pub fn from_json(config: &JsonValue) -> Result<Self> {
        let o = match config {
            JsonValue::Null => return Ok(Self::default()),
            JsonValue::Object(o) => o,
            _ => bail!("ActorMovementModifiers must be an object"),
        };
        let f = |key: &str| -> Result<f32> { Ok(opt_f32(o, key)?.unwrap_or(1.0)) };
        let b = |key: &str| -> Result<bool> { Ok(opt_bool(o, key)?.unwrap_or(false)) };
        Ok(Self {
            ground_movement_modifier: f("groundMovementModifier")?,
            liquid_movement_modifier: f("liquidMovementModifier")?,
            speed_modifier: f("speedModifier")?,
            air_jump_modifier: f("airJumpModifier")?,
            liquid_jump_modifier: f("liquidJumpModifier")?,
            running_suppressed: b("runningSuppressed")?,
            jumping_suppressed: b("jumpingSuppressed")?,
            facing_suppressed: b("facingSuppressed")?,
            movement_suppressed: b("movementSuppressed")?,
        })
    }

    /// `ActorMovementModifiers::combine`.
    pub fn combine(&self, rhs: &Self) -> Self {
        Self {
            ground_movement_modifier: self.ground_movement_modifier * rhs.ground_movement_modifier,
            liquid_movement_modifier: self.liquid_movement_modifier * rhs.liquid_movement_modifier,
            speed_modifier: self.speed_modifier * rhs.speed_modifier,
            air_jump_modifier: self.air_jump_modifier * rhs.air_jump_modifier,
            liquid_jump_modifier: self.liquid_jump_modifier * rhs.liquid_jump_modifier,
            running_suppressed: self.running_suppressed || rhs.running_suppressed,
            jumping_suppressed: self.jumping_suppressed || rhs.jumping_suppressed,
            facing_suppressed: self.facing_suppressed || rhs.facing_suppressed,
            movement_suppressed: self.movement_suppressed || rhs.movement_suppressed,
        }
    }
}

/// Vanilla `EntityAnchor` (the part ActorMovementController uses).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EntityAnchor {
    pub position: V2,
    pub exit_bottom_position: Option<V2>,
    /// -1 left, 1 right.
    pub direction: i8,
    pub angle: f32,
}

/// ActorMovementController `m_control*` accumulators for the next tick.
/// Every script component (entity script and each status script) adds to
/// them with `LuaActorMovementComponent::performControls`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ActorControls {
    pub rotation_rate: f32,
    pub acceleration: V2,
    pub force: V2,
    pub approach_velocities: Vec<(V2, f32)>,
    pub approach_velocity_along_angles: Vec<(f32, f32, f32, bool)>,
    pub movement: Option<i8>,
    pub face: Option<i8>,
    pub run: bool,
    pub crouch: bool,
    pub down: bool,
    pub jump: bool,
    pub jump_anyway: bool,
    pub fly: Option<V2>,
    pub parameters: ActorMovementParameters,
    pub modifiers: ActorMovementModifiers,
}

impl ActorControls {
    pub fn control_parameters(&mut self, p: &ActorMovementParameters) { self.parameters = self.parameters.merge(p); }
    pub fn control_modifiers(&mut self, m: &ActorMovementModifiers) { self.modifiers = self.modifiers.combine(m); }
    pub fn control_move(&mut self, direction: i8, run: bool) { self.movement = Some(direction); self.run = run; }
    pub fn control_jump(&mut self, even_if_unable: bool) { self.jump = true; self.jump_anyway |= even_if_unable; }
}

const BLOCK_DYNAMIC_PLATFORM_SLIPPERY: CollisionSet = CollisionSet::of(&[
    CollisionKind::Block, CollisionKind::Dynamic, CollisionKind::Platform, CollisionKind::Slippery,
]);

/// What the PathController did this tick, for the path branch of
/// `ActorMovementController::tickMaster`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathMove {
    /// `PathController::curAction`.
    pub action: Option<crate::entity::pathing::Action>,
    pub run: bool,
    /// `PathController::facing`.
    pub facing: Option<i8>,
    /// `m_controlFace`.
    pub face: Option<i8>,
}

/// Vanilla `ActorMovementController` master state.
#[derive(Debug, Clone, PartialEq)]
pub struct ActorMovementController {
    pub mc: MovementController,
    base_parameters: ActorMovementParameters,
    base_modifiers: ActorMovementModifiers,
    pub walking: bool,
    pub running: bool,
    pub moving_direction: i8,
    pub facing_direction: i8,
    pub crouching: bool,
    pub flying: bool,
    pub falling: bool,
    pub can_jump: bool,
    pub jumping: bool,
    pub ground_movement: bool,
    pub liquid_movement: bool,
    pub controls: ActorControls,
    /// `m_anchorState`: (anchorable entity id, position index).
    pub anchor_state: Option<(i32, usize)>,
    /// `m_entityAnchor`.
    pub entity_anchor: Option<EntityAnchor>,
    fall_through_sustain: i32,
    last_control_jump: bool,
    last_control_down: bool,
    re_jump_timer: GameTimer,
    jump_hold_timer: Option<GameTimer>,
    ground_movement_sustain_timer: GameTimer,
    target_horizontal_ambulating_velocity: f32,
}

impl ActorMovementController {
    /// `ActorMovementController(parameters)`; `base` must already be
    /// `/default_actor_movement.config` merged with the entity override.
    pub fn new(mc_defaults: &MovementParameters, base: ActorMovementParameters, facing: i8) -> Result<Self> {
        let mut amc = Self {
            mc: MovementController::new(mc_defaults, &MovementParameters::default())?,
            base_parameters: ActorMovementParameters::default(),
            base_modifiers: ActorMovementModifiers::default(),
            walking: false,
            running: false,
            moving_direction: facing,
            facing_direction: facing,
            crouching: false,
            flying: false,
            falling: false,
            can_jump: false,
            jumping: false,
            ground_movement: false,
            liquid_movement: false,
            controls: ActorControls::default(),
            anchor_state: None,
            entity_anchor: None,
            fall_through_sustain: 0,
            last_control_jump: false,
            last_control_down: false,
            re_jump_timer: GameTimer::default(),
            jump_hold_timer: None,
            ground_movement_sustain_timer: GameTimer::default(),
            target_horizontal_ambulating_velocity: 0.0,
        };
        amc.reset_base_parameters(base)?;
        Ok(amc)
    }

    pub fn base_parameters(&self) -> &ActorMovementParameters { &self.base_parameters }
    /// `resetBaseParameters` (caller supplies the merged defaults).
    pub fn reset_base_parameters(&mut self, base: ActorMovementParameters) -> Result<()> {
        self.base_parameters = base;
        let p = self.base_parameters.clone();
        self.apply_mc_parameters(&p)
    }
    /// `updateBaseParameters`.
    pub fn update_base_parameters(&mut self, p: &ActorMovementParameters) -> Result<()> {
        self.base_parameters = self.base_parameters.merge(p);
        let p = self.base_parameters.clone();
        self.apply_mc_parameters(&p)
    }
    pub fn base_modifiers(&self) -> &ActorMovementModifiers { &self.base_modifiers }
    pub fn update_base_modifiers(&mut self, m: &ActorMovementModifiers) { self.base_modifiers = self.base_modifiers.combine(m); }
    pub fn reset_base_modifiers(&mut self, m: ActorMovementModifiers) { self.base_modifiers = m; }

    /// `ActorMovementController::position` (anchor position while anchored).
    pub fn position(&self) -> V2 { self.entity_anchor.map_or(self.mc.position, |a| a.position) }
    /// `ActorMovementController::rotation`.
    pub fn rotation(&self) -> f32 { self.entity_anchor.map_or(self.mc.rotation, |a| a.angle) }
    /// `ActorMovementController::facingDirection`.
    pub fn facing(&self) -> i8 { self.entity_anchor.map_or(self.facing_direction, |a| a.direction) }
    /// `ActorMovementController::collisionBody`.
    pub fn collision_body(&self) -> PolyF {
        let mut poly = self.mc.collision_poly().clone();
        poly.rotate(self.rotation());
        poly.translate(self.position());
        poly
    }

    /// `setAnchorState` / `resetAnchorState` (`doSetAnchorState`). The caller
    /// resolves `anchor` for `state`; Vanilla throws when an anchor state
    /// names no anchorable entity or a disabled position.
    pub fn set_anchor_state(&mut self, state: Option<(i32, usize)>, anchor: Option<EntityAnchor>) -> Result<()> {
        if let Some((entity_id, index)) = state {
            if anchor.is_none() {
                bail!("No such anchorable entity id {entity_id} / enabled anchor position {index} in ActorMovementController::setAnchorState");
            }
        }
        let new_anchor = if state.is_some() { anchor } else { None };
        if new_anchor.is_none() {
            if let Some(exit) = self.entity_anchor.and_then(|a| a.exit_bottom_position) {
                let b = self.mc.local_bound_box();
                let bottom_mid = [b.center()[0], b.y_min()];
                self.mc.set_position(sub(exit, bottom_mid));
            }
        }
        self.anchor_state = state;
        self.entity_anchor = new_anchor;
        if let Some(anchor) = self.entity_anchor {
            self.mc.set_position(anchor.position);
        }
        Ok(())
    }

    /// `clearControls`.
    pub fn clear_controls(&mut self) { self.controls = ActorControls::default(); }

    /// Active (base merged with control) parameters, as `tickMaster` uses.
    pub fn active_parameters(&self) -> ActorMovementParameters { self.base_parameters.merge(&self.controls.parameters) }

    /// `applyMCParameters`.
    pub fn apply_mc_parameters(&mut self, parameters: &ActorMovementParameters) -> Result<()> {
        let mut mc = MovementParameters {
            mass: parameters.mass,
            ..Default::default()
        };
        mc.gravity_multiplier = if !self.mc.on_ground && self.mc.velocity[1] < 0.0 {
            Some(req(parameters.gravity_multiplier, "gravityMultiplier")?)
        } else {
            parameters.gravity_multiplier
        };
        mc.liquid_buoyancy = parameters.liquid_buoyancy;
        mc.air_buoyancy = parameters.air_buoyancy;
        mc.bounce_factor = parameters.bounce_factor;
        mc.stop_on_first_bounce = parameters.stop_on_first_bounce;
        mc.enable_surface_slope_correction = parameters.enable_surface_slope_correction;
        mc.slope_sliding_factor = parameters.slope_sliding_factor;
        mc.max_movement_per_step = parameters.max_movement_per_step;
        mc.collision_poly = Some(if self.crouching {
            parameters.crouching_poly.clone()
        } else {
            parameters.standing_poly.clone()
        }.ok_or_else(|| anyhow::anyhow!("ActorMovementParameters standingPoly/crouchingPoly is unset"))?);
        mc.sticky_collision = parameters.sticky_collision;
        mc.sticky_force = parameters.sticky_force;
        mc.air_friction = parameters.air_friction;
        mc.liquid_friction = parameters.liquid_friction;

        // 'ambulatingGroundFriction' while walking/running in the target
        // direction no faster than the target speed.
        let relative_x_velocity = self.mc.velocity[0] - self.mc.surface_velocity[0];
        let use_ambulating = (self.walking || self.running)
            && 1f32.copysign(self.target_horizontal_ambulating_velocity) == 1f32.copysign(relative_x_velocity)
            && relative_x_velocity.abs() <= self.target_horizontal_ambulating_velocity.abs();
        mc.ground_friction = if use_ambulating { parameters.ambulating_ground_friction } else { parameters.normal_ground_friction };

        mc.collision_enabled = parameters.collision_enabled;
        mc.friction_enabled = parameters.friction_enabled;
        mc.gravity_enabled = parameters.gravity_enabled;
        mc.ignore_platform_collision = Some(self.fall_through_sustain > 0 || self.controls.fly.is_some() || self.controls.down);
        mc.maximum_platform_correction = parameters.maximum_platform_correction;
        mc.maximum_platform_correction_velocity_factor = parameters.maximum_platform_correction_velocity_factor;
        mc.physics_effect_categories = parameters.physics_effect_categories.clone();
        mc.maximum_correction = parameters.maximum_correction;
        mc.speed_limit = parameters.speed_limit;
        self.mc.apply_parameters(&mc)
    }

    /// Path branch of `tickMaster`: the PathController already moved the
    /// actor; MovementController only refreshes liquid and force regions and
    /// the ground flag comes from the path action.
    pub fn tick_path_moved(&mut self, world: &mut dyn PhysicsWorld, path: PathMove) -> Result<()> {
        use crate::entity::pathing::Action;
        let active = self.active_parameters();
        let mut on_ground = false;
        if let Some(action) = path.action {
            let rising = self.mc.velocity[1] >= 0.0;
            self.walking = action == Action::Walk && !path.run;
            self.running = action == Action::Walk && path.run;
            self.flying = matches!(action, Action::Fly | Action::Swim);
            self.falling = (action == Action::Arc && !rising) || action == Action::Drop;
            self.jumping = action == Action::Arc && rising;
            on_ground = matches!(action, Action::Walk | Action::Drop | Action::Jump);
            if matches!(action, Action::Land | Action::Jump) {
                self.liquid_movement = self.mc.liquid_percentage >= active.minimum_liquid_percentage.unwrap_or(1.0);
                self.ground_movement = !self.liquid_movement;
                on_ground &= self.ground_movement;
            } else {
                self.liquid_movement = action == Action::Swim;
                self.ground_movement = !matches!(action, Action::Arc | Action::Swim);
            }
        } else {
            self.walking = false;
            self.running = false;
        }
        self.facing_direction = path.face.or(path.facing).unwrap_or(self.facing_direction);
        self.moving_direction = path.facing.unwrap_or(self.facing_direction);
        self.apply_mc_parameters(&active)?;
        self.mc.update_liquid_percentage(world)?;
        self.mc.update_force_regions();
        self.mc.on_ground = on_ground;
        self.clear_controls();
        Ok(())
    }

    /// `ActorMovementController::tickMaster` (path moves: `tick_path_moved`).
    /// `anchor` is the current resolution of `anchor_state` this tick.
    pub fn tick_master(&mut self, world: &mut dyn PhysicsWorld, scratch: &mut PhysicsScratch, dt: f32, anchor: Option<EntityAnchor>) -> Result<()> {
        if self.anchor_state.is_some() {
            match anchor {
                Some(anchor) => self.entity_anchor = Some(anchor),
                None => self.set_anchor_state(None, None)?,
            }
        }
        if let Some(anchor) = self.entity_anchor {
            self.walking = false;
            self.running = false;
            self.crouching = false;
            self.flying = false;
            self.falling = false;
            self.can_jump = false;
            self.jumping = false;
            self.ground_movement = false;
            self.liquid_movement = false;
            self.mc.set_velocity(div(sub(anchor.position, self.mc.position), dt));
            self.mc.tick_master(world, scratch, dt)?;
            self.mc.set_position(anchor.position);
            self.clear_controls();
            return Ok(());
        }
        let active = self.active_parameters();
        let modifiers = self.base_modifiers.combine(&self.controls.modifiers);

        if modifiers.movement_suppressed {
            self.controls.movement = None;
            self.controls.run = false;
            self.controls.crouch = false;
            self.controls.down = false;
            self.controls.jump = false;
            self.controls.fly = None;
        }

        // Basic consistency checks.
        if self.controls.fly.is_some() { self.controls.movement = None; }
        if (self.controls.down && !self.last_control_down) || self.controls.fly.is_some() {
            self.fall_through_sustain = req(active.fall_through_sustain_frames, "fallThroughSustainFrames")?;
        } else if self.fall_through_sustain > 0 {
            self.fall_through_sustain -= 1;
        }

        self.apply_mc_parameters(&active)?;

        self.target_horizontal_ambulating_velocity = 0.0;

        let controls = self.controls.clone();
        self.mc.rotate(controls.rotation_rate, dt);
        self.mc.accelerate(controls.acceleration, dt);
        self.mc.force(controls.force, dt);
        for (target, force) in &controls.approach_velocities {
            self.mc.approach_velocity(mul(*target, modifiers.speed_modifier), *force, dt);
        }
        for (angle, target, force, positive_only) in &controls.approach_velocity_along_angles {
            self.mc.approach_velocity_along_angle(*angle, target * modifiers.speed_modifier, *force, *positive_only, dt);
        }

        self.liquid_movement = self.mc.liquid_percentage >= req(active.minimum_liquid_percentage, "minimumLiquidPercentage")?;
        let liquid_impedance = req(active.liquid_impedance, "liquidImpedance")? * self.mc.liquid_percentage;

        let mut updated_moving_direction: Option<i8> = None;
        let running = controls.run && !modifiers.running_suppressed;

        if let Some(fly) = controls.fly {
            let mut fly_velocity = fly;
            if mag_sq(fly_velocity) != 0.0 {
                fly_velocity = mul(normalized(fly_velocity), req(active.fly_speed, "flySpeed")?);
            }
            if self.liquid_movement {
                self.mc.approach_velocity(
                    mul(fly_velocity, (1.0 - liquid_impedance) * modifiers.speed_modifier),
                    req(active.liquid_force, "liquidForce")? * modifiers.liquid_movement_modifier, dt);
            } else {
                self.mc.approach_velocity(mul(fly_velocity, modifiers.speed_modifier), req(active.air_force, "airForce")?, dt);
            }
            if fly_velocity[0] > 0.0 {
                updated_moving_direction = Some(1);
            } else if fly_velocity[0] < 0.0 {
                updated_moving_direction = Some(-1);
            }
            self.ground_movement_sustain_timer = GameTimer::new(0.0);
        } else {
            let (jump_modifier, jump_profile) = if self.liquid_movement {
                let mut profile = active.liquid_jump_profile;
                profile.jump_speed = Some(req(profile.jump_speed, "liquidJumpProfile.jumpSpeed")? * (1.0 - liquid_impedance));
                (modifiers.liquid_jump_modifier, profile)
            } else {
                (modifiers.air_jump_modifier, active.air_jump_profile)
            };

            let mut start_jump = false;
            let mut hold_jump = false;

            let min_ground_sustain = req(active.ground_movement_minimum_sustain, "groundMovementMinimumSustain")?;
            let max_ground_sustain = req(active.ground_movement_maximum_sustain, "groundMovementMaximumSustain")?;
            let ground_check_distance = req(active.ground_movement_check_distance, "groundMovementCheckDistance")?;

            self.ground_movement_sustain_timer.tick(dt);
            if self.mc.on_ground {
                self.ground_movement_sustain_timer = GameTimer::new(max_ground_sustain);
            } else if !self.ground_movement_sustain_timer.ready()
                && ground_check_distance > 0.0
                && max_ground_sustain - self.ground_movement_sustain_timer.timer > min_ground_sustain
            {
                let mut body = self.mc.collision_body();
                body.translate([0.0, -ground_check_distance]);
                if !poly_collision(&body, BLOCK_DYNAMIC_PLATFORM_SLIPPERY, world, scratch)? {
                    self.ground_movement_sustain_timer = GameTimer::new(0.0);
                }
            }

            let standing_jumpable = !self.ground_movement_sustain_timer.ready();
            let control_jump = controls.jump && (!modifiers.jumping_suppressed || controls.jump_anyway);

            let auto_jump = req(jump_profile.auto_jump, "jumpProfile.autoJump")?;
            if self.re_jump_timer.ready() && control_jump && (auto_jump || !self.last_control_jump) {
                if standing_jumpable || req(jump_profile.multi_jump, "jumpProfile.multiJump")? || controls.jump_anyway {
                    start_jump = true;
                }
            } else if self.jumping && control_jump && self.jump_hold_timer.is_none_or(|t| !t.ready()) {
                if !req(jump_profile.collision_cancelled, "jumpProfile.collisionCancelled")? || self.mc.collision_correction[1] >= 0.0 {
                    hold_jump = true;
                }
            }

            let jump_speed = req(jump_profile.jump_speed, "jumpProfile.jumpSpeed")?;
            if start_jump {
                self.jumping = true;
                self.re_jump_timer = GameTimer::new(req(jump_profile.re_jump_delay, "jumpProfile.reJumpDelay")?);
                let hold_time = req(jump_profile.jump_hold_time, "jumpProfile.jumpHoldTime")?;
                self.jump_hold_timer = (hold_time >= 0.0).then(|| GameTimer::new(hold_time));
                let initial = req(jump_profile.jump_initial_percentage, "jumpProfile.jumpInitialPercentage")?;
                self.mc.set_y_velocity(self.mc.velocity[1] + jump_speed * initial * jump_modifier);
                self.ground_movement_sustain_timer = GameTimer::new(0.0);
            } else if hold_jump {
                self.re_jump_timer.tick(dt);
                if let Some(timer) = self.jump_hold_timer.as_mut() { timer.tick(dt); }
                let control_force = req(jump_profile.jump_control_force, "jumpProfile.jumpControlForce")?;
                self.mc.approach_y_velocity(jump_speed * jump_modifier, control_force * jump_modifier, dt);
            } else {
                self.jumping = false;
                self.re_jump_timer.tick(dt);
            }

            let walk_speed = req(active.walk_speed, "walkSpeed")?;
            let run_speed = req(active.run_speed, "runSpeed")?;
            match controls.movement {
                Some(direction) if direction < 0 => {
                    updated_moving_direction = Some(-1);
                    self.target_horizontal_ambulating_velocity =
                        -1.0 * if running { run_speed * modifiers.speed_modifier } else { walk_speed * modifiers.speed_modifier };
                }
                Some(direction) if direction > 0 => {
                    updated_moving_direction = Some(1);
                    self.target_horizontal_ambulating_velocity =
                        if running { run_speed * modifiers.speed_modifier } else { walk_speed * modifiers.speed_modifier };
                }
                _ => {}
            }

            if self.liquid_movement {
                self.target_horizontal_ambulating_velocity *= 1.0 - liquid_impedance;
            }

            let surface_velocity = self.mc.surface_velocity;
            let x_velocity = self.mc.velocity[0];
            // Don't ambulate when already faster than the target this way.
            let ambulation_would_accelerate = (self.target_horizontal_ambulating_velocity + surface_velocity[0]).abs() > x_velocity.abs()
                || (self.target_horizontal_ambulating_velocity < 0.0) != (x_velocity < 0.0);

            if self.target_horizontal_ambulating_velocity != 0.0 && ambulation_would_accelerate {
                let ambulating_accel = if self.mc.on_ground {
                    req(active.ground_force, "groundForce")? * modifiers.ground_movement_modifier
                } else if self.liquid_movement {
                    req(active.liquid_force, "liquidForce")? * modifiers.liquid_movement_modifier
                } else {
                    req(active.air_force, "airForce")?
                };
                self.mc.approach_x_velocity(self.target_horizontal_ambulating_velocity + surface_velocity[0], ambulating_accel, dt);
            }
        }

        if let Some(direction) = updated_moving_direction {
            self.moving_direction = direction;
        }

        if !modifiers.facing_suppressed {
            if let Some(face) = controls.face {
                self.facing_direction = face;
            } else if let Some(direction) = updated_moving_direction {
                self.facing_direction = direction;
            }
        }

        self.ground_movement = !self.ground_movement_sustain_timer.ready();
        if self.ground_movement {
            self.running = running && controls.movement.is_some();
            self.walking = !running && controls.movement.is_some();
            self.crouching = controls.crouch && controls.movement.is_none();
        }
        self.flying = controls.fly.is_some();

        self.falling = self.mc.velocity[1] < req(active.fall_status_speed_min, "fallStatusSpeedMin")? && !self.ground_movement;

        self.mc.tick_master(world, scratch, dt)?;

        self.last_control_jump = controls.jump;
        self.last_control_down = controls.down;

        let multi_jump = if self.liquid_movement {
            active.liquid_jump_profile.multi_jump
        } else {
            active.air_jump_profile.multi_jump
        };
        self.can_jump = self.re_jump_timer.ready()
            && (!self.ground_movement_sustain_timer.ready() || req(multi_jump, "jumpProfile.multiJump")?);

        self.clear_controls();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{entity::pathing::Action, game::WorldGeometry};
    use serde_json::json;

    struct Air;
    impl PhysicsWorld for Air {
        fn geometry(&self) -> WorldGeometry { WorldGeometry::new(100, 100) }
        fn gravity(&mut self, _: V2) -> Result<f32> { Ok(80.0) }
        fn tile_collision(&mut self, _: i32, _: i32) -> Result<CollisionKind> { Ok(CollisionKind::None) }
        fn liquid_level(&mut self, _: &RectF) -> Result<(u8, f32)> { Ok((0, 0.0)) }
        fn liquid_level_at(&mut self, _: [i32; 2]) -> Result<(u8, f32)> { Ok((0, 0.0)) }
    }

    /// Clients pick the walk, run, jump, fall and swim animation from these
    /// flags, so a path move has to set them like a controlled one.
    #[test]
    fn a_path_move_sets_the_animation_state() {
        let defaults = MovementParameters::from_json(&json!({
            "mass": 1.0, "gravityMultiplier": 1.0, "liquidBuoyancy": 0.0, "airBuoyancy": 0.0,
            "bounceFactor": 0.0, "stopOnFirstBounce": false, "enableSurfaceSlopeCorrection": true,
            "slopeSlidingFactor": 0.0, "maxMovementPerStep": 0.4, "maximumCorrection": 3.0,
            "collisionPoly": [[-0.5, -1.0], [0.5, -1.0], [0.5, 1.0], [-0.5, 1.0]],
            "stickyCollision": false, "stickyForce": 0.0, "airFriction": 0.0, "liquidFriction": 0.0,
            "groundFriction": 20.0, "collisionEnabled": true, "frictionEnabled": true, "gravityEnabled": true,
            "ignorePlatformCollision": false, "maximumPlatformCorrection": 0.25,
            "maximumPlatformCorrectionVelocityFactor": 0.03, "restDuration": 0
        })).unwrap();
        let body = defaults.collision_poly.clone().unwrap();
        let mut amc = ActorMovementController::new(&defaults, ActorMovementParameters { gravity_multiplier: Some(1.0), standing_poly: Some(body.clone()), crouching_poly: Some(body), ..Default::default() }, 1).unwrap();
        let mut step = |action, run, velocity: f32| {
            amc.mc.velocity = [0.0, velocity];
            amc.tick_path_moved(&mut Air, PathMove { action: Some(action), run, facing: Some(-1), face: None }).unwrap();
            assert_eq!((amc.facing_direction, amc.moving_direction), (-1, -1));
            (amc.walking, amc.running, amc.jumping, amc.falling, amc.flying, amc.ground_movement, amc.mc.on_ground)
        };
        assert_eq!(step(Action::Walk, false, 0.0), (true, false, false, false, false, true, true));
        assert_eq!(step(Action::Walk, true, 0.0), (false, true, false, false, false, true, true));
        assert_eq!(step(Action::Arc, false, 5.0), (false, false, true, false, false, false, false));
        assert_eq!(step(Action::Arc, false, -5.0), (false, false, false, true, false, false, false));
        assert_eq!(step(Action::Swim, false, 0.0), (false, false, false, false, true, false, false));
    }
}
