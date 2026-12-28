//! Port of `ProjectileDatabase` and the server-master half of
//! `Projectile`.
//!
//! A Projectile is a MovementController body with a damage area, a time to
//! live and data-driven actions (`actionOnCollide/Reap/Hit/Timeout`,
//! `periodicActions`). Actions that change the World are returned as
//! `ProjectileEffect`s and executed by the World owner (tile placement,
//! surface mods, liquids, explosions, monsters, items, child projectiles);
//! client-only actions (`particle`, `sound`, `light`, `spark`) are no-ops on
//! the server exactly as in Vanilla (`world()->isClient()` checks).
//!
//! Projectile Lua (`scripts`) runs in the gameplay Lua host
//! (`gameplay_lua::world_runtime::projectile`); the World owner calls it
//! between `tick_before_script` and `tick_after_script`, and delivers the
//! queued `hit` / `bounce` invocations. Physics forces / moving collisions
//! are replicated (enabled flags) but not applied (no PhysicsEntity queries).

use super::net_state::{self as net, NetState};
use super::physics::{GameTimer, MovementController, MovementParameters, PhysicsScratch, PhysicsWorld, PolyF, RectF, V2};
use super::physics::poly::{add, angle, mag, mag_sq, mul, normalized, sub, with_angle};
use crate::assets::AssetDatabase;
use crate::combat::{DamageSource, EntityDamageTeam};
use crate::combat::source::{DamageArea, Knockback};
use crate::combat::team::TeamType;
use crate::game::{Vec2, WorldGeometry};
use crate::network::protocol::DamageType;
use crate::network::protocol::data_stream::DataWriter;
use anyhow::{Context, Result, bail};
use serde_json::{Value as JsonValue, json};
use std::{collections::BTreeMap, sync::Arc};

const PI: f32 = std::f32::consts::PI;
const TILE_PIXELS: f32 = 8.0;

/// Vanilla `ProjectileConfig` (server-relevant members).
#[derive(Debug, Clone)]
pub struct ProjectileConfig {
    pub config: Arc<JsonValue>,
    pub type_name: String,
    pub bound_box: RectF,
    pub movement_settings: JsonValue,
    pub time_to_live: f32,
    pub initial_speed: f32,
    pub acceleration: f32,
    pub power: f32,
    pub damage_poly: Option<PolyF>,
    pub piercing: bool,
    pub falldown: bool,
    pub ray_check_to_source: bool,
    pub knockback: f32,
    pub knockback_directional: bool,
    pub bounces: i32,
    pub action_on_collide: Vec<JsonValue>,
    pub action_on_reap: Vec<JsonValue>,
    pub action_on_hit: Vec<JsonValue>,
    pub action_on_timeout: Vec<JsonValue>,
    pub periodic_actions: Vec<(f32, bool, JsonValue)>,
    pub frame_number: u32,
    pub animation_cycle: f32,
    pub animation_loops: bool,
    pub windup_frames: u32,
    pub intangible_windup: bool,
    pub winddown_frames: u32,
    pub intangible_winddown: bool,
    pub flippable: bool,
    pub orientation_locked: bool,
    pub damage_kind: String,
    pub damage_type: String,
    pub damage_team: JsonValue,
    pub damage_repeat_group: Option<String>,
    pub damage_repeat_timeout: Option<f32>,
    pub status_effects: Vec<JsonValue>,
    pub emitters: Vec<String>,
    pub hydrophobic: bool,
    pub only_hit_terrain: bool,
    pub master_only: bool,
    pub scripts: Vec<String>,
    pub persistent_status_effects: Vec<JsonValue>,
    pub status_effect_area: PolyF,
    /// Sorted names of `physicsForces` / `physicsCollisions` with their
    /// default `enabled` flags (NetElement order).
    pub physics_forces: Vec<(String, bool)>,
    /// Parsed `physicsForces` regions (same order; None when invalid).
    pub physics_force_regions: Vec<Option<super::physics::force_regions::ForceRegion>>,
    pub physics_collisions: Vec<(String, bool)>,
}

fn f(o: &JsonValue, key: &str, default: f32) -> f32 { o.get(key).and_then(JsonValue::as_f64).map_or(default, |v| v as f32) }
fn b(o: &JsonValue, key: &str, default: bool) -> bool { o.get(key).and_then(JsonValue::as_bool).unwrap_or(default) }
fn s(o: &JsonValue, key: &str, default: &str) -> String { o.get(key).and_then(JsonValue::as_str).unwrap_or(default).to_owned() }
fn arr(o: &JsonValue, key: &str) -> Vec<JsonValue> { o.get(key).and_then(JsonValue::as_array).cloned().unwrap_or_default() }

/// The typed `Json::getX` calls of `ProjectileDatabase::readConfig`: Vanilla
/// drops a projectile with a value of the wrong type or without an `image`,
/// and its clients do not know the name. Null counts as absent.
fn check_types(config: &JsonValue) -> Result<()> {
    let check = |keys: &[&str], kind: &str, fits: fn(&JsonValue) -> bool| -> Result<()> {
        for key in keys {
            if config.get(*key).is_some_and(|value| !value.is_null() && !fits(value)) { bail!("{key} must be {kind}"); }
        }
        Ok(())
    };
    config.get("image").and_then(JsonValue::as_str).context("image must be a string")?;
    check(&["description", "physics", "renderLayer", "persistentAudio", "damageKindImage", "damageKind", "damageType",
        "damageRepeatGroup", "clientEntityMode"], "a string", JsonValue::is_string)?;
    check(&["speed", "acceleration", "power", "animationCycle", "timeToLive", "damageRepeatTimeout", "knockback",
        "bounces", "frameNumber", "windupFrames", "winddownFrames"], "a number", JsonValue::is_number)?;
    check(&["piercing", "falldown", "animationLoops", "intangibleWindup", "intangibleWinddown", "flippable", "orientationLocked",
        "fullbright", "pointLight", "hydrophobic", "rayCheckToSource", "knockbackDirectional", "onlyHitTerrain", "masterOnly"],
        "true or false", JsonValue::is_boolean)?;
    check(&["actionOnCollide", "actionOnReap", "actionOnHit", "actionOnTimeout", "periodicActions", "statusEffects", "emitters",
        "persistentStatusEffects"], "an array", JsonValue::is_array)
}

/// `AssetPath::relativeTo` for script paths.
fn relative_to(source: &str, path: &str) -> String {
    if path.starts_with('/') { return path.to_owned(); }
    match source.rfind('/') {
        Some(i) => format!("{}/{}", &source[..i], path),
        None => path.to_owned(),
    }
}

fn named_flags(value: Option<&JsonValue>) -> Vec<(String, bool)> {
    let mut list: Vec<(String, bool)> = value.and_then(JsonValue::as_object).map(|o| {
        o.iter().map(|(k, v)| (k.clone(), b(v, "enabled", true))).collect()
    }).unwrap_or_default();
    list.sort_by(|a, b| a.0.cmp(&b.0));
    list
}

impl ProjectileConfig {
    /// `ProjectileDatabase::readConfig`.
    fn read(assets: &AssetDatabase, path: &str, physics: &JsonValue) -> Result<Self> {
        let config = assets.read_json(path)?;
        let c = config.as_ref();
        let type_name = c.get("projectileName").and_then(JsonValue::as_str).context("projectileName")?.to_owned();
        check_types(c)?;
        let bound_box = match c.get("boundBox") {
            Some(v) => {
                let a = v.as_array().context("boundBox must be an array")?;
                let n = |i: usize| a.get(i).and_then(JsonValue::as_f64).map(|v| v as f32).context("boundBox number");
                RectF::new(n(0)?, n(1)?, n(2)?, n(3)?)
            }
            None => RectF::new(-5.0, -5.0, 5.0, 5.0),
        };
        let physics_type = s(c, "physics", "default");
        let base = physics.get(&physics_type).cloned()
            .with_context(|| format!("/projectiles/physics.config has no '{physics_type}'"))?;
        let movement_settings = crate::starbound_lua::host::json_merge(base, c.get("movementSettings").cloned().unwrap_or(json!({})));
        let damage_poly = match c.get("damagePoly") {
            Some(v) => {
                let mut poly = PolyF::from_json(v, "damagePoly")?;
                for vertex in &mut poly.vertexes { *vertex = mul(*vertex, 1.0 / TILE_PIXELS); }
                Some(poly)
            }
            None => None,
        };
        let periodic_actions = arr(c, "periodicActions").into_iter()
            .map(|a| (f(&a, "time", 0.0), b(&a, "repeat", true), a)).collect();
        let animation_cycle = f(c, "animationCycle", 1.0);
        let animation_loops = b(c, "animationLoops", true);
        let time_to_live = if !animation_loops { f(c, "timeToLive", animation_cycle) } else { f(c, "timeToLive", 5.0) };
        let mut emitters: Vec<String> = arr(c, "emitters").iter().filter_map(|v| v.as_str().map(str::to_owned)).collect();
        emitters.sort();
        emitters.dedup();
        Ok(Self {
            type_name,
            bound_box,
            movement_settings,
            time_to_live,
            initial_speed: f(c, "speed", 50.0),
            acceleration: f(c, "acceleration", 0.0),
            power: f(c, "power", 1.0),
            damage_poly,
            piercing: b(c, "piercing", false),
            falldown: b(c, "falldown", false),
            ray_check_to_source: b(c, "rayCheckToSource", false),
            knockback: f(c, "knockback", 0.0),
            knockback_directional: b(c, "knockbackDirectional", false),
            bounces: c.get("bounces").and_then(JsonValue::as_i64).unwrap_or(0) as i32,
            action_on_collide: arr(c, "actionOnCollide"),
            action_on_reap: arr(c, "actionOnReap"),
            action_on_hit: arr(c, "actionOnHit"),
            action_on_timeout: arr(c, "actionOnTimeout"),
            periodic_actions,
            frame_number: c.get("frameNumber").and_then(JsonValue::as_u64).unwrap_or(1).max(1) as u32,
            animation_cycle,
            animation_loops,
            windup_frames: c.get("windupFrames").and_then(JsonValue::as_u64).unwrap_or(0) as u32,
            intangible_windup: b(c, "intangibleWindup", false),
            winddown_frames: c.get("winddownFrames").and_then(JsonValue::as_u64).unwrap_or(0) as u32,
            intangible_winddown: b(c, "intangibleWinddown", false),
            flippable: b(c, "flippable", false),
            orientation_locked: b(c, "orientationLocked", false),
            damage_kind: s(c, "damageKind", ""),
            damage_type: s(c, "damageType", "damage"),
            damage_team: c.get("damageTeam").cloned().unwrap_or(JsonValue::Null),
            damage_repeat_group: c.get("damageRepeatGroup").and_then(JsonValue::as_str).map(str::to_owned),
            damage_repeat_timeout: c.get("damageRepeatTimeout").and_then(JsonValue::as_f64).map(|v| v as f32),
            status_effects: arr(c, "statusEffects"),
            emitters,
            hydrophobic: b(c, "hydrophobic", false),
            only_hit_terrain: b(c, "onlyHitTerrain", false),
            master_only: b(c, "masterOnly", false),
            scripts: arr(c, "scripts").iter().filter_map(|v| v.as_str()).map(|p| relative_to(path, p)).collect(),
            persistent_status_effects: arr(c, "persistentStatusEffects"),
            status_effect_area: match c.get("statusEffectArea") {
                Some(v) => PolyF::from_json(v, "statusEffectArea")?,
                None => PolyF::default(),
            },
            physics_forces: named_flags(c.get("physicsForces")),
            physics_force_regions: {
                let mut list: Vec<(String, Option<super::physics::force_regions::ForceRegion>)> = c.get("physicsForces")
                    .and_then(JsonValue::as_object).map(|o| o.iter().map(|(k, v)| {
                        let region = super::physics::force_regions::ForceRegion::from_json(v)
                            .map_err(|error| tracing::warn!(projectile = %path, force = %k, %error, "invalid projectile physicsForce ignored"))
                            .ok();
                        (k.clone(), region)
                    }).collect()).unwrap_or_default();
                list.sort_by(|a, b| a.0.cmp(&b.0));
                list.into_iter().map(|(_, region)| region).collect()
            },
            physics_collisions: named_flags(c.get("physicsCollisions")),
            config,
        })
    }
}

/// Vanilla `ProjectileDatabase`.
#[derive(Debug)]
pub struct ProjectileDatabase {
    configs: BTreeMap<String, Arc<ProjectileConfig>>,
    movement_defaults: MovementParameters,
}

impl ProjectileDatabase {
    pub fn load(assets: &AssetDatabase) -> Result<Self> {
        let physics = assets.read_json("/projectiles/physics.config").context("/projectiles/physics.config")?;
        let default_movement = assets.read_json("/default_movement.config")?;
        let movement_defaults = MovementParameters::from_json(default_movement.as_ref())?;
        let mut configs = BTreeMap::new();
        for path in assets.scan_suffix(".projectile") {
            match ProjectileConfig::read(assets, &path, physics.as_ref()) {
                Ok(config) => {
                    if configs.contains_key(&config.type_name) {
                        tracing::error!(projectile = %config.type_name, %path, "duplicate projectile asset typeName");
                    } else {
                        configs.insert(config.type_name.clone(), Arc::new(config));
                    }
                }
                Err(error) => tracing::error!(%path, %error, "could not read projectile"),
            }
        }
        tracing::info!(projectiles = configs.len(), "ProjectileDatabase loaded");
        Ok(Self { configs, movement_defaults })
    }

    /// Process-wide database, built when the server starts.
    pub fn shared(assets: &AssetDatabase) -> Result<Arc<Self>> {
        static DATABASE: std::sync::OnceLock<Arc<ProjectileDatabase>> = std::sync::OnceLock::new();
        if let Some(db) = DATABASE.get() { return Ok(db.clone()); }
        let db = Arc::new(Self::load(assets)?);
        Ok(DATABASE.get_or_init(|| db).clone())
    }

    pub fn is_projectile(&self, name: &str) -> bool { self.configs.contains_key(name) }
    pub fn config(&self, name: &str) -> Option<&Arc<ProjectileConfig>> { self.configs.get(name) }

    /// `createProjectile`.
    pub fn create(&self, name: &str, parameters: &JsonValue) -> Result<Projectile> {
        let config = self.configs.get(name).with_context(|| format!("Unknown projectile with typeName {name}."))?;
        let parameters = match parameters { JsonValue::Null => json!({}), other => other.clone() };
        Projectile::new(config.clone(), parameters, &self.movement_defaults)
    }
}

/// World changes requested by projectile actions.
#[derive(Debug)]
pub enum ProjectileEffect {
    Spawn { projectile: Box<Projectile>, delay_steps: u32 },
    PlaceMaterials { materials: Vec<String>, center: [i32; 2], radius: i32, allow_entity_overlap: bool },
    SurfaceMod { previous_mod: Option<String>, new_mod: String, radius: i32, chance: f32, foreground: bool, background: bool, center: [i32; 2] },
    Liquid { liquid: String, quantity: f32, radius: i32, center: [i32; 2] },
    Explosion { foreground_radius: f32, background_radius: f32, amount: f32, damage_type: String, harvest_level: u32, position: V2, delay_steps: u32, source: Option<i32> },
    Monster { kind: String, arguments: JsonValue, level: f32, position: V2 },
    Item { name: String, count: u64, data: JsonValue, position: V2 },
}

/// World access a projectile tick needs beyond physics.
pub trait ProjectileWorld {
    fn physics(&mut self) -> &mut dyn PhysicsWorld;
    /// `world()->material(pos, Foreground) == EmptyMaterialId`.
    fn foreground_empty(&mut self, tile: [i32; 2]) -> Result<bool>;
    /// Position of a live entity (source tracking, `entity(id)` existence).
    fn entity_position(&self, entity_id: i32) -> Option<V2>;
    fn asset_json(&self, path: &str) -> Result<JsonValue>;
    fn database(&self) -> &ProjectileDatabase;
}

/// `constrainAngle` to [-pi, pi].
fn constrain_angle(a: f32) -> f32 {
    let mut a = a % (2.0 * PI);
    if a > PI { a -= 2.0 * PI; }
    if a < -PI { a += 2.0 * PI; }
    a
}

/// `getAngleSide(angle, ccRotation)`: (angle, facing right?).
fn angle_side(a: f32, cc_rotation: bool) -> (f32, bool) {
    let mut a = constrain_angle(a);
    let mut right = true;
    if a > PI / 2.0 { right = false; a = PI - a; }
    else if a < -PI / 2.0 { right = false; a = -PI - a; }
    if !right && cc_rotation { a = -a; }
    (a, right)
}

fn damage_type(name: &str) -> Result<DamageType> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "nodamage" => DamageType::NoDamage,
        "damage" => DamageType::Damage,
        "ignoresdef" => DamageType::IgnoresDef,
        "knockback" => DamageType::Knockback,
        "environment" => DamageType::Environment,
        "status" => DamageType::Status,
        other => bail!("unknown DamageType '{other}'"),
    })
}

/// `Json::query` (getParameter); nothing for a malformed path.
pub fn json_query<'a>(value: &'a JsonValue, path: &str) -> Option<&'a JsonValue> {
    crate::assets::star_json::find_star_json(value, path).ok().flatten()
}

/// The commands of `Projectile::processAction`.
pub fn is_action(command: &str) -> bool {
    ["tile", "applysurfacemod", "liquid", "projectile", "spark", "particle", "explosion", "spawnmonster", "item",
        "sound", "light", "option", "actions", "loop", "config"].iter().any(|known| known.eq_ignore_ascii_case(command))
}

/// Server-master Projectile.
#[derive(Debug, Clone)]
pub struct Projectile {
    pub config: Arc<ProjectileConfig>,
    pub parameters: JsonValue,
    pub mc: MovementController,
    pub team: EntityDamageTeam,
    explicit_damage_team: Option<JsonValue>,
    pub source_entity: i32,
    pub track_source_entity: bool,
    last_entity_position: V2,
    pub initial_speed: f32,
    pub power: f32,
    pub power_multiplier: f32,
    acceleration: f32,
    reference_velocity: Option<V2>,
    damage_kind: String,
    damage_type: DamageType,
    damage_repeat_group: Option<String>,
    damage_repeat_timeout: Option<f32>,
    ray_check_to_source: bool,
    falldown: bool,
    hydrophobic: bool,
    only_hit_terrain: bool,
    pub time_to_live: f32,
    travel_line: (V2, V2),
    bounces: i32,
    animation_timer: f32,
    animation_cycle: f32,
    was_colliding: bool,
    collision_event: u64,
    collision_event_pulled: u64,
    pub collision: bool,
    collision_tile: [i32; 2],
    last_non_colliding_tile: [i32; 2],
    periodic_actions: Vec<(GameTimer, bool, JsonValue)>,
    initialized: bool,
    pub last_wire: Option<NetState>,
    /// `m_scriptComponent.invoke("bounce")` owed for this tick.
    pub pending_bounce: bool,
    /// `m_scriptComponent.invoke("hit", entity)` owed (hitOther).
    pub pending_hits: Vec<i32>,
    /// The script failed to initialise (LuaComponent error state).
    pub script_disabled: bool,
}

impl Projectile {
    /// `Projectile(config, parameters)` + `setup()`.
    pub fn new(config: Arc<ProjectileConfig>, parameters: JsonValue, movement_defaults: &MovementParameters) -> Result<Self> {
        let p = &parameters;
        let mut movement_settings = crate::starbound_lua::host::json_merge(
            config.movement_settings.clone(), p.get("movementSettings").cloned().unwrap_or(JsonValue::Null));
        if movement_settings.get("physicsEffectCategories").is_none() {
            if let JsonValue::Object(o) = &mut movement_settings {
                o.insert("physicsEffectCategories".into(), json!(["projectile"]));
            }
        }
        let mc = MovementController::new(movement_defaults, &MovementParameters::from_json(&movement_settings)?)?;
        let explicit_damage_team = p.get("damageTeam").cloned().or_else(|| Some(config.damage_team.clone()))
            .filter(|v| !v.is_null());
        let team = match explicit_damage_team.as_ref() {
            Some(t) => EntityDamageTeam::from_json(t)?,
            None => EntityDamageTeam::default(),
        };
        Ok(Self {
            acceleration: f(p, "acceleration", config.acceleration),
            power: f(p, "power", config.power),
            power_multiplier: f(p, "powerMultiplier", 1.0),
            damage_kind: s(p, "damageKind", &config.damage_kind),
            damage_type: damage_type(&s(p, "damageType", &config.damage_type))?,
            ray_check_to_source: b(p, "rayCheckToSource", config.ray_check_to_source),
            damage_repeat_group: p.get("damageRepeatGroup").and_then(JsonValue::as_str).map(str::to_owned)
                .or_else(|| config.damage_repeat_group.clone()),
            damage_repeat_timeout: p.get("damageRepeatTimeout").and_then(JsonValue::as_f64).map(|v| v as f32)
                .or(config.damage_repeat_timeout),
            falldown: b(p, "falldown", config.falldown),
            hydrophobic: b(p, "hydrophobic", config.hydrophobic),
            only_hit_terrain: b(p, "onlyHitTerrain", config.only_hit_terrain),
            initial_speed: f(p, "speed", config.initial_speed),
            bounces: p.get("bounces").and_then(JsonValue::as_i64).map_or(config.bounces, |v| v as i32),
            animation_cycle: f(p, "animationCycle", config.animation_cycle),
            time_to_live: f(p, "timeToLive", config.time_to_live),
            mc,
            team,
            explicit_damage_team,
            source_entity: 0,
            track_source_entity: false,
            last_entity_position: [0.0, 0.0],
            reference_velocity: None,
            travel_line: ([0.0, 0.0], [0.0, 0.0]),
            animation_timer: 0.0,
            was_colliding: false,
            collision_event: 0,
            collision_event_pulled: 0,
            collision: false,
            collision_tile: [0, 0],
            last_non_colliding_tile: [0, 0],
            periodic_actions: Vec::new(),
            initialized: false,
            last_wire: None,
            pending_bounce: false,
            pending_hits: Vec::new(),
            script_disabled: false,
            config,
            parameters,
        })
    }

    pub fn position(&self) -> V2 { self.mc.position }

    /// Vanilla Projectile::update slave branch. Network state supplies all
    /// motion; no Lua, master physics or reap/spawn actions execute here.
    pub(crate) fn init_client_mirror(&mut self, geometry: WorldGeometry) {self.mc.init(geometry);}
    pub(crate) fn reset_client_travel_line(&mut self) {self.travel_line=(self.mc.position,self.mc.position);}
    pub(crate) fn tick_client_mirror(&mut self, dt:f32) {
        self.travel_line.0=self.travel_line.1;
        self.travel_line.1=self.mc.position;
        self.time_to_live-=dt;
        self.animation_timer+=dt;
    }
    pub fn type_name(&self) -> &str { &self.config.type_name }
    pub fn has_scripts(&self) -> bool { !self.config.scripts.is_empty() }
    /// Scripted and the script component is usable.
    pub fn scripted(&self) -> bool { self.has_scripts() && !self.script_disabled }
    /// `scriptDelta` (parameters, then config, default 1).
    pub fn script_update_delta(&self) -> u32 {
        self.parameters.get("scriptDelta").and_then(JsonValue::as_u64)
            .or_else(|| self.config.config.get("scriptDelta").and_then(JsonValue::as_u64))
            .unwrap_or(1) as u32
    }
    /// `m_parameters.query(name, m_config->config.query(name, def))`.
    pub fn get_parameter(&self, name: &str, default: JsonValue) -> JsonValue {
        json_query(&self.parameters, name).or_else(|| json_query(self.config.config.as_ref(), name))
            .cloned().unwrap_or(default)
    }
    pub fn reference_velocity(&self) -> Option<V2> { self.reference_velocity }
    pub fn master_only(&self) -> bool { self.config.master_only }
    pub fn bound_box(&self) -> [f32; 4] { self.config.bound_box.to_array() }

    /// `setInitialPosition`.
    pub fn set_initial_position(&mut self, p: V2) { self.mc.set_position(p); }
    /// `setInitialDirection`.
    pub fn set_initial_direction(&mut self, direction: V2) {
        let rv = self.reference_velocity.unwrap_or([0.0, 0.0]);
        self.mc.set_velocity(add(mul(normalized(direction), self.initial_speed), rv));
        self.mc.set_rotation(angle(direction));
    }
    /// `setInitialVelocity`.
    pub fn set_initial_velocity(&mut self, velocity: V2) {
        let rv = self.reference_velocity.unwrap_or([0.0, 0.0]);
        self.mc.set_velocity(add(velocity, rv));
        self.mc.set_rotation(angle(velocity));
    }
    /// `setReferenceVelocity`.
    pub fn set_reference_velocity(&mut self, velocity: Option<V2>) {
        let old = self.reference_velocity.unwrap_or([0.0, 0.0]);
        self.mc.set_velocity(sub(self.mc.velocity, old));
        self.reference_velocity = velocity;
        self.mc.set_velocity(add(self.mc.velocity, velocity.unwrap_or([0.0, 0.0])));
    }
    pub fn set_power_multiplier(&mut self, m: f32) { self.power_multiplier = m; }
    pub fn set_team(&mut self, team: EntityDamageTeam) { self.team = team; }
    /// `setSourceEntity` before the projectile is in the World.
    pub fn set_source_entity(&mut self, source: i32, track: bool) {
        self.source_entity = source;
        self.track_source_entity = track;
    }

    /// `Projectile::init` (master): time to live, periodic actions, source
    /// resolution (team inherited when no damage team is set), travel line.
    pub fn init(&mut self, geometry: WorldGeometry, source: Option<(V2, EntityDamageTeam)>) {
        self.mc.init(geometry);
        self.time_to_live = f(&self.parameters, "timeToLive", self.config.time_to_live);
        self.periodic_actions.clear();
        let list = match self.parameters.get("periodicActions").and_then(JsonValue::as_array) {
            Some(list) => list.iter().map(|c| (f(c, "time", 0.0), b(c, "repeat", true), c.clone())).collect::<Vec<_>>(),
            None => self.config.periodic_actions.clone(),
        };
        for (time, repeat, action) in list { self.periodic_actions.push((GameTimer::new(time), repeat, action)); }
        match source {
            Some((position, team)) if self.source_entity != 0 => {
                self.last_entity_position = position;
                if self.explicit_damage_team.is_none() { self.team = team; }
            }
            _ => {
                self.source_entity = 0;
                self.track_source_entity = false;
            }
        }
        self.travel_line = (self.mc.position, self.mc.position);
        if let Some(rv) = self.parameters.get("referenceVelocity").and_then(|v| super::physics::poly::v2_from_json(v, "referenceVelocity").ok()) {
            self.set_reference_velocity(Some(rv));
        }
        self.initialized = true;
    }

    fn time_per_frame(&self) -> f32 { self.animation_cycle / self.config.frame_number as f32 }

    /// `Projectile::damageSources` (relative to the projectile position).
    pub fn damage_sources(&self, geometry: WorldGeometry) -> Result<Vec<DamageSource>> {
        if self.only_hit_terrain { return Ok(Vec::new()); }
        let tpf = self.time_per_frame();
        let c = &self.config;
        if (c.intangible_windup && self.animation_timer < tpf * c.windup_frames as f32)
            || (c.intangible_winddown && self.time_to_live < tpf * c.winddown_frames as f32)
        {
            return Ok(Vec::new());
        }
        let mut status_effects = Vec::new();
        for effect in c.status_effects.iter().chain(self.parameters.get("statusEffects").and_then(JsonValue::as_array).into_iter().flatten()) {
            status_effects.push(crate::combat::source::ephemeral_effect_from_json(effect)?);
        }
        let magnitude = f(&self.parameters, "knockback", c.knockback);
        let knockback = if b(&self.parameters, "knockbackDirectional", c.knockback_directional) {
            let v = with_angle(self.mc.rotation, magnitude);
            Knockback::Directional(Vec2::new(v[0], v[1]))
        } else {
            Knockback::Scalar(magnitude)
        };
        let make = |area: DamageArea| DamageSource {
            damage_type: self.damage_type,
            damage_area: area,
            damage: self.power * self.power_multiplier,
            track_source_entity: true,
            source_entity_id: self.source_entity,
            team: self.team,
            damage_repeat_group: self.damage_repeat_group.clone(),
            damage_repeat_timeout: self.damage_repeat_timeout,
            damage_source_kind: self.damage_kind.clone(),
            status_effects: status_effects.clone(),
            knockback,
            ray_check: self.ray_check_to_source,
        };
        let mut result = Vec::new();
        let delta = [geometry.diff_f32(self.travel_line.0[0], self.travel_line.1[0]), self.travel_line.0[1] - self.travel_line.1[1]];
        const MINIMUM_DAMAGE_LINE_DELTA: f32 = 0.1;
        let use_line = mag_sq(delta) >= MINIMUM_DAMAGE_LINE_DELTA * MINIMUM_DAMAGE_LINE_DELTA;
        let to_poly = |p: &PolyF| crate::combat::geometry::Poly::new(p.vertexes.iter().map(|v| Vec2::new(v[0], v[1])).collect());
        if use_line {
            result.push(make(DamageArea::Line(crate::combat::geometry::Line2::new(Vec2::new(delta[0], delta[1]), Vec2::new(0.0, 0.0)))));
        }
        if let Some(poly) = c.damage_poly.as_ref() {
            let mut poly = poly.clone();
            if c.flippable {
                let (a, right) = angle_side(self.mc.rotation, true);
                if !right { for v in &mut poly.vertexes { v[0] = -v[0]; } }
                poly.rotate(a);
            } else {
                poly.rotate(self.mc.rotation);
            }
            result.push(make(DamageArea::Poly(to_poly(&poly))));
        } else if !use_line {
            let h = MINIMUM_DAMAGE_LINE_DELTA / 2.0;
            result.push(make(DamageArea::Poly(to_poly(&PolyF::from_rect(&RectF::new(-h, -h, h, h))))));
        }
        Ok(result)
    }

    /// `Projectile::hitOther` (`victim`: team type and hit poly when the
    /// victim still exists).
    pub fn hit_other(&mut self, target: i32, victim: Option<(TeamType, Option<PolyF>)>, geometry: WorldGeometry) {
        if self.has_scripts() { self.pending_hits.push(target); }
        if b(&self.parameters, "piercing", self.config.piercing) { return; }
        let stops = match &victim {
            None => true,
            Some((team, _)) => *team != TeamType::Passive && *team != TeamType::Environment,
        };
        if !stops { return; }
        if let Some((_, Some(hit_poly))) = victim {
            let check = mul(normalized(self.mc.velocity), 5.0);
            let center = hit_poly.center();
            let start = sub(self.mc.position, check);
            let near_min = [geometry.nearest_to_f32(center[0], start[0]), start[1]];
            let line = super::physics::poly::LineF { min: near_min, max: add(near_min, mul(check, 2.0)) };
            if let Some(point) = line_intersection_point(&hit_poly, &line) { self.mc.set_position(point); }
        }
        self.mc.set_velocity([0.0, 0.0]);
        self.collision = true;
        self.time_to_live = 0.0;
    }

    /// `Projectile::shouldDestroy` (no script).
    pub fn should_destroy(&self) -> bool { self.time_to_live <= 0.0 }

    /// `Projectile::update` (master) without a script.
    pub fn tick(&mut self, world: &mut dyn ProjectileWorld, scratch: &mut PhysicsScratch, dt: f32) -> Result<Vec<ProjectileEffect>> {
        self.tick_before_script(dt);
        self.tick_after_script(world, scratch, dt)
    }

    /// `Projectile::update` up to `m_scriptComponent.update`.
    pub fn tick_before_script(&mut self, dt: f32) {
        self.time_to_live = (self.time_to_live - dt).max(0.0);
        if let Some(rv) = self.reference_velocity { self.mc.set_velocity(sub(self.mc.velocity, rv)); }
    }

    /// `Projectile::update` after `m_scriptComponent.update`.
    pub fn tick_after_script(&mut self, world: &mut dyn ProjectileWorld, scratch: &mut PhysicsScratch, dt: f32) -> Result<Vec<ProjectileEffect>> {
        let mut effects = Vec::new();
        let accel = mul(normalized(self.mc.velocity), self.acceleration);
        self.mc.accelerate(accel, dt);
        if let Some(rv) = self.reference_velocity { self.mc.set_velocity(add(self.mc.velocity, rv)); }
        self.mc.tick_master(world.physics(), scratch, dt)?;
        self.travel_line = (self.travel_line.1, self.mc.position);
        self.tick_shared(world, dt, &mut effects)?;
        if self.track_source_entity {
            match world.entity_position(self.source_entity) {
                Some(p) => {
                    let geometry = world.physics().geometry();
                    let delta = [geometry.diff_f32(p[0], self.last_entity_position[0]), p[1] - self.last_entity_position[1]];
                    self.mc.translate(delta);
                    self.last_entity_position = p;
                }
                None => self.track_source_entity = false,
            }
        }
        if self.mc.at_world_limit(false) { self.time_to_live = 0.0; }
        if (self.mc.colliding || self.mc.sticking_direction.is_some()) && !self.mc.null_colliding {
            if !self.was_colliding { self.collision_event += 1; }
            self.was_colliding = true;
        } else {
            self.was_colliding = false;
        }
        if self.mc.colliding {
            if self.mc.null_colliding {
                self.time_to_live = 0.0;
            } else if self.bounces != 0 {
                if self.has_scripts() { self.pending_bounce = true; }
                if self.bounces > 0 { self.bounces -= 1; }
            } else if self.falldown && !(self.mc.on_ground || self.mc.collision_stuck || self.mc.sticking_direction.is_some()) {
                // Wait until it actually hits the ground.
            } else if self.mc.sticking_direction.is_none() {
                self.collision = true;
                self.time_to_live = 0.0;
                let direction = normalized(sub(self.travel_line.1, self.travel_line.0));
                let p = self.mc.position;
                self.collision_tile = floor2(add(p, mul(direction, 0.9)));
                self.last_non_colliding_tile = floor2(p);
                let mut i = 0.0f32;
                while i < 1.51 {
                    let pos = floor2(add(p, mul(direction, -i)));
                    if world.foreground_empty(pos)? {
                        self.last_non_colliding_tile = pos;
                        break;
                    }
                    i += 0.5;
                }
            }
        }
        if !self.collision && self.hydrophobic {
            let t = floor2(self.position());
            let (_, level) = world.physics().liquid_level_at(t)?;
            if level > 0.5 {
                self.collision = true;
                self.time_to_live = 0.0;
                self.collision_tile = t;
                self.last_non_colliding_tile = t;
            }
        }
        Ok(effects)
    }

    /// `Projectile::tickShared` (master side).
    fn tick_shared(&mut self, world: &mut dyn ProjectileWorld, dt: f32, effects: &mut Vec<ProjectileEffect>) -> Result<()> {
        if !self.config.orientation_locked && self.mc.sticking_direction.is_none() {
            let apparent = sub(self.mc.velocity, self.reference_velocity.unwrap_or([0.0, 0.0]));
            if apparent != [0.0, 0.0] { self.mc.set_rotation(angle(apparent)); }
        }
        self.animation_timer += dt;
        if self.collision_event != self.collision_event_pulled {
            self.collision_event_pulled = self.collision_event;
            for action in self.actions("actionOnCollide") { self.process_action(&action, world, effects, 0)?; }
        }
        let mut index = 0;
        while index < self.periodic_actions.len() {
            let (timer, repeat, action) = &mut self.periodic_actions[index];
            let fire = if *repeat {
                let fired = timer.tick(dt);
                if fired { timer.timer = timer.time; }
                fired
            } else {
                timer.tick(dt)
            };
            let action = action.clone();
            let remove = fire && !*repeat;
            if remove { self.periodic_actions.remove(index); } else { index += 1; }
            if fire { self.process_action(&action, world, effects, 0)?; }
        }
        Ok(())
    }

    fn actions(&self, key: &str) -> Vec<JsonValue> {
        if let Some(list) = self.parameters.get(key).and_then(JsonValue::as_array) { return list.clone(); }
        match key {
            "actionOnCollide" => self.config.action_on_collide.clone(),
            "actionOnReap" => self.config.action_on_reap.clone(),
            "actionOnHit" => self.config.action_on_hit.clone(),
            _ => self.config.action_on_timeout.clone(),
        }
    }

    /// `Projectile::destroy` (master).
    pub fn destroy(&mut self, world: &mut dyn ProjectileWorld) -> Result<Vec<ProjectileEffect>> {
        let mut effects = Vec::new();
        for action in self.actions("actionOnReap") { self.process_action(&action, world, &mut effects, 0)?; }
        let key = if self.collision { "actionOnHit" } else { "actionOnTimeout" };
        for action in self.actions(key) { self.process_action(&action, world, &mut effects, 0)?; }
        Ok(effects)
    }

    /// `projectile.processAction` from the script.
    pub fn script_action(&mut self, action: &JsonValue, world: &mut dyn ProjectileWorld) -> Result<Vec<ProjectileEffect>> {
        let mut effects = Vec::new();
        self.process_action(action, world, &mut effects, 0)?;
        Ok(effects)
    }

    /// `Projectile::processAction` (master; client-only actions are no-ops).
    fn process_action(&mut self, action: &JsonValue, world: &mut dyn ProjectileWorld, effects: &mut Vec<ProjectileEffect>, depth: u32) -> Result<()> {
        if depth > 64 { bail!("projectile action recursion too deep"); }
        let (command, p) = match action {
            JsonValue::Object(_) => (s(action, "action", "").to_ascii_lowercase(), action.clone()),
            JsonValue::String(name) => (name.to_ascii_lowercase(), JsonValue::Null),
            _ => bail!("projectile action must be a string or object"),
        };
        let delay = p.get("delaySteps").and_then(JsonValue::as_u64).unwrap_or(0) as u32;
        let random = || crate::worldgen::random::process_f64() as f32;
        match command.as_str() {
            "tile" => {
                let mut materials = Vec::new();
                for set in arr(&p, "materials") {
                    let quantity = set.get("quantity").and_then(JsonValue::as_u64).unwrap_or(1);
                    let kind = s(&set, "kind", "");
                    for _ in 0..quantity { materials.push(kind.clone()); }
                }
                effects.push(ProjectileEffect::PlaceMaterials {
                    materials,
                    center: self.last_non_colliding_tile,
                    radius: p.get("radius").and_then(JsonValue::as_i64).unwrap_or(2) as i32,
                    allow_entity_overlap: b(&p, "allowEntityOverlap", true),
                });
            }
            "applysurfacemod" => effects.push(ProjectileEffect::SurfaceMod {
                previous_mod: p.get("previousMod").and_then(JsonValue::as_str).map(str::to_owned),
                new_mod: s(&p, "newMod", ""),
                radius: p.get("radius").and_then(JsonValue::as_i64).unwrap_or(0) as i32,
                chance: f(&p, "chance", 1.0),
                foreground: b(&p, "foreground", true),
                background: b(&p, "background", false),
                center: self.collision_tile,
            }),
            "liquid" => effects.push(ProjectileEffect::Liquid {
                liquid: s(&p, "liquid", ""),
                quantity: f(&p, "quantity", 1.0),
                radius: p.get("radius").and_then(JsonValue::as_i64).unwrap_or(5) as i32,
                center: self.last_non_colliding_tile,
            }),
            "projectile" => {
                let kind = s(&p, "type", "");
                let mut params = p.get("config").cloned().unwrap_or(json!({}));
                if params.is_null() { params = json!({}); }
                let o = params.as_object_mut().context("projectile action config must be an object")?;
                if !o.contains_key("damageTeam") {
                    if let Some(team) = self.explicit_damage_team.clone() { o.insert("damageTeam".into(), team); }
                }
                if let Some(factor) = p.get("inheritDamageFactor").and_then(JsonValue::as_f64) {
                    if !o.contains_key("power") { o.insert("power".into(), json!(self.power * factor as f32)); }
                }
                if let Some(factor) = p.get("inheritSpeedFactor").and_then(JsonValue::as_f64) {
                    let speed = mag(sub(self.mc.velocity, self.reference_velocity.unwrap_or([0.0, 0.0])));
                    o.insert("speed".into(), json!(speed * factor as f32));
                }
                let mut child = world.database().create(&kind, &params)?;
                let offset = if let Some(o) = p.get("offset") {
                    super::physics::poly::v2_from_json(o, "offset")?
                } else if let Some(range) = p.get("offsetRange").and_then(JsonValue::as_array) {
                    let n = |i: usize| range.get(i).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
                    [n(0) + random() * (n(2) - n(0)), n(1) + random() * (n(3) - n(1))]
                } else {
                    [0.0, 0.0]
                };
                if self.reference_velocity.is_some() { child.set_reference_velocity(self.reference_velocity); }
                child.set_initial_position(add(self.position(), offset));
                if let Some(direction) = p.get("direction") {
                    child.set_initial_direction(super::physics::poly::v2_from_json(direction, "direction")?);
                } else {
                    let mut a = self.mc.rotation;
                    let mut adjust = 0.0f32;
                    if let Some(v) = p.get("angle").and_then(JsonValue::as_f64) { a = v as f32 * PI / 180.0; }
                    if let Some(v) = p.get("fuzzAngle").and_then(JsonValue::as_f64) { adjust += (random() * 2.0 - 1.0) * v as f32 * PI / 180.0; }
                    if let Some(v) = p.get("angleAdjust").and_then(JsonValue::as_f64) { adjust += v as f32 * PI / 180.0; }
                    let facing_left = with_angle(self.mc.rotation, 1.0)[0] < 0.0;
                    if b(&p, "autoFlipAdjust", false) && facing_left { adjust = -adjust; }
                    if b(&p, "autoFlipAngle", false) && facing_left { a = -a; }
                    a += adjust;
                    child.set_initial_direction(with_angle(a, 1.0));
                }
                child.set_source_entity(self.source_entity, false);
                child.set_power_multiplier(self.power_multiplier);
                if child.explicit_damage_team.is_none() && world.entity_position(self.source_entity).is_none() {
                    child.set_team(self.team);
                }
                effects.push(ProjectileEffect::Spawn { projectile: Box::new(child), delay_steps: delay });
            }
            "explosion" => effects.push(ProjectileEffect::Explosion {
                foreground_radius: f(&p, "foregroundRadius", 0.0),
                background_radius: f(&p, "backgroundRadius", 0.0),
                amount: f(&p, "explosiveDamageAmount", 0.0),
                damage_type: s(&p, "tileDamageType", "explosive"),
                harvest_level: p.get("harvestLevel").and_then(JsonValue::as_u64).unwrap_or(0) as u32,
                position: self.position(),
                delay_steps: delay,
                source: (self.source_entity != 0).then_some(self.source_entity),
            }),
            "spawnmonster" => {
                let mut position = self.position();
                if let Some(o) = p.get("offset") { position = add(position, super::physics::poly::v2_from_json(o, "offset")?); }
                effects.push(ProjectileEffect::Monster {
                    kind: s(&p, "type", ""),
                    arguments: p.get("arguments").cloned().unwrap_or(json!({})),
                    level: p.get("level").and_then(JsonValue::as_f64).map(|v| v as f32)
                        .unwrap_or_else(|| f(&self.parameters, "level", 0.0)),
                    position,
                });
            }
            "item" => effects.push(ProjectileEffect::Item {
                name: s(&p, "name", ""),
                count: p.get("count").and_then(JsonValue::as_u64).unwrap_or(1),
                data: p.get("data").cloned().unwrap_or(json!({})),
                position: self.position(),
            }),
            // Client-side renderables.
            "spark" | "particle" | "sound" | "light" => {}
            "option" => {
                let options = arr(&p, "options");
                if !options.is_empty() {
                    let i = ((random() * options.len() as f32) as usize).min(options.len() - 1);
                    self.process_action(&options[i], world, effects, depth + 1)?;
                }
            }
            "actions" => for a in arr(&p, "list") { self.process_action(&a, world, effects, depth + 1)?; },
            "loop" => {
                let count = p.get("count").and_then(JsonValue::as_i64).unwrap_or(0);
                let body = arr(&p, "body");
                for _ in 0..count.max(0) { for a in &body { self.process_action(a, world, effects, depth + 1)?; } }
            }
            "config" => {
                let file = s(&p, "file", "");
                let action = world.asset_json(&file)?;
                self.process_action(&action, world, effects, depth + 1)?;
            }
            other => bail!("Unknown projectile reap command {other}"),
        }
        Ok(())
    }

    /// `Projectile::netStore`.
    pub fn net_store(&self) -> Result<Vec<u8>> {
        let mut w = DataWriter::new();
        w.write_string(&self.config.type_name);
        w.write_json(&self.parameters)?;
        w.write_vlq_i64(i64::from(self.source_entity));
        w.write_bool(self.track_source_entity);
        w.write_f32(self.initial_speed);
        w.write_f32(self.power_multiplier);
        self.team.write(&mut w);
        Ok(w.into_inner())
    }

    /// NetElementTopGroup: physics force / collision enabled flags, collision
    /// event, MovementController, EffectEmitter.
    /// `Projectile::forceRegions`: enabled regions translated to the position.
    pub fn force_regions(&self) -> impl Iterator<Item = super::physics::force_regions::ForceRegion> + '_ {
        let p = self.position();
        self.config.physics_forces.iter().zip(&self.config.physics_force_regions)
            .filter(|((_, enabled), _)| *enabled)
            .filter_map(move |(_, region)| region.clone().map(|mut r| { r.translate(p); r }))
    }

    pub fn net_state(&self) -> Result<NetState> {
        let fixed = |v: f32, q: f32| -> Result<NetState> {
            let mut w = DataWriter::new();
            super::actor_wire::write_fixed(&mut w, v, q)?;
            Ok(NetState::scalar(w.into_inner()))
        };
        let mut fields = Vec::new();
        for (_, enabled) in self.config.physics_forces.iter().chain(self.config.physics_collisions.iter()) {
            fields.push(net::boolean(*enabled));
        }
        fields.push(net::uint(self.collision_event));
        let mc = &self.mc;
        let sticking = match mc.sticking_direction {
            Some(d) => NetState::scalar(net::bytes(|w| { w.write_bool(true); w.write_f32(d); })),
            None => net::boolean(false),
        };
        fields.push(NetState::Group(vec![
            NetState::scalar(net::bytes(|w| {
                let poly = mc.collision_poly();
                w.write_vlq_u64(poly.vertexes.len() as u64);
                for v in &poly.vertexes { w.write_f32(v[0]); w.write_f32(v[1]); }
            })),
            net::float(mc.mass()),
            fixed(mc.position[0], 0.0125)?,
            fixed(mc.position[1], 0.0125)?,
            fixed(mc.velocity[0], 0.00625)?,
            fixed(mc.velocity[1], 0.00625)?,
            fixed(mc.rotation, 0.01)?,
            net::boolean(mc.colliding),
            net::boolean(mc.collision_stuck),
            net::boolean(mc.null_colliding),
            sticking,
            net::boolean(mc.on_ground),
            net::boolean(mc.zero_g),
            net::boolean(false),
            fixed(0.0, 0.0125)?,
            fixed(0.0, 0.0125)?,
        ]));
        // EffectEmitter m_activeSources: Set<pair<String, String>>.
        let emitters = &self.config.emitters;
        fields.push(NetState::Group(vec![NetState::scalar(net::bytes(|w| {
            w.write_vlq_u64(emitters.len() as u64);
            for e in emitters { w.write_string("normal"); w.write_string(e); }
        }))]));
        Ok(NetState::Group(fields))
    }

    /// `statusEffects` / `statusEffectArea` (StatusEffectEntity).
    pub fn persistent_status_effects(&self) -> &[JsonValue] { &self.config.persistent_status_effects }
}

fn floor2(p: V2) -> [i32; 2] { [p[0].floor() as i32, p[1].floor() as i32] }

/// `Polygon::lineIntersection(line)->point`.
fn line_intersection_point(poly: &PolyF, line: &super::physics::poly::LineF) -> Option<V2> {
    if poly.contains(line.min) { return Some(line.min); }
    let cross = |u: V2, v: V2| u[0] * v[1] - u[1] * v[0];
    let (a, ab) = (line.min, line.diff());
    let mut best: Option<(f32, V2)> = None;
    for i in 0..poly.sides() {
        let side = poly.side(i);
        if !line.intersects(&side) { continue; }
        let cd = side.diff();
        let denom = cross(ab, cd);
        if denom == 0.0 { continue; }
        let ta = cross(sub(side.min, a), cd) / denom;
        if best.is_none_or(|(t, _)| ta < t) { best = Some((ta, add(a, mul(ab, ta)))); }
    }
    best.map(|(_, p)| p)
}

/// Weather projectile spawn config (`WeatherType::ProjectileConfig`).
#[derive(Debug, Clone)]
pub struct WeatherProjectileConfig {
    pub projectile: String,
    pub parameters: JsonValue,
    pub velocity: V2,
    pub rate_per_x: f32,
    pub spawn_above_region: i32,
    pub spawn_horizontal_pad: i32,
    pub wind_affect_amount: f32,
}

impl WeatherProjectileConfig {
    pub fn list_from_weather(weather: &JsonValue) -> Result<Vec<Self>> {
        arr(weather, "projectiles").iter().map(|v| -> Result<Self> { Ok(Self {
            projectile: s(v, "projectile", ""),
            parameters: v.get("parameters").cloned().unwrap_or(json!({})),
            velocity: super::physics::poly::v2_from_json(v.get("velocity").context("weather projectile velocity")?, "velocity")?,
            rate_per_x: f(v, "ratePerX", 0.0),
            spawn_above_region: v.get("spawnAboveRegion").and_then(JsonValue::as_i64).unwrap_or(0) as i32,
            spawn_horizontal_pad: v.get("spawnHorizontalPad").and_then(JsonValue::as_i64).unwrap_or(0) as i32,
            wind_affect_amount: f(v, "windAffectAmount", 0.0),
        }) }).collect()
    }
}

/// `ServerWeather::spawnWeatherProjectiles` spawn positions for one config:
/// regions are the client windows (tile rects), returns positions to spawn.
pub fn weather_spawn_positions(
    config: &WeatherProjectileConfig,
    client_regions: &[[i32; 4]],
    geometry: WorldGeometry,
    underground_level: f32,
    intensity: f32,
    dt: f32,
    mut effects_active: impl FnMut([i32; 2]) -> Result<bool>,
) -> Result<Vec<V2>> {
    let width = geometry.width() as i32;
    // Gather the tops of client regions, padded, split at the wrap.
    let mut base: Vec<([i32; 2], i32)> = Vec::new();
    for r in client_regions {
        let (x0, x1) = (r[0] - config.spawn_horizontal_pad, r[2] + config.spawn_horizontal_pad);
        let height = r[3];
        for region in split_x_region(x0, x1, width) { base.push((region, height)); }
    }
    let split_points: Vec<i32> = base.iter().flat_map(|(r, _)| [r[0], r[1]]).collect();
    let mut split: Vec<([i32; 2], i32)> = Vec::new();
    for (region, height) in &base {
        let mut regions = vec![*region];
        for &point in &split_points {
            let previous = std::mem::take(&mut regions);
            for r in previous {
                if point > r[0] && point < r[1] { regions.push([r[0], point]); regions.push([point, r[1]]); } else { regions.push(r); }
            }
        }
        for r in regions { split.push((r, *height)); }
    }
    split.sort_by(|a, b| (a.0[0], a.1).cmp(&(b.0[0], b.1)));
    let mut i = 0;
    while i + 1 < split.len() {
        if split[i].0[0] == split[i + 1].0[0] { split.remove(i); } else { i += 1; }
    }
    let mut positions = Vec::new();
    let random = || crate::worldgen::random::process_f64() as f32;
    for (region, height) in split {
        let rect = RectF::new(region[0] as f32, height as f32, region[1] as f32, (height + config.spawn_above_region) as f32);
        let mut count = config.rate_per_x * rect.width() * dt * intensity;
        count = if random() > count.fract() { count.floor() } else { count.ceil() };
        for _ in 0..(count.max(0.0) as i64) {
            let p = [random() * rect.width() + rect.x_min(), random() * rect.height() + rect.y_min()];
            if p[1] > underground_level && effects_active([p[0].floor() as i32, p[1].floor() as i32])? {
                let visible = client_regions.iter().any(|r| {
                    p[0] >= r[0] as f32 && p[0] <= r[2] as f32 && p[1] >= r[1] as f32 && p[1] <= r[3] as f32
                });
                if !visible { positions.push(p); }
            }
        }
    }
    Ok(positions)
}

/// `WorldGeometry::splitXRegion`.
fn split_x_region(x0: i32, x1: i32, width: i32) -> Vec<[i32; 2]> {
    if width <= 0 || x1 - x0 >= width { return vec![[0, width.max(x1 - x0)]]; }
    let start = x0.rem_euclid(width);
    let end = start + (x1 - x0);
    if end <= width { vec![[start, end]] } else { vec![[start, width], [0, end - width]] }
}

pub type ProjectileMap = BTreeMap<i32, Projectile>;
