//! Line-by-line port of `MovementController` (server master
//! side). The original is the specification; every method cites the Vanilla
//! function it reproduces.
//!
//! Deliberate deviations (documented in CHANGELOG 0.38.0-alpha.16):
//! - `velocityDirection` for a zero relative velocity is the zero vector
//!   instead of Vanilla's 0/0 NaN (only reachable when a resting body with a
//!   non-zero `bounceFactor` is corrected; Vanilla then poisons the velocity
//!   with NaN forever).
//! - The number of collision sub-steps per tick is capped at
//!   `MAXIMUM_STEPS` (bounded work per tick; Vanilla is unbounded for
//!   absurd velocities when `speedLimit` is unset).
//! - Collision polygons with equal sort distance keep query order (stable
//!   sort); Vanilla's `std::sort` order for ties is implementation-defined.
//!
//! Moving collisions of PhysicsEntities (vehicles, moving platforms) and
//! force regions come from `PhysicsWorld`; Flux has no physics entities yet,
//! so the World adapter reports none, which is the true state, not a fake.

use super::moving_collisions::MovingCollisionId;
use super::collision::{CollisionBlock, CollisionGenerator, CollisionKind};
use super::poly::*;
use crate::game::WorldGeometry;
use anyhow::{Context, Result, bail};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

/// Upper bound on collision sub-steps per tick (see module docs).
pub const MAXIMUM_STEPS: u32 = 256;

/// World access MovementController needs (`World` interface subset).
pub trait PhysicsWorld {
    fn geometry(&self) -> WorldGeometry;
    /// `World::gravity(pos)`.
    fn gravity(&mut self, position: V2) -> Result<f32>;
    /// Collision kind of one tile (x unwrapped; the adapter wraps). Tiles
    /// outside the World or not loaded are `Null`.
    fn tile_collision(&mut self, x: i32, y: i32) -> Result<CollisionKind>;
    /// `WorldImpl::liquidLevel(region)`: (most common liquid id, level).
    fn liquid_level(&mut self, region: &RectF) -> Result<(u8, f32)>;
    /// `World::liquidLevel(Vec2I)` for an empty body.
    fn liquid_level_at(&mut self, tile: [i32; 2]) -> Result<(u8, f32)>;
}

/// Vanilla `MovementParameters` (every member `Maybe`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MovementParameters {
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
    pub discontinuity_threshold: Option<f32>,
    pub collision_poly: Option<PolyF>,
    pub sticky_collision: Option<bool>,
    pub sticky_force: Option<f32>,
    pub air_friction: Option<f32>,
    pub liquid_friction: Option<f32>,
    pub ground_friction: Option<f32>,
    pub collision_enabled: Option<bool>,
    pub friction_enabled: Option<bool>,
    pub gravity_enabled: Option<bool>,
    pub ignore_platform_collision: Option<bool>,
    pub maximum_platform_correction: Option<f32>,
    pub maximum_platform_correction_velocity_factor: Option<f32>,
    pub physics_effect_categories: Option<Vec<String>>,
    pub rest_duration: Option<i32>,
}

pub(crate) fn opt_f32(o: &JsonMap<String, JsonValue>, key: &str) -> Result<Option<f32>> {
    match o.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => {
            let v = value.as_f64().with_context(|| format!("movement parameter '{key}' must be a number"))? as f32;
            if !v.is_finite() { bail!("movement parameter '{key}' must be finite"); }
            Ok(Some(v))
        }
    }
}

pub(crate) fn opt_bool(o: &JsonMap<String, JsonValue>, key: &str) -> Result<Option<bool>> {
    match o.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => Ok(Some(value.as_bool().with_context(|| format!("movement parameter '{key}' must be a boolean"))?)),
    }
}

pub(crate) fn opt_i32(o: &JsonMap<String, JsonValue>, key: &str) -> Result<Option<i32>> {
    match o.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => {
            let v = value.as_f64().with_context(|| format!("movement parameter '{key}' must be a number"))?;
            Ok(Some(v as i32))
        }
    }
}

pub(crate) fn opt_poly(o: &JsonMap<String, JsonValue>, key: &str) -> Result<Option<PolyF>> {
    match o.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => Ok(Some(PolyF::from_json(value, key)?)),
    }
}

/// `jsonToStringSet` (sorted, deduplicated).
pub(crate) fn opt_string_set(o: &JsonMap<String, JsonValue>, key: &str) -> Result<Option<Vec<String>>> {
    match o.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => {
            let mut set = value.as_array().with_context(|| format!("'{key}' must be an array"))?
                .iter().map(|s| s.as_str().map(str::to_owned).with_context(|| format!("'{key}' entries must be strings")))
                .collect::<Result<Vec<_>>>()?;
            set.sort();
            set.dedup();
            Ok(Some(set))
        }
    }
}

fn jm<T: Into<JsonValue>>(value: Option<T>) -> JsonValue { value.map_or(JsonValue::Null, Into::into) }

#[inline]
pub(crate) fn req<T: Copy>(value: Option<T>, name: &str) -> Result<T> {
    value.with_context(|| format!("MovementController parameter '{name}' is unset (missing from /default_movement.config?)"))
}

impl MovementParameters {
    /// `MovementParameters(Json)`.
    pub fn from_json(config: &JsonValue) -> Result<Self> {
        let o = match config {
            JsonValue::Null => return Ok(Self::default()),
            JsonValue::Object(o) => o,
            _ => bail!("MovementParameters must be an object"),
        };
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
            discontinuity_threshold: opt_f32(o, "discontinuityThreshold")?,
            collision_poly: opt_poly(o, "collisionPoly")?,
            sticky_collision: opt_bool(o, "stickyCollision")?,
            sticky_force: opt_f32(o, "stickyForce")?,
            air_friction: opt_f32(o, "airFriction")?,
            liquid_friction: opt_f32(o, "liquidFriction")?,
            ground_friction: opt_f32(o, "groundFriction")?,
            collision_enabled: opt_bool(o, "collisionEnabled")?,
            friction_enabled: opt_bool(o, "frictionEnabled")?,
            gravity_enabled: opt_bool(o, "gravityEnabled")?,
            ignore_platform_collision: opt_bool(o, "ignorePlatformCollision")?,
            maximum_platform_correction: opt_f32(o, "maximumPlatformCorrection")?,
            maximum_platform_correction_velocity_factor: opt_f32(o, "maximumPlatformCorrectionVelocityFactor")?,
            physics_effect_categories: opt_string_set(o, "physicsEffectCategories")?,
            rest_duration: opt_i32(o, "restDuration")?,
        })
    }

    /// `MovementParameters::merge`: `rhs` wins where set.
    pub fn merge(&self, rhs: &MovementParameters) -> MovementParameters {
        MovementParameters {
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
            discontinuity_threshold: rhs.discontinuity_threshold.or(self.discontinuity_threshold),
            collision_poly: rhs.collision_poly.clone().or_else(|| self.collision_poly.clone()),
            sticky_collision: rhs.sticky_collision.or(self.sticky_collision),
            sticky_force: rhs.sticky_force.or(self.sticky_force),
            air_friction: rhs.air_friction.or(self.air_friction),
            liquid_friction: rhs.liquid_friction.or(self.liquid_friction),
            ground_friction: rhs.ground_friction.or(self.ground_friction),
            collision_enabled: rhs.collision_enabled.or(self.collision_enabled),
            friction_enabled: rhs.friction_enabled.or(self.friction_enabled),
            gravity_enabled: rhs.gravity_enabled.or(self.gravity_enabled),
            ignore_platform_collision: rhs.ignore_platform_collision.or(self.ignore_platform_collision),
            maximum_platform_correction: rhs.maximum_platform_correction.or(self.maximum_platform_correction),
            maximum_platform_correction_velocity_factor: rhs.maximum_platform_correction_velocity_factor
                .or(self.maximum_platform_correction_velocity_factor),
            physics_effect_categories: rhs.physics_effect_categories.clone().or_else(|| self.physics_effect_categories.clone()),
            rest_duration: rhs.rest_duration.or(self.rest_duration),
        }
    }

    /// `MovementParameters::toJson` (Vanilla omits `bounceFactor`).
    pub fn to_json(&self) -> JsonValue {
        json!({
            "mass": jm(self.mass),
            "gravityMultiplier": jm(self.gravity_multiplier),
            "liquidBuoyancy": jm(self.liquid_buoyancy),
            "airBuoyancy": jm(self.air_buoyancy),
            "stopOnFirstBounce": jm(self.stop_on_first_bounce),
            "enableSurfaceSlopeCorrection": jm(self.enable_surface_slope_correction),
            "slopeSlidingFactor": jm(self.slope_sliding_factor),
            "maxMovementPerStep": jm(self.max_movement_per_step),
            "maximumCorrection": jm(self.maximum_correction),
            "speedLimit": jm(self.speed_limit),
            "discontinuityThreshold": jm(self.discontinuity_threshold),
            "collisionPoly": self.collision_poly.as_ref().map_or(JsonValue::Null, PolyF::to_json),
            "stickyCollision": jm(self.sticky_collision),
            "stickyForce": jm(self.sticky_force),
            "airFriction": jm(self.air_friction),
            "liquidFriction": jm(self.liquid_friction),
            "groundFriction": jm(self.ground_friction),
            "collisionEnabled": jm(self.collision_enabled),
            "frictionEnabled": jm(self.friction_enabled),
            "gravityEnabled": jm(self.gravity_enabled),
            "ignorePlatformCollision": jm(self.ignore_platform_collision),
            "maximumPlatformCorrection": jm(self.maximum_platform_correction),
            "maximumPlatformCorrectionVelocityFactor": jm(self.maximum_platform_correction_velocity_factor),
            "physicsEffectCategories": self.physics_effect_categories.as_ref().map_or(JsonValue::Null, |s| json!(s)),
            "restDuration": jm(self.rest_duration),
        })
    }
}

/// `MovementController::CollisionPoly`.
#[derive(Debug, Clone, Default)]
pub struct CollisionPoly {
    pub poly: PolyF,
    pub poly_bounds: RectF,
    pub sort_position: V2,
    pub collision_kind: CollisionKind,
    pub sort_distance: f32,
    pub moving_collision_id: Option<MovingCollisionId>,
}

/// Reusable per-World buffers (Vanilla keeps them per controller; sharing
/// them per World avoids allocation churn and changes nothing observable).
#[derive(Debug, Default)]
pub struct PhysicsScratch {
    pub generator: CollisionGenerator,
    pub blocks: Vec<CollisionBlock>,
    pub working: Vec<CollisionPoly>,
}

#[derive(Debug, Clone, Copy)]
struct CollisionResult {
    movement: V2,
    correction: V2,
    is_stuck: bool,
    on_ground: bool,
    ground_slope: V2,
    collision_kind: CollisionKind,
    surface_moving_collision_id: Option<MovingCollisionId>,
}

#[derive(Debug, Clone, Copy)]
struct CollisionSeparation {
    correction: V2,
    solution_found: bool,
    collision_kind: CollisionKind,
    moving_collision_id: Option<MovingCollisionId>,
}

/// Vanilla `MovementController` master state.
#[derive(Debug, Clone, PartialEq)]
pub struct MovementController {
    parameters: MovementParameters,
    collision_poly: PolyF,
    mass: f32,
    geometry: Option<WorldGeometry>,
    pub position: V2,
    pub velocity: V2,
    pub rotation: f32,
    pub colliding: bool,
    pub collision_stuck: bool,
    pub null_colliding: bool,
    pub sticking_direction: Option<f32>,
    pub on_ground: bool,
    pub zero_g: bool,
    pub liquid_percentage: f32,
    pub liquid_id: u8,
    pub applied_force_region: bool,
    /// `m_ignorePhysicsEntities` (the owning entity).
    pub ignore_physics_entity: Option<i32>,
    pub collision_correction: V2,
    pub surface_slope: V2,
    pub surface_velocity: V2,
    pub resting: bool,
    pub rest_ticks: i32,
    /// `m_surfaceMovingCollision`: the PhysicsEntity collision ridden on.
    pub surface_moving_collision: Option<MovingCollisionId>,
    /// `m_surfaceMovingCollisionPosition`.
    pub surface_moving_collision_position: V2,
    /// `m_xRelativeSurfaceMovingCollisionPosition` / `m_y...` (net state).
    pub relative_surface_moving_collision_position: V2,
}

impl MovementController {
    /// `MovementController(parameters)` = resetParameters(sensibleDefaults
    /// .merge(parameters)). `defaults` is `/default_movement.config`.
    pub fn new(defaults: &MovementParameters, parameters: &MovementParameters) -> Result<Self> {
        let mut mc = Self {
            parameters: MovementParameters::default(),
            collision_poly: PolyF::default(),
            mass: 1.0,
            geometry: None,
            position: [0.0, 0.0],
            velocity: [0.0, 0.0],
            rotation: 0.0,
            colliding: false,
            collision_stuck: false,
            null_colliding: false,
            sticking_direction: None,
            on_ground: false,
            zero_g: false,
            liquid_percentage: 0.0,
            liquid_id: 0,
            applied_force_region: false,
            ignore_physics_entity: None,
            collision_correction: [0.0, 0.0],
            surface_slope: [1.0, 0.0],
            surface_velocity: [0.0, 0.0],
            resting: false,
            rest_ticks: 0,
            surface_moving_collision: None,
            surface_moving_collision_position: [0.0, 0.0],
            relative_surface_moving_collision_position: [0.0, 0.0],
        };
        mc.reset_parameters(defaults, parameters)?;
        Ok(mc)
    }

    pub fn parameters(&self) -> &MovementParameters { &self.parameters }
    /// `applyParameters`: merge into the current parameters (persistent).
    pub fn apply_parameters(&mut self, parameters: &MovementParameters) -> Result<()> {
        let merged = self.parameters.merge(parameters);
        self.update_parameters(merged)
    }
    /// `resetParameters`.
    pub fn reset_parameters(&mut self, defaults: &MovementParameters, parameters: &MovementParameters) -> Result<()> {
        self.update_parameters(defaults.merge(parameters))
    }
    /// `updateParameters`.
    fn update_parameters(&mut self, parameters: MovementParameters) -> Result<()> {
        self.collision_poly = parameters.collision_poly.clone().context("MovementController parameter 'collisionPoly' is unset")?;
        self.mass = req(parameters.mass, "mass")?;
        self.parameters = parameters;
        Ok(())
    }

    /// `init(world)`: remember the World geometry and re-limit the position.
    pub fn init(&mut self, geometry: WorldGeometry) {
        self.geometry = Some(geometry);
        self.set_position(self.position);
    }

    pub fn mass(&self) -> f32 { self.mass }
    pub fn collision_poly(&self) -> &PolyF { &self.collision_poly }

    /// `collisionBody`.
    pub fn collision_body(&self) -> PolyF {
        let mut poly = self.collision_poly.clone();
        poly.rotate(self.rotation);
        poly.translate(self.position);
        poly
    }
    /// `localBoundBox`.
    pub fn local_bound_box(&self) -> RectF {
        let mut poly = self.collision_poly.clone();
        poly.rotate(self.rotation);
        poly.bound_box()
    }
    /// `collisionBoundBox`.
    pub fn collision_bound_box(&self) -> RectF { self.collision_body().bound_box() }

    /// `atWorldLimit`.
    pub fn at_world_limit(&self, bottom_only: bool) -> bool {
        let Some(geometry) = self.geometry else { return false };
        let height = geometry.height() as f32;
        if !self.collision_poly.is_null() {
            let b = self.collision_bound_box();
            b.y_min() <= 0.0 || (!bottom_only && b.y_max() >= height)
        } else {
            self.position[1] <= 0.0 || (!bottom_only && self.position[1] >= height)
        }
    }

    /// `setPosition`.
    pub fn set_position(&mut self, position: V2) {
        let position = match self.geometry {
            Some(g) => {
                let l = g.limit_f32(crate::game::Vec2::new(position[0], position[1]));
                [l.x, l.y]
            }
            None => position,
        };
        if position != self.position { self.resting = false; }
        self.position = position;
    }
    pub fn translate(&mut self, d: V2) { self.set_position(add(self.position, d)); }

    /// `setVelocity` (speedLimit clamp, wakes from rest).
    pub fn set_velocity(&mut self, mut vel: V2) {
        if let Some(limit) = self.parameters.speed_limit {
            if mag(vel) > limit {
                vel = mul(normalized(vel), limit);
            }
        }
        if mag(sub(self.velocity, vel)) > 0.0001 { self.resting = false; }
        self.velocity = vel;
    }
    pub fn set_x_velocity(&mut self, x: f32) { self.set_velocity([x, self.velocity[1]]); }
    pub fn set_y_velocity(&mut self, y: f32) { self.set_velocity([self.velocity[0], y]); }
    /// `addMomentum`.
    pub fn add_momentum(&mut self, momentum: V2) { self.set_velocity(add(self.velocity, div(momentum, self.mass))); }
    /// `setRotation`.
    pub fn set_rotation(&mut self, rotation: f32) { self.resting = false; self.rotation = rotation; }
    /// `rotate`.
    pub fn rotate(&mut self, rate: f32, dt: f32) {
        if rate == 0.0 { return; }
        self.resting = false;
        self.rotation = (self.rotation + rate * dt) % (2.0 * std::f32::consts::PI);
    }
    /// `accelerate`.
    pub fn accelerate(&mut self, a: V2, dt: f32) { self.set_velocity(add(self.velocity, mul(a, dt))); }
    /// `force`.
    pub fn force(&mut self, f: V2, dt: f32) { self.set_velocity(add(self.velocity, mul(div(f, self.mass), dt))); }

    /// `approachVelocity`.
    pub fn approach_velocity(&mut self, target: V2, max_control_force: f32, dt: f32) {
        let diff = sub(target, self.velocity);
        let diff_magnitude = mag(diff);
        if diff_magnitude == 0.0 { return; }
        let maximum_acceleration = max_control_force / self.mass * dt;
        let clamped = clamp_magnitude(diff_magnitude, maximum_acceleration);
        self.set_velocity(add(self.velocity, mul(diff, clamped / diff_magnitude)));
    }

    /// `approachVelocityAlongAngle`.
    pub fn approach_velocity_along_angle(&mut self, angle: f32, target: f32, max_control_force: f32, positive_only: bool, dt: f32) {
        let axis = with_angle(angle, 1.0);
        let along = dot(self.velocity, axis);
        let diff = target - along;
        if diff == 0.0 { return; }
        if positive_only && diff < 0.0 { return; }
        let maximum_acceleration = max_control_force / self.mass * dt;
        let diff_magnitude = diff.abs();
        let clamped = clamp_magnitude(diff_magnitude, maximum_acceleration);
        self.set_velocity(add(self.velocity, mul(axis, diff * (clamped / diff_magnitude))));
    }
    pub fn approach_x_velocity(&mut self, target: f32, force: f32, dt: f32) {
        self.approach_velocity_along_angle(0.0, target, force, false, dt);
    }
    pub fn approach_y_velocity(&mut self, target: f32, force: f32, dt: f32) {
        self.approach_velocity_along_angle(std::f32::consts::PI / 2.0, target, force, false, dt);
    }

    /// `gravity()` helper.
    fn gravity(&self, world: &mut dyn PhysicsWorld) -> Result<f32> {
        let p = &self.parameters;
        let buoyancy = req(p.liquid_buoyancy, "liquidBuoyancy")? * self.liquid_percentage
            + req(p.air_buoyancy, "airBuoyancy")? * (1.0 - self.liquid_percentage);
        Ok(world.gravity(self.position)? * req(p.gravity_multiplier, "gravityMultiplier")? * (1.0 - buoyancy))
    }

    /// `updateLiquidPercentage`.
    pub fn update_liquid_percentage(&mut self, world: &mut dyn PhysicsWorld) -> Result<()> {
        let bound_box = self.collision_body().bound_box();
        let (liquid, level) = if bound_box.is_empty() {
            world.liquid_level_at([self.position[0].floor() as i32, self.position[1].floor() as i32])?
        } else {
            world.liquid_level(&bound_box)?
        };
        self.liquid_percentage = level.clamp(0.0, 1.0);
        self.liquid_id = liquid;
        Ok(())
    }

    /// `updateForceRegions`: PhysicsEntity force regions of the ticking World
    /// (the entity's own are ignored, `setIgnorePhysicsEntities({entityId})`).
    pub fn update_force_regions(&mut self) {
        use super::force_regions::ForceRegion;
        self.applied_force_region = false;
        let regions = super::force_regions::world_force_regions();
        if regions.is_empty() { return; }
        let Some(geometry) = self.geometry else { return; };
        let dt = crate::game::time::WORLD_TIMESTEP;
        let pos = self.position;
        let body = self.collision_body();
        let my_bounds = self.collision_bound_box();
        let body_area = body.convex_area();
        let empty = Vec::new();
        let categories = self.parameters.physics_effect_categories.as_ref().unwrap_or(&empty).clone();
        // Shift a world-space region to the image nearest to this body
        // (WorldGeometry wrap; Vanilla splits polys at the seam).
        let wrap = |x: f32| geometry.diff_f32(x, pos[0]) + pos[0] - x;
        for entry in regions.iter() {
            if self.ignore_physics_entity == Some(entry.owner) { continue; }
            if !entry.region.filter().check(&categories) { continue; }
            let shift = wrap(entry.bound_box.center()[0]);
            let bb = entry.bound_box.translated([shift, 0.0]);
            if !my_bounds.intersects(&bb, true) { continue; }
            self.applied_force_region = true;
            let mut region = entry.region.clone();
            region.translate([shift, 0.0]);
            match region {
                ForceRegion::Directional { region, x_target, y_target, control_force, .. } => {
                    if body_area == 0.0 { continue; }
                    let effect = super::force_regions::clip(&region, &body).convex_area() / body_area;
                    if let Some(x) = x_target { self.approach_x_velocity(x, control_force * effect, dt); }
                    if let Some(y) = y_target { self.approach_y_velocity(y, control_force * effect, dt); }
                }
                ForceRegion::Radial { center, outer_radius, inner_radius, target_radial_velocity, control_force, .. } => {
                    let mut direction = [pos[0] - center[0], pos[1] - center[1]];
                    let distance = mag(direction);
                    if distance > 0.0 && distance < outer_radius {
                        let incidence = (1.0 - (distance - inner_radius) / (outer_radius - inner_radius)).min(distance / inner_radius);
                        if target_radial_velocity < 0.0 { direction = [-direction[0], -direction[1]]; }
                        self.approach_velocity_along_angle(direction[1].atan2(direction[0]), target_radial_velocity.abs(),
                            control_force * incidence, true, dt);
                    }
                }
                ForceRegion::Gradient { region, gradient, base_target_velocity, base_control_force, .. } => {
                    if body_area == 0.0 { continue; }
                    let overlap = super::force_regions::clip(&region, &body).convex_area() / body_area;
                    let g = gradient.diff();
                    let length = mag(g);
                    if length == 0.0 { continue; }
                    let norm = [g[0] / length, g[1] / length];
                    let p_diff = [pos[0] - gradient.min[0], pos[1] - gradient.min[1]];
                    let projected = p_diff[0] * norm[0] + p_diff[1] * norm[1];
                    let gradient_factor = 1.0 - (projected / length).clamp(-1.0, 1.0);
                    self.approach_velocity_along_angle(g[1].atan2(g[0]),
                        base_target_velocity * overlap * gradient_factor, base_control_force * overlap * gradient_factor, true, dt);
                }
            }
        }
    }

    /// `tickMaster`.
    pub fn tick_master(&mut self, world: &mut dyn PhysicsWorld, scratch: &mut PhysicsScratch, dt: f32) -> Result<()> {
        let geometry = world.geometry();
        self.geometry = Some(geometry);
        let p = self.parameters.clone();
        let gravity_enabled = req(p.gravity_enabled, "gravityEnabled")?;
        let gravity_multiplier = req(p.gravity_multiplier, "gravityMultiplier")?;
        self.zero_g = !gravity_enabled || gravity_multiplier == 0.0 || world.gravity(self.position)? == 0.0;

        // Ride the surface moving collision: move with it, and its velocity
        // replaces last tick's surface velocity.
        let mut surface_collision = self.surface_moving_collision.and_then(super::moving_collisions::get);
        if let Some(collision) = &surface_collision {
            let delta = [
                geometry.diff_f32(collision.position[0], self.surface_moving_collision_position[0]),
                collision.position[1] - self.surface_moving_collision_position[1],
            ];
            self.set_position(add(self.position, delta));
            let new_surface_velocity = div(delta, crate::game::time::WORLD_TIMESTEP);
            self.set_velocity(add(sub(self.velocity, self.surface_velocity), new_surface_velocity));
            self.surface_velocity = new_surface_velocity;
        } else {
            self.surface_moving_collision = None;
            self.surface_moving_collision_position = [0.0, 0.0];
            self.surface_velocity = [0.0, 0.0];
        }

        if self.resting {
            self.rest_ticks -= 1;
            if self.rest_ticks < 0 { self.resting = false; }
        }

        let mut relative_velocity = if self.resting { [0.0, 0.0] } else { self.velocity };
        let original_movement = mul(relative_velocity, dt);
        if surface_collision.is_some() {
            relative_velocity = sub(relative_velocity, self.surface_velocity);
        }

        self.collision_correction = [0.0, 0.0];
        self.surface_slope = [1.0, 0.0];
        self.surface_moving_collision = None;

        let max_movement_per_step = req(p.max_movement_per_step, "maxMovementPerStep")?;
        let mut steps: u32 = if max_movement_per_step > 0.0 {
            let s = (mag(relative_velocity) * dt / max_movement_per_step).floor();
            if s.is_finite() { (s as u32).saturating_add(1).min(MAXIMUM_STEPS) } else { MAXIMUM_STEPS }
        } else {
            1
        };
        if self.resting { steps = 0; }

        let collision_enabled = req(p.collision_enabled, "collisionEnabled")?;
        for _ in 0..steps {
            let step_dt = dt / steps as f32;
            let movement = mul(relative_velocity, step_dt);

            if !collision_enabled || self.collision_poly.is_null() {
                self.set_position(add(self.position, movement));
                self.surface_slope = [1.0, 0.0];
                self.surface_velocity = [0.0, 0.0];
                self.colliding = false;
                self.collision_stuck = false;
                self.null_colliding = false;
                self.sticking_direction = None;
                self.on_ground = false;
                continue;
            }

            let body = self.collision_body();
            let velocity_magnitude = mag(relative_velocity);
            let velocity_direction = if velocity_magnitude != 0.0 { div(relative_velocity, velocity_magnitude) } else { [0.0, 0.0] };
            let ignore_platforms = req(p.ignore_platform_collision, "ignorePlatformCollision")? || relative_velocity[1] > 0.0;
            let maximum_correction = req(p.maximum_correction, "maximumCorrection")?;
            let maximum_platform_correction = req(p.maximum_platform_correction, "maximumPlatformCorrection")?
                + req(p.maximum_platform_correction_velocity_factor, "maximumPlatformCorrectionVelocityFactor")? * velocity_magnitude;

            let body_center = body.center();
            let mut query_bounds = body.bound_box().padded(maximum_correction);
            let moved = query_bounds.translated(movement);
            query_bounds.combine(&moved);
            let categories = p.physics_effect_categories.clone().unwrap_or_default();
            query_collisions(&query_bounds, world, scratch, self.ignore_physics_entity, &categories)?;
            let result = collision_move(
                &mut scratch.working, &body, movement, ignore_platforms,
                req(p.enable_surface_slope_correction, "enableSurfaceSlopeCorrection")? && !self.zero_g,
                maximum_correction, maximum_platform_correction, body_center,
            );

            self.set_position(add(self.position, result.movement));

            if result.collision_kind == CollisionKind::Null {
                self.null_colliding = true;
                break;
            } else {
                self.null_colliding = false;
            }

            let correction = result.correction;
            let norm_correction = normalized(correction);
            self.surface_slope = result.ground_slope;
            self.surface_moving_collision = result.surface_moving_collision_id;
            self.collision_correction = add(self.collision_correction, correction);

            self.colliding = correction != [0.0, 0.0] || result.is_stuck;
            self.on_ground = !self.zero_g && result.on_ground;
            self.collision_stuck = result.is_stuck;

            if correction != [0.0, 0.0] {
                if req(p.sticky_collision, "stickyCollision")? && result.collision_kind != CollisionKind::Slippery {
                    // Cancel all velocity and push into the surface.
                    relative_velocity = mul(neg(norm_correction), req(p.sticky_force, "stickyForce")? / self.mass * step_dt);
                    self.sticking_direction = Some(angle(neg(norm_correction)));
                    break;
                } else {
                    self.sticking_direction = None;
                    let correction_magnitude = mag(correction);
                    let correction_direction = div(correction, correction_magnitude);
                    let bounce_factor = req(p.bounce_factor, "bounceFactor")?;
                    if bounce_factor != 0.0 {
                        let adjustment = mul(correction_direction, velocity_magnitude * dot(correction_direction, neg(velocity_direction)));
                        relative_velocity = add(relative_velocity, add(adjustment, mul(adjustment, bounce_factor)));
                        if req(p.stop_on_first_bounce, "stopOnFirstBounce")? {
                            break;
                        }
                    } else {
                        // Platformer-style: cancel only the velocity that caused
                        // the correction, per axis.
                        if relative_velocity[0] < 0.0 && correction[0] > 0.0 {
                            relative_velocity[0] = (relative_velocity[0] + correction[0] / dt).min(0.0);
                        } else if relative_velocity[0] > 0.0 && correction[0] < 0.0 {
                            relative_velocity[0] = (relative_velocity[0] + correction[0] / dt).max(0.0);
                        }
                        if relative_velocity[1] < 0.0 && correction[1] > 0.0 {
                            relative_velocity[1] = (relative_velocity[1] + correction[1] / dt).min(0.0);
                        } else if relative_velocity[1] > 0.0 && correction[1] < 0.0 {
                            relative_velocity[1] = (relative_velocity[1] + correction[1] / dt).max(0.0);
                        }
                    }
                }
            }
        }

        let mut new_velocity = add(relative_velocity, self.surface_velocity);

        self.update_liquid_percentage(world)?;

        // Vanilla keeps the start-of-tick surface when none was found now.
        if let Some(collision) = self.surface_moving_collision.and_then(super::moving_collisions::get) {
            surface_collision = Some(collision);
        }
        if let Some(collision) = &surface_collision {
            self.surface_moving_collision_position = collision.position;
            self.relative_surface_moving_collision_position = [
                geometry.diff_f32(self.position[0], collision.position[0]),
                self.position[1] - collision.position[1],
            ];
        } else {
            self.surface_moving_collision_position = [0.0, 0.0];
            self.surface_velocity = [0.0, 0.0];
        }

        // Passive forces after integration (control stays exact).
        if !self.zero_g && self.sticking_direction.is_none() {
            let buoyancy = req(p.liquid_buoyancy, "liquidBuoyancy")? * self.liquid_percentage
                + req(p.air_buoyancy, "airBuoyancy")? * (1.0 - self.liquid_percentage);
            let gravity = world.gravity(self.position)? * gravity_multiplier * (1.0 - buoyancy);
            let mut environment_velocity = [0.0f32, 0.0f32];
            environment_velocity[1] -= gravity * dt;
            let slope_sliding_factor = req(p.slope_sliding_factor, "slopeSlidingFactor")?;
            if self.on_ground && slope_sliding_factor != 0.0 && self.surface_slope[1] != 0.0 {
                let s = self.surface_slope;
                environment_velocity = add(environment_velocity, mul(neg(s), (s[0] * s[1]) * slope_sliding_factor));
            }
            new_velocity = add(new_velocity, environment_velocity);
        }

        // Gravity-only movement fully cancelled by collision: rest.
        if !self.resting
            && original_movement[0].abs() < 0.0001
            && original_movement[1] * self.gravity(world)? <= 0.0
            && (original_movement[1] + self.collision_correction[1]).abs() < 0.0001
        {
            self.resting = true;
            self.rest_ticks = p.rest_duration.unwrap_or(0);
        }

        if req(p.friction_enabled, "frictionEnabled")? {
            let mut ref_vel = [0.0f32, 0.0f32];
            let mut friction = self.liquid_percentage * req(p.liquid_friction, "liquidFriction")?
                + (1.0 - self.liquid_percentage) * req(p.air_friction, "airFriction")?;
            if self.on_ground {
                friction = friction.max(req(p.ground_friction, "groundFriction")?);
                ref_vel = self.surface_velocity;
            }
            // lerp(frictionFactor, newVelocity, refVel)
            let factor = (friction / self.mass * dt).clamp(0.0, 1.0);
            new_velocity = add(new_velocity, mul(sub(ref_vel, new_velocity), factor));
        }

        self.set_velocity(new_velocity);
        self.update_force_regions();
        Ok(())
    }
}

/// `clamp(magnitude, 0, maximum)`. With zero mass and zero force the maximum
/// is NaN, and Vanilla's std::min then keeps the magnitude.
fn clamp_magnitude(magnitude: f32, maximum: f32) -> f32 {
    if maximum < magnitude { maximum.max(0.0) } else { magnitude }
}

/// `WorldServer::forEachCollisionBlock` + `MovementController::queryCollisions`.
/// Blocks are generated on demand from the tile collision kinds, which is
/// what Vanilla's per-tile collision cache holds after `freshenCollision`.
pub fn query_collisions(region: &RectF, world: &mut dyn PhysicsWorld, scratch: &mut PhysicsScratch,
    ignore_physics_entity: Option<i32>, physics_categories: &[String]) -> Result<()> {
    scratch.working.clear();
    let tiles = RectI::integral(&region.padded(1.0));
    for_each_collision_block(tiles, world, scratch)?;
    let geometry = world.geometry();
    let PhysicsScratch { blocks, working, .. } = scratch;
    for block in blocks.iter() {
        if block.kind == CollisionKind::None || block.poly.is_null() { continue; }
        let base = block.poly.vertex(0);
        let near_translation = [geometry.nearest_to_f32(region.min[0], base[0]) - base[0], 0.0];
        let poly_bounds = block.poly_bounds.translated(near_translation);
        if region.intersects(&poly_bounds, true) {
            working.push(CollisionPoly {
                poly: block.poly.translated(near_translation),
                poly_bounds,
                sort_position: [block.space[0] as f32 + 0.5, block.space[1] as f32 + 0.5],
                collision_kind: block.kind,
                sort_distance: 0.0,
                moving_collision_id: None,
            });
        }
    }
    // forEachMovingCollision: PhysicsEntity collisions, sorted by their center.
    super::moving_collisions::for_each(region, ignore_physics_entity, physics_categories,
        |x| geometry.nearest_to_f32(region.min[0], x),
        |id, collision, poly, bounds| working.push(CollisionPoly {
            sort_position: poly.center(),
            poly,
            poly_bounds: bounds,
            collision_kind: collision.collision_kind,
            sort_distance: 0.0,
            moving_collision_id: Some(id),
        }));
    Ok(())
}

/// `WorldServer::forEachCollisionBlock(region)` into `scratch.blocks`.
pub fn for_each_collision_block(tiles: RectI, world: &mut dyn PhysicsWorld, scratch: &mut PhysicsScratch) -> Result<()> {
    scratch.blocks.clear();
    if tiles.is_empty() { return Ok(()); }
    let mut generated = Vec::new();
    std::mem::swap(&mut generated, &mut scratch.blocks);
    scratch.generator.get_blocks(tiles, |x, y| world.tile_collision(x, y), &mut generated)?;
    // Null tiles yield their null block; every other tile its cached blocks.
    let mut out = Vec::with_capacity(generated.len());
    for x in tiles.min[0]..tiles.max[0] {
        for y in tiles.min[1]..tiles.max[1] {
            if scratch.generator.buffered_kind(x, y) == CollisionKind::Null {
                out.push(CollisionBlock::null_block([x, y]));
            }
        }
    }
    for block in generated.drain(..) {
        if scratch.generator.buffered_kind(block.space[0], block.space[1]) != CollisionKind::Null {
            out.push(block);
        }
    }
    scratch.blocks = out;
    Ok(())
}

/// `World::polyCollision`.
pub fn poly_collision(poly: &PolyF, set: super::collision::CollisionSet, world: &mut dyn PhysicsWorld, scratch: &mut PhysicsScratch) -> Result<bool> {
    if poly.is_null() { return Ok(false); }
    let geometry = world.geometry();
    let poly_center = poly.center();
    for_each_collision_block(RectI::integral(&poly.bound_box()).padded(1), world, scratch)?;
    for block in &scratch.blocks {
        if !set.contains(block.kind) { continue; }
        let center = block.poly.center();
        let new_center = [geometry.nearest_to_f32(poly_center[0], center[0]), center[1]];
        let translated = block.poly.translated(sub(new_center, center));
        if poly.intersects(&translated) { return Ok(true); }
    }
    Ok(false)
}

/// `World::lineCollision(line, set).isValid()`.
pub fn line_collision(start: V2, end: V2, set: super::collision::CollisionSet, world: &mut dyn PhysicsWorld, scratch: &mut PhysicsScratch) -> Result<bool> {
    let geometry = world.geometry();
    let bounds = RectF::bound_box_of(start, end).padded(1.0);
    for_each_collision_block(RectI::integral(&bounds), world, scratch)?;
    let diff = sub(end, start);
    for block in &scratch.blocks {
        if block.poly.is_null() || !set.contains(block.kind) { continue; }
        let center = block.poly.center();
        let near_min = [geometry.nearest_to_f32(center[0], start[0]), start[1]];
        if block.poly.line_intersects(&LineF { min: near_min, max: add(near_min, diff) }) { return Ok(true); }
    }
    Ok(false)
}

/// `maxOrNullCollision`.
fn max_or_null(a: CollisionKind, b: CollisionKind) -> CollisionKind {
    if a == CollisionKind::Null || b == CollisionKind::Null { CollisionKind::Null } else { a.max(b) }
}

const MAXIMUM_SEPARATION_LOOPS: usize = 3;
const SLIDE_ANGLE: f32 = std::f32::consts::PI / 3.0;
const SLIDE_CORRECTION_LIMIT: f32 = 0.2;
const SEPARATION_TOLERANCE: f32 = 0.001;

/// `MovementController::collisionMove`.
#[allow(clippy::too_many_arguments)]
fn collision_move(
    polys: &mut Vec<CollisionPoly>,
    body: &PolyF,
    movement: V2,
    ignore_platforms: bool,
    enable_surface_slope_correction: bool,
    maximum_correction: f32,
    maximum_platform_correction: f32,
    sort_center: V2,
) -> CollisionResult {
    if body.is_null() {
        return CollisionResult { movement, correction: [0.0, 0.0], is_stuck: false, on_ground: false,
            ground_slope: [1.0, 0.0], collision_kind: CollisionKind::None, surface_moving_collision_id: None };
    }

    let translated_body = body.translated(movement);
    let mut check_body = translated_body.clone();
    let mut total_correction = [0.0f32, 0.0f32];
    let mut max_collided = CollisionKind::None;
    let mut surface_moving_collision_id = None;
    let mut separation = CollisionSeparation { correction: [0.0, 0.0], solution_found: false, collision_kind: CollisionKind::None, moving_collision_id: None };

    if enable_surface_slope_correction {
        // Ground sliding cheat first.
        separation = collision_separate(polys, &check_body, ignore_platforms, maximum_platform_correction, sort_center, true, SEPARATION_TOLERANCE);
        total_correction = add(total_correction, separation.correction);
        check_body.translate(separation.correction);
        max_collided = max_or_null(max_collided, separation.collision_kind);
        surface_moving_collision_id = separation.moving_collision_id;

        let upward_result = add(movement, separation.correction);
        let up_mag = mag(upward_result);
        let dir = div(upward_result, up_mag);
        let angle_horiz = angle_between_normalized([1.0, 0.0], dir).min(angle_between_normalized([-1.0, 0.0], dir));
        if separation.solution_found {
            separation.solution_found = up_mag < SLIDE_CORRECTION_LIMIT || angle_horiz < SLIDE_ANGLE;
        }
        if separation.solution_found && mag(total_correction) > maximum_correction {
            separation.solution_found = false;
        }
    }

    if !separation.solution_found {
        check_body = translated_body.clone();
        total_correction = [0.0, 0.0];
        for _ in 0..MAXIMUM_SEPARATION_LOOPS {
            separation = collision_separate(polys, &check_body, ignore_platforms, maximum_platform_correction, sort_center, false, SEPARATION_TOLERANCE);
            total_correction = add(total_correction, separation.correction);
            check_body.translate(separation.correction);
            max_collided = max_or_null(max_collided, separation.collision_kind);
            // Only the upward (surface) pass rides a moving collision.
            surface_moving_collision_id = None;
            if mag(total_correction) > maximum_correction {
                separation.solution_found = false;
                break;
            }
            if separation.solution_found { break; }
        }
    }

    if !separation.solution_found && movement != [0.0, 0.0] {
        // Retry from the original position.
        check_body = body.clone();
        total_correction = neg(movement);
        for _ in 0..MAXIMUM_SEPARATION_LOOPS {
            separation = collision_separate(polys, &check_body, true, maximum_platform_correction, sort_center, false, SEPARATION_TOLERANCE);
            total_correction = add(total_correction, separation.correction);
            check_body.translate(separation.correction);
            max_collided = max_or_null(max_collided, separation.collision_kind);
            if mag(total_correction) > maximum_correction {
                separation.solution_found = false;
                break;
            }
            if separation.solution_found { break; }
        }
    }

    if !separation.solution_found {
        return CollisionResult { movement: [0.0, 0.0], correction: neg(movement), is_stuck: true, on_ground: true,
            ground_slope: [1.0, 0.0], collision_kind: max_collided, surface_moving_collision_id: None };
    }

    let mut result = CollisionResult {
        movement: add(movement, total_correction),
        correction: total_correction,
        is_stuck: false,
        on_ground: total_correction[1] > SEPARATION_TOLERANCE,
        ground_slope: [1.0, 0.0],
        collision_kind: max_collided,
        surface_moving_collision_id,
    };

    if result.on_ground {
        // Ground slope from the most horizontally overlapped touching edge of
        // collision geometry (never from the moving body's own edges).
        let mut max_side_horizontal_overlap = 0.0f32;
        let mut touching_bounds = check_body.bound_box();
        touching_bounds.pad(SEPARATION_TOLERANCE);
        for cp in polys.iter() {
            if !cp.poly_bounds.intersects(&touching_bounds, true) { continue; }
            for i in 0..cp.poly.sides() {
                let side = cp.poly.side(i);
                let side_bounds = RectF::bound_box_of(side.min, side.max);
                let this_overlap = side_bounds.overlap(&touching_bounds).width();
                if this_overlap > max_side_horizontal_overlap {
                    for &body_vertex in &check_body.vertexes {
                        let t = side.line_projection(body_vertex).clamp(0.0, 1.0);
                        let near_point = side.eval(t);
                        if near_point[1] > cp.sort_position[1]
                            && mag_sq(sub(body_vertex, near_point)) <= SEPARATION_TOLERANCE * SEPARATION_TOLERANCE
                        {
                            max_side_horizontal_overlap = this_overlap;
                            result.ground_slope = normalized(side.diff());
                            if result.ground_slope[0] < 0.0 {
                                result.ground_slope = neg(result.ground_slope);
                            }
                        }
                    }
                }
            }
        }
    }
    result
}

/// `MovementController::collisionSeparate`.
fn collision_separate(
    polys: &mut Vec<CollisionPoly>,
    poly: &PolyF,
    ignore_platforms: bool,
    maximum_platform_correction: f32,
    sort_center: V2,
    upward: bool,
    separation_tolerance: f32,
) -> CollisionSeparation {
    let mut separation = CollisionSeparation { correction: [0.0, 0.0], solution_found: false, collision_kind: CollisionKind::None, moving_collision_id: None };
    let mut intersects = false;

    for cp in polys.iter_mut() {
        cp.sort_distance = mag_sq(sub(cp.sort_position, sort_center));
    }
    // std::sort: ties end up in MSVC's order, which the separation follows.
    crate::game::cpp_sort::sort_by(polys, |a, b| a.sort_distance < b.sort_distance);

    let mut corrected = poly.clone();
    let mut corrected_bounds = corrected.bound_box();
    for cp in polys.iter() {
        if (ignore_platforms && cp.collision_kind == CollisionKind::Platform) || !corrected_bounds.intersects(&cp.poly_bounds, false) {
            continue;
        }
        let mut r = if upward {
            corrected.directional_sat_intersection(&cp.poly, [0.0, 1.0], false)
        } else if cp.collision_kind == CollisionKind::Platform {
            corrected.directional_sat_intersection(&cp.poly, [0.0, 1.0], true)
        } else {
            corrected.sat_intersection(&cp.poly)
        };
        if cp.collision_kind == CollisionKind::Platform && r.intersects
            && (r.overlap[1] <= 0.0 || r.overlap[1] > maximum_platform_correction)
        {
            r.intersects = false;
        }
        if r.intersects {
            intersects = true;
            corrected.translate(r.overlap);
            corrected_bounds = corrected.bound_box();
            separation.correction = add(separation.correction, r.overlap);
            if cp.moving_collision_id.is_some() {
                separation.moving_collision_id = cp.moving_collision_id;
            }
            separation.collision_kind = max_or_null(separation.collision_kind, cp.collision_kind);
        }
    }

    separation.solution_found = true;
    let tolerance_squared = separation_tolerance * separation_tolerance;
    if intersects {
        for cp in polys.iter() {
            if cp.collision_kind == CollisionKind::Platform || !corrected_bounds.intersects(&cp.poly_bounds, false) {
                continue;
            }
            let r = corrected.sat_intersection(&cp.poly);
            if r.intersects && mag_sq(r.overlap) > tolerance_squared {
                separation.collision_kind = max_or_null(separation.collision_kind, cp.collision_kind);
                separation.solution_found = false;
                break;
            }
        }
    }
    separation
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Flat;
    impl PhysicsWorld for Flat {
        fn geometry(&self) -> WorldGeometry { WorldGeometry::new(100, 100) }
        fn gravity(&mut self, _: V2) -> Result<f32> { Ok(80.0) }
        fn tile_collision(&mut self, _x: i32, y: i32) -> Result<CollisionKind> {
            Ok(if y < 10 { CollisionKind::Block } else { CollisionKind::None })
        }
        fn liquid_level(&mut self, _: &RectF) -> Result<(u8, f32)> { Ok((0, 0.0)) }
        fn liquid_level_at(&mut self, _: [i32; 2]) -> Result<(u8, f32)> { Ok((0, 0.0)) }
    }

    fn defaults() -> MovementParameters {
        MovementParameters::from_json(&json!({
            "mass": 1.0, "gravityMultiplier": 1.0, "liquidBuoyancy": 0.0, "airBuoyancy": 0.0,
            "bounceFactor": 0.0, "stopOnFirstBounce": false, "enableSurfaceSlopeCorrection": true,
            "slopeSlidingFactor": 0.0, "maxMovementPerStep": 0.4, "maximumCorrection": 3.0,
            "collisionPoly": [[-0.5, -1.0], [0.5, -1.0], [0.5, 1.0], [-0.5, 1.0]],
            "stickyCollision": false, "stickyForce": 0.0, "airFriction": 0.0, "liquidFriction": 0.0,
            "groundFriction": 20.0, "collisionEnabled": true, "frictionEnabled": true, "gravityEnabled": true,
            "ignorePlatformCollision": false, "maximumPlatformCorrection": 0.25,
            "maximumPlatformCorrectionVelocityFactor": 0.03, "restDuration": 0
        })).unwrap()
    }

    #[test]
    fn falling_body_lands_on_flat_ground_and_bounce_factor_bounces() {
        let mut scratch = PhysicsScratch::default();
        let mut mc = MovementController::new(&defaults(), &MovementParameters::default()).unwrap();
        mc.init(WorldGeometry::new(100, 100));
        mc.set_position([50.0, 13.0]);
        for _ in 0..120 { mc.tick_master(&mut Flat, &mut scratch, 1.0 / 60.0).unwrap(); }
        assert!(mc.on_ground, "body must land");
        assert!((mc.position[1] - 11.0).abs() < 0.01, "feet on y=10: {:?}", mc.position);

        let bouncy = MovementParameters { bounce_factor: Some(0.9), ..Default::default() };
        mc.apply_parameters(&bouncy).unwrap();
        mc.set_velocity([0.0, -20.0]);
        mc.tick_master(&mut Flat, &mut scratch, 1.0 / 60.0).unwrap();
        mc.tick_master(&mut Flat, &mut scratch, 1.0 / 60.0).unwrap();
        assert!(mc.velocity[1] > 0.0, "bounceFactor reflects the impact: {:?}", mc.velocity);
    }

    #[test]
    fn body_rides_a_moving_collision() {
        use super::super::moving_collisions::{publish_all, PhysicsMovingCollision};
        use super::super::force_regions::CategoryFilter;
        let platform = |x: f32| PhysicsMovingCollision {
            position: [x, 20.0],
            collision: PolyF::new(vec![[-3.0, -0.5], [3.0, -0.5], [3.0, 0.5], [-3.0, 0.5]]),
            collision_kind: CollisionKind::Block,
            category_filter: CategoryFilter { whitelist: false, categories: Vec::new() },
        };
        let mut scratch = PhysicsScratch::default();
        let mut mc = MovementController::new(&defaults(), &MovementParameters::default()).unwrap();
        mc.init(WorldGeometry::new(100, 100));
        mc.set_position([50.0, 23.0]);
        let mut x = 50.0;
        publish_all([(7, vec![Some(platform(x))])].into_iter().collect());
        for _ in 0..90 { mc.tick_master(&mut Flat, &mut scratch, 1.0 / 60.0).unwrap(); }
        assert!(mc.on_ground && (mc.position[1] - 21.5).abs() < 0.01, "lands on the platform: {:?}", mc.position);
        assert_eq!(mc.surface_moving_collision, Some((7, 0)));
        // The platform slides right 0.05 per tick; the body moves with it.
        let start = mc.position[0];
        for _ in 0..60 {
            x += 0.05;
            publish_all([(7, vec![Some(platform(x))])].into_iter().collect());
            mc.tick_master(&mut Flat, &mut scratch, 1.0 / 60.0).unwrap();
        }
        assert!((mc.position[0] - start - 3.0).abs() < 0.05, "carried 3 tiles: {} -> {}", start, mc.position[0]);
        assert!((mc.relative_surface_moving_collision_position[0] - (mc.position[0] - x)).abs() < 0.01);
        publish_all(Default::default());
    }
}
