//! Vanilla `Vehicle` and `VehicleDatabase`: a scripted,
//! physics-driven entity players sit in (hoverbikes, boats, mechs, rail
//! platforms). Everything comes from the `.vehicle` config; nothing here is
//! specific to one vehicle.
//!
//! The master (always the server for the stock vehicles, `ClientSlaveOnly`)
//! runs the script, the MovementController and the animator. Riders are
//! client-mastered players: their clients send the held controls and aim
//! as `control_on` / `control_off` / `control_all` / `aim` entity messages,
//! which the script reads through `vehicle.controlHeld` / `aimPosition`.
//!
//! Net state (`m_netGroup`, in this order): interactive, MovementController,
//! NetworkedAnimator, damage team, per lounge position (sorted by name)
//! enabled / orientation / emote / dance / directives / statusEffects, the
//! enabled flags of the moving collisions, force regions and damage sources
//! (each sorted by name), scripted animation parameters.

use super::animator::{affine_point, Animator};
use super::environment::LoungeOrientation;
use super::model::{EntityTransform, EntityVitals, ServerEntityClass, ServerEntitySpec};
use super::net_state::{self as net, NetState};
use super::physics::{MovementController, MovementParameters, PhysicsScratch, PhysicsWorld};
use crate::combat::team::EntityDamageTeam;
use crate::entity::database::EntityDatabases;
use crate::game::Vec2;
use crate::gameplay_lua::EntityScriptSpec;
use crate::network::protocol::data_stream::DataWriter;
use crate::root::RustRoot;
use crate::starbound_lua::gameplay::types::ScriptContextKind;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value as JsonValue};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// `LoungeControlNames`.
pub const LOUNGE_CONTROLS: [&str; 10] =
    ["Left", "Right", "Down", "Up", "Jump", "PrimaryFire", "AltFire", "Special1", "Special2", "Special3"];

fn lounge_control(name: &str) -> Result<usize> {
    LOUNGE_CONTROLS.iter().position(|c| c.eq_ignore_ascii_case(name))
        .with_context(|| format!("unknown lounge control '{name}'"))
}

/// `MasterControlState`.
#[derive(Debug, Clone, Default)]
struct ControlState {
    master_held: bool,
    slaves_held: BTreeSet<u64>,
}

/// `LoungePositionConfig`.
#[derive(Debug, Clone)]
pub struct LoungePosition {
    pub part: String,
    pub part_anchor: String,
    pub exit_bottom_offset: Option<[f32; 2]>,
    pub enabled: bool,
    pub orientation: LoungeOrientation,
    pub emote: Option<String>,
    pub dance: Option<String>,
    pub directives: Option<String>,
    /// PersistentStatusEffect list as configured (names or stat modifiers).
    pub status_effects: Vec<JsonValue>,
    controls: BTreeMap<usize, ControlState>,
    aim: [f32; 2],
}

/// Moving collision, force region or damage source: config, optional part
/// it follows, enabled flag.
#[derive(Debug, Clone)]
pub struct Attachment {
    pub config: JsonValue,
    pub attach_to_part: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct VehicleState {
    pub name: String,
    /// Asset path of the `.vehicle` file (scripts and animation are relative to it).
    pub path: String,
    pub base_config: Arc<JsonValue>,
    pub dynamic_config: JsonValue,
    pub bound_box: [f32; 4],
    pub slave_control_timeout: f32,
    pub client_master_allowed: bool,
    pub interactive: bool,
    pub damage_team: EntityDamageTeam,
    pub mc: MovementController,
    pub animator: Animator,
    pub lounges: BTreeMap<String, LoungePosition>,
    pub moving_collisions: BTreeMap<String, Attachment>,
    pub force_regions: BTreeMap<String, Attachment>,
    pub damage_sources: BTreeMap<String, Attachment>,
    pub animation_parameters: BTreeMap<String, JsonValue>,
    /// `m_aliveMasterConnections`: connection -> seconds left.
    alive_connections: BTreeMap<u64, f32>,
    pub should_destroy: bool,
    /// Last replicated net state (delta base).
    pub last_wire: Option<Arc<NetState>>,
}

/// `jsonMergeQueryDef(name, def, baseConfig, dynamicConfig)`.
pub fn config_value(base: &JsonValue, dynamic: &JsonValue, name: &str) -> Option<JsonValue> {
    let a = super::projectile::json_query(base, name).filter(|v| !v.is_null());
    let b = super::projectile::json_query(dynamic, name).filter(|v| !v.is_null());
    match (a, b) {
        (Some(a), Some(b)) if a.is_object() && b.is_object() =>
            Some(crate::starbound_lua::host::json_merge(a.clone(), b.clone())),
        (_, Some(b)) => Some(b.clone()),
        (Some(a), None) => Some(a.clone()),
        (None, None) => None,
    }
}

fn v2(value: &JsonValue) -> Option<[f32; 2]> {
    let a = value.as_array()?;
    Some([a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32])
}

fn rect(value: &JsonValue) -> Option<[f32; 4]> {
    let a = value.as_array()?;
    if a.len() != 4 { return None; }
    let mut r = [0.0; 4];
    for (i, n) in a.iter().enumerate() { r[i] = n.as_f64()? as f32; }
    Some(r)
}

/// The NetworkedAnimator config: `animation` fetched relative to the
/// `.vehicle` file, merged with `animationCustom`.
pub fn animation_config(root: &RustRoot, path: &str, base: &JsonValue, dynamic: &JsonValue) -> Result<JsonValue> {
    let animation = config_value(base, dynamic, "animation").context("vehicle requires animation")?;
    let mut config = root.assets().fetch_json(path, &animation)?.as_ref().clone();
    if let Some(custom) = config_value(base, dynamic, "animationCustom") {
        config = crate::starbound_lua::host::json_merge(config, custom);
    }
    Ok(config)
}

fn attachments(value: Option<JsonValue>) -> BTreeMap<String, Attachment> {
    value.and_then(|v| v.as_object().cloned()).unwrap_or_default().into_iter().map(|(name, config)| {
        let attach_to_part = config.get("attachToPart").and_then(JsonValue::as_str).map(str::to_owned);
        let enabled = config.get("enabled").and_then(JsonValue::as_bool).unwrap_or(true);
        (name, Attachment { config, attach_to_part, enabled })
    }).collect()
}

impl VehicleState {
    /// `VehicleDatabase::create` + `Vehicle::Vehicle`.
    pub fn create(root: &RustRoot, name: &str, dynamic_config: JsonValue) -> Result<Self> {
        let databases = root.entities();
        let (path, base) = databases.vehicle(name).with_context(|| format!("No such vehicle named '{name}'"))?;
        let (path, base) = (path.to_owned(), base.clone());
        let dynamic_config = if dynamic_config.is_null() { json!({}) } else { dynamic_config };
        let value = |key: &str| config_value(&base, &dynamic_config, key);

        let bound_box = value("boundBox").as_ref().and_then(rect).context("vehicle requires boundBox")?;
        let mut lounges = BTreeMap::new();
        for (lounge_name, c) in value("loungePositions").and_then(|v| v.as_object().cloned()).unwrap_or_default() {
            let text = |key: &str| c.get(key).and_then(JsonValue::as_str).map(str::to_owned);
            lounges.insert(lounge_name.clone(), LoungePosition {
                part: text("part").with_context(|| format!("lounge position '{lounge_name}' requires part"))?,
                part_anchor: text("partAnchor").with_context(|| format!("lounge position '{lounge_name}' requires partAnchor"))?,
                exit_bottom_offset: c.get("exitBottomOffset").and_then(v2),
                enabled: c.get("enabled").and_then(JsonValue::as_bool).unwrap_or(true),
                orientation: match text("orientation") { Some(o) => LoungeOrientation::parse(&o)?, None => LoungeOrientation::None },
                emote: text("emote"),
                dance: text("dance"),
                directives: text("directives"),
                status_effects: c.get("statusEffects").and_then(JsonValue::as_array).cloned().unwrap_or_default(),
                controls: BTreeMap::new(),
                aim: [0.0, 0.0],
            });
        }

        let directory = format!("{}/", path.rsplit_once('/').map_or("", |(d, _)| d));
        let animation_config = animation_config(root, &path, &base, &dynamic_config)?;
        let mut animator = Animator::new(&animation_config, &directory)?;
        for (tag, v) in value("animationGlobalTags").and_then(|v| v.as_object().cloned()).unwrap_or_default() {
            animator.set_tag(None, &tag, Some(&json_text(&v)))?;
        }
        for (part, tags) in value("animationPartTags").and_then(|v| v.as_object().cloned()).unwrap_or_default() {
            for (tag, v) in tags.as_object().cloned().unwrap_or_default() {
                animator.set_tag(Some(&part), &tag, Some(&json_text(&v)))?;
            }
        }

        let mut parameters = MovementParameters::from_json(&value("movementSettings").unwrap_or(JsonValue::Null))?;
        if parameters.physics_effect_categories.is_none() {
            parameters.physics_effect_categories = Some(vec!["vehicle".to_owned()]);
        }
        let defaults = MovementParameters::from_json(databases.default_movement())?;
        let mc = MovementController::new(&defaults, &parameters)?;

        let damage_team = match value("damageTeam") {
            Some(team) => EntityDamageTeam::from_json(&team)?,
            None => EntityDamageTeam::default(),
        };
        Ok(Self {
            name: name.to_owned(),
            path,
            bound_box,
            slave_control_timeout: value("slaveControlTimeout").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
            client_master_allowed: value("clientEntityMode").and_then(|v| v.as_str().map(str::to_owned))
                .is_some_and(|m| m == "ClientMasterAllowed"),
            interactive: value("interactive").and_then(|v| v.as_bool()).unwrap_or(true),
            damage_team,
            mc,
            animator,
            lounges,
            moving_collisions: attachments(value("physicsCollisions")),
            force_regions: attachments(value("physicsForces")),
            damage_sources: attachments(value("damageSources")),
            animation_parameters: BTreeMap::new(),
            alive_connections: BTreeMap::new(),
            should_destroy: false,
            last_wire: None,
            base_config: base,
            dynamic_config,
        })
    }

    pub fn config_value(&self, name: &str) -> Option<JsonValue> {
        config_value(&self.base_config, &self.dynamic_config, name)
    }

    pub fn persistent_default(&self) -> bool {
        self.config_value("persistent").and_then(|v| v.as_bool()).unwrap_or(false)
    }

    /// Master part of `Vehicle::update` before the script: animator, then
    /// MovementController::tickMaster.
    pub fn tick_master(&mut self, world: &mut dyn PhysicsWorld, scratch: &mut PhysicsScratch, dt: f32) -> Result<()> {
        self.animator.tick(dt)?;
        self.mc.tick_master(world, scratch, dt)
    }

    /// Master part of `Vehicle::update` after the script: expire silent
    /// connections, drop the master's held controls for the next tick.
    pub fn end_tick(&mut self, dt: f32) {
        self.alive_connections.retain(|_, left| { *left -= dt; *left > 0.0 });
        let alive = &self.alive_connections;
        for lounge in self.lounges.values_mut() {
            for control in lounge.controls.values_mut() {
                control.master_held = false;
                control.slaves_held.retain(|id| alive.contains_key(id));
            }
        }
    }

    fn lounge_at(&mut self, args: &[JsonValue]) -> Result<&mut LoungePosition> {
        let index = args.first().and_then(JsonValue::as_u64).context("lounge index required")? as usize;
        self.lounges.values_mut().nth(index).with_context(|| format!("no lounge position {index}"))
    }

    /// `Vehicle::receiveMessage`: `Some(reply)` for the control messages,
    /// `None` when the script handles the message.
    pub fn receive_message(&mut self, connection: u64, message: &str, args: &[JsonValue]) -> Result<Option<JsonValue>> {
        self.alive_connections.insert(connection, self.slave_control_timeout);
        let control = |args: &[JsonValue]| lounge_control(args.get(1).and_then(JsonValue::as_str).unwrap_or(""));
        if message.eq_ignore_ascii_case("control_on") {
            let c = control(args)?;
            self.lounge_at(args)?.controls.entry(c).or_default().slaves_held.insert(connection);
        } else if message.eq_ignore_ascii_case("control_off") {
            let c = control(args)?;
            self.lounge_at(args)?.controls.entry(c).or_default().slaves_held.remove(&connection);
        } else if message.eq_ignore_ascii_case("control_all") {
            let held: BTreeSet<usize> = args.get(1).and_then(JsonValue::as_array).into_iter().flatten()
                .filter_map(JsonValue::as_str).map(lounge_control).collect::<Result<_>>()?;
            // Only controls that already have a state change (Vanilla iterates
            // masterControlState).
            for (c, state) in self.lounge_at(args)?.controls.iter_mut() {
                if held.contains(c) { state.slaves_held.insert(connection); } else { state.slaves_held.remove(&connection); }
            }
        } else if message.eq_ignore_ascii_case("aim") {
            let x = args.get(1).and_then(JsonValue::as_f64).context("aim x")? as f32;
            let y = args.get(2).and_then(JsonValue::as_f64).context("aim y")? as f32;
            self.lounge_at(args)?.aim = [x, y];
        } else {
            return Ok(None);
        }
        Ok(Some(JsonValue::Null))
    }

    /// Vanilla `Vehicle::hitPoly` (and the poly `queryHit` tests): the
    /// movement controller's collision body, in world space.
    pub fn hit_poly(&self) -> crate::combat::geometry::Poly {
        crate::combat::geometry::Poly::new(self.mc.collision_body().vertexes.iter()
            .map(|p| crate::combat::geometry::v(p[0], p[1])).collect())
    }

    /// Vanilla `Vehicle::damageSources`: the enabled sources, moved by their
    /// part's final transformation, with the vehicle's team and id. Areas stay
    /// relative to the vehicle (DamageManager translates tracked sources).
    /// `Vehicle::movingCollision(i)` for every index, in name order (None
    /// when disabled or unparsable).
    pub fn moving_collisions(&self) -> Vec<Option<crate::entity::physics::moving_collisions::PhysicsMovingCollision>> {
        use crate::entity::physics::moving_collisions::PhysicsMovingCollision;
        self.moving_collisions.iter().map(|(name, attachment)| {
            if !attachment.enabled { return None; }
            let mut collision = match PhysicsMovingCollision::from_json(&attachment.config) {
                Ok(collision) => collision,
                Err(error) => {
                    tracing::warn!(vehicle = %self.name, collision = %name, %error, "invalid vehicle moving collision skipped");
                    return None;
                }
            };
            if let Some(part) = &attachment.attach_to_part {
                let m = self.animator.final_part_transformation(part).ok()?;
                // The part's translation moves the position; the rest of the
                // transform (rotation, scale) applies to the polygon.
                let local = affine_point(m, [0.0, 0.0]);
                collision.position = [collision.position[0] + local[0], collision.position[1] + local[1]];
                for vertex in &mut collision.collision.vertexes {
                    let p = affine_point(m, *vertex);
                    *vertex = [p[0] - local[0], p[1] - local[1]];
                }
            }
            collision.position = [collision.position[0] + self.mc.position[0], collision.position[1] + self.mc.position[1]];
            Some(collision)
        }).collect()
    }

    /// `Vehicle::forceRegions`: enabled regions moved to the Vehicle (and
    /// its part's translation).
    pub fn force_regions(&self) -> Vec<crate::entity::physics::force_regions::ForceRegion> {
        use crate::entity::physics::force_regions::ForceRegion;
        let mut out = Vec::new();
        for (name, attachment) in &self.force_regions {
            if !attachment.enabled { continue; }
            let mut region = match ForceRegion::from_json(&attachment.config) {
                Ok(region) => region,
                Err(error) => {
                    tracing::warn!(vehicle = %self.name, region = %name, %error, "invalid vehicle force region skipped");
                    continue;
                }
            };
            let mut translate = self.mc.position;
            if let Some(part) = &attachment.attach_to_part {
                let Ok(m) = self.animator.final_part_transformation(part) else { continue; };
                let local = affine_point(m, [0.0, 0.0]);
                translate = [translate[0] + local[0], translate[1] + local[1]];
            }
            region.translate(translate);
            out.push(region);
        }
        out
    }

    pub fn damage_sources(&self, entity_id: i32) -> Vec<crate::combat::DamageSource> {
        use crate::combat::DamageArea;
        let mut out = Vec::new();
        for (name, attachment) in &self.damage_sources {
            if !attachment.enabled { continue; }
            let mut source = match crate::combat::DamageSource::from_json(&attachment.config) {
                Ok(source) => source,
                Err(error) => {
                    tracing::warn!(vehicle = %self.name, source = %name, %error, "invalid vehicle damage source skipped");
                    continue;
                }
            };
            if let Some(part) = &attachment.attach_to_part {
                let Ok(m) = self.animator.final_part_transformation(part) else { continue; };
                let t = |p: crate::combat::geometry::V| {
                    let r = affine_point(m, [p.x, p.y]);
                    crate::combat::geometry::v(r[0], r[1])
                };
                match &mut source.damage_area {
                    DamageArea::Poly(poly) => for p in &mut poly.vertexes { *p = t(*p); },
                    DamageArea::Line(line) => { line.min = t(line.min); line.max = t(line.max); }
                }
            }
            source.team = self.damage_team;
            source.source_entity_id = entity_id;
            out.push(source);
        }
        out
    }

    /// `NetworkedAnimator::partPoint(part, property) + position`.
    fn part_point(&self, part: &str, property: &str) -> Option<[f32; 2]> {
        let properties = self.animator.active_part_properties(part).ok()?;
        let point = v2(properties.get(property)?)?;
        let transformed = affine_point(self.animator.final_part_transformation(part).ok()?, point);
        Some([transformed[0] + self.mc.position[0], transformed[1] + self.mc.position[1]])
    }

    /// `Vehicle::loungeAnchor` for every lounge position, in index order;
    /// `None` for a disabled position (or a part the animator lacks).
    pub fn lounge_anchors(&self) -> Vec<Option<super::environment::LoungeAnchor>> {
        use super::environment::LoungeAnchor;
        use super::physics::actor_movement::EntityAnchor;
        use super::status::PersistentStatusEffect;
        self.lounges.values().map(|l| {
            if !l.enabled { return None; }
            let m = self.animator.final_part_transformation(&l.part).ok()?;
            let anchor = v2(self.animator.active_part_properties(&l.part).ok()?.get(&l.part_anchor)?)?;
            let world = |p: [f32; 2]| {
                let t = affine_point(m, p);
                [t[0] + self.mc.position[0], t[1] + self.mc.position[1]]
            };
            let direction: i8 = if m[0] * m[4] - m[1] * m[3] > 0.0 { 1 } else { -1 };
            let mut angle = m[3].atan2(m[0]);
            if direction < 0 { angle += std::f32::consts::PI; }
            Some(LoungeAnchor {
                anchor: EntityAnchor {
                    position: world(anchor),
                    exit_bottom_position: l.exit_bottom_offset.map(|o| world([anchor[0] + o[0], anchor[1] + o[1]])),
                    direction,
                    angle,
                },
                orientation: l.orientation,
                controllable: true,
                status_effects: l.status_effects.iter().filter_map(|e| PersistentStatusEffect::from_json(e).ok()).collect::<Vec<_>>().into(),
                effect_emitters: Vec::new().into(),
                emote: l.emote.clone(),
                dance: l.dance.clone(),
            })
        }).collect()
    }

    /// The SitDown part of `Vehicle::interact` (after `onInteraction`
    /// returned nothing): the enabled lounge position nearest the interact
    /// position; the first position is the starting choice even if disabled.
    pub fn sit_down_index(&self, interact_position: [f32; 2]) -> Option<usize> {
        let mut index: Option<usize> = None;
        let lounges: Vec<&LoungePosition> = self.lounges.values().collect();
        for (i, lounge) in lounges.iter().enumerate() {
            let Some(selected) = index else { index = Some(i); continue; };
            if !lounge.enabled { continue; }
            let distance = |l: &LoungePosition| self.part_point(&l.part, &l.part_anchor)
                .map(|p| (p[0] - interact_position[0]).powi(2) + (p[1] - interact_position[1]).powi(2));
            if let (Some(this), Some(best)) = (distance(lounge), distance(lounges[selected])) {
                if this < best { index = Some(i); }
            }
        }
        index
    }

    /// `makeVehicleCallbacks` (except `entityLoungingIn`, which needs the
    /// World's lounging table, and `destroy`, kept here as a flag).
    pub fn callback(&mut self, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
        let text = |i: usize| args.get(i).and_then(JsonValue::as_str).with_context(|| format!("vehicle.{name}: argument {} must be a string", i + 1));
        let opt_text = |i: usize| args.get(i).and_then(JsonValue::as_str).map(str::to_owned);
        let flag = |i: usize| -> Result<bool> { Ok(lua_bool(args.get(i))) };
        match name {
            "controlHeld" => {
                let l = self.lounges.get(text(0)?).with_context(|| format!("no lounge position '{}'", text(0).unwrap_or("")))?;
                let c = lounge_control(text(1)?)?;
                Ok(json!(l.controls.get(&c).is_some_and(|s| s.master_held || !s.slaves_held.is_empty())))
            }
            "aimPosition" => {
                let l = self.lounges.get(text(0)?).context("no such lounge position")?;
                Ok(json!(l.aim))
            }
            "setLoungeEnabled" => { let v = flag(1)?; self.lounge_mut(text(0)?)?.enabled = v; Ok(JsonValue::Null) }
            "setLoungeOrientation" => { let v = LoungeOrientation::parse(text(1)?)?; self.lounge_mut(text(0)?)?.orientation = v; Ok(JsonValue::Null) }
            "setLoungeEmote" => { let v = opt_text(1); self.lounge_mut(text(0)?)?.emote = v; Ok(JsonValue::Null) }
            "setLoungeDance" => { let v = opt_text(1); self.lounge_mut(text(0)?)?.dance = v; Ok(JsonValue::Null) }
            "setLoungeDirectives" => { let v = opt_text(1); self.lounge_mut(text(0)?)?.directives = v; Ok(JsonValue::Null) }
            "setLoungeStatusEffects" => {
                let v = args.get(1).and_then(JsonValue::as_array).cloned().unwrap_or_default();
                self.lounge_mut(text(0)?)?.status_effects = v;
                Ok(JsonValue::Null)
            }
            "setInteractive" => { self.interactive = flag(0)?; Ok(JsonValue::Null) }
            "setDamageTeam" => { self.damage_team = EntityDamageTeam::from_json(args.first().unwrap_or(&JsonValue::Null))?; Ok(JsonValue::Null) }
            "setDamageSourceEnabled" => { let v = flag(1)?; Self::attachment(&mut self.damage_sources, text(0)?)?.enabled = v; Ok(JsonValue::Null) }
            "setMovingCollisionEnabled" => { let v = flag(1)?; Self::attachment(&mut self.moving_collisions, text(0)?)?.enabled = v; Ok(JsonValue::Null) }
            "setForceRegionEnabled" => { let v = flag(1)?; Self::attachment(&mut self.force_regions, text(0)?)?.enabled = v; Ok(JsonValue::Null) }
            "destroy" => { self.should_destroy = true; Ok(JsonValue::Null) }
            "setAnimationParameter" => {
                self.animation_parameters.insert(text(0)?.to_owned(), args.get(1).cloned().unwrap_or(JsonValue::Null));
                Ok(JsonValue::Null)
            }
            _ => bail!("unsupported vehicle callback {name}"),
        }
    }

    fn lounge_mut(&mut self, name: &str) -> Result<&mut LoungePosition> {
        self.lounges.get_mut(name).with_context(|| format!("no lounge position '{name}'"))
    }

    fn attachment<'a>(map: &'a mut BTreeMap<String, Attachment>, name: &str) -> Result<&'a mut Attachment> {
        map.get_mut(name).with_context(|| format!("no vehicle element '{name}'"))
    }

    /// Lounge position names in index order (`m_loungePositions` sorted).
    pub fn lounge_index(&self, name: &str) -> Option<usize> {
        self.lounges.keys().position(|k| k == name)
    }

    /// `writeNetState`: the full element group.
    pub fn net_state(&self) -> Result<NetState> {
        let p = self.mc.position;
        let v = self.mc.velocity;
        let mut fields = vec![
            net::boolean(self.interactive),
            NetState::Group(super::creature::movement_controller_fields(&self.mc, p, v)?),
            self.animator.net_state(),
            NetState::scalar(net::bytes(|w| {
                w.write_u8(self.damage_team.team_type as u8);
                w.write_u16(self.damage_team.team);
            })),
        ];
        let maybe = |s: &Option<String>| NetState::scalar(net::bytes(|w| match s {
            Some(s) => { w.write_bool(true); w.write_string(s); }
            None => w.write_bool(false),
        }));
        for lounge in self.lounges.values() {
            fields.push(net::boolean(lounge.enabled));
            fields.push(NetState::scalar(net::bytes(|w| w.write_vlq_i64(lounge.orientation as i64))));
            fields.push(maybe(&lounge.emote));
            fields.push(maybe(&lounge.dance));
            fields.push(maybe(&lounge.directives));
            fields.push(NetState::scalar(write_persistent_effects(&lounge.status_effects)?));
        }
        for map in [&self.moving_collisions, &self.force_regions, &self.damage_sources] {
            fields.extend(map.values().map(|a| net::boolean(a.enabled)));
        }
        let mut w = DataWriter::new();
        w.write_vlq_u64(self.animation_parameters.len() as u64);
        for (k, v) in &self.animation_parameters {
            w.write_u8(0);
            w.write_string(k);
            w.write_json(v)?;
        }
        fields.push(NetState::Map(w.into_inner().into()));
        Ok(NetState::Group(fields))
    }

    /// Slave side of [`Self::net_state`] (`Vehicle::readNetState`) for a
    /// client-mastered vehicle: a full state or a NetElementGroup delta.
    /// The MovementController goes to `movement`; the animator is skipped
    /// with its schema (the slave keeps the animator at its spawn pose).
    pub fn read_net_state(
        &mut self,
        r: &mut super::client_wire::state::StateReader<'_>,
        full: bool,
        movement: &mut super::client_wire::Movement,
        animator: &[super::client_wire::codec::Skip],
    ) -> Result<()> {
        use super::client_wire::codec::{self as wire, Skip};
        let lounges = self.lounges.len();
        let flags = [self.moving_collisions.len(), self.force_regions.len(), self.damage_sources.len()];
        let fields = 4 + 6 * lounges + flags.iter().sum::<usize>() + 1;
        let maybe = |r: &mut crate::network::protocol::data_stream::DataReader<'_>| wire::optional(r, wire::string);
        wire::group(r, full, fields, |i, full, r| {
            match i {
                0 => self.interactive = r.read_bool()?,
                1 => movement.read(r, full, false)?,
                2 => wire::skip_group(r, full, animator)?,
                3 => self.damage_team = wire::team(r)?,
                i if i < 4 + 6 * lounges => {
                    let lounge = self.lounges.values_mut().nth((i - 4) / 6).expect("lounge index in range");
                    match (i - 4) % 6 {
                        0 => lounge.enabled = r.read_bool()?,
                        1 => lounge.orientation = match r.read_vlq_i64()? {
                            0 => LoungeOrientation::None,
                            1 => LoungeOrientation::Sit,
                            2 => LoungeOrientation::Lay,
                            3 => LoungeOrientation::Stand,
                            n => bail!("invalid lounge orientation {n}"),
                        },
                        2 => lounge.emote = maybe(r)?,
                        3 => lounge.dance = maybe(r)?,
                        4 => lounge.directives = maybe(r)?,
                        _ => lounge.status_effects = read_persistent_effects(r)?,
                    }
                }
                i if i < fields - 1 => {
                    let mut k = i - 4 - 6 * lounges;
                    let mut maps = [&mut self.moving_collisions, &mut self.force_regions, &mut self.damage_sources];
                    for (map, len) in maps.iter_mut().zip(flags) {
                        if k < len {
                            map.values_mut().nth(k).expect("flag index in range").enabled = r.read_bool()?;
                            break;
                        }
                        k -= len;
                    }
                }
                _ => Skip::JsonMap.read(r, full)?,
            }
            Ok(())
        })?;
        self.mc.position = [movement.position.x, movement.position.y];
        self.mc.rotation = movement.rotation;
        Ok(())
    }

    /// `VehicleDatabase::netStore`: name, dynamicConfig.
    pub fn net_store(&self) -> Result<Vec<u8>> {
        let mut w = DataWriter::new();
        w.write_string(&self.name);
        w.write_json(&self.dynamic_config)?;
        Ok(w.into_inner())
    }

    /// `VehicleDatabase::diskStore` (+ `Vehicle::diskStore` as "state").
    pub fn disk_store(&self, persistent: bool, script_storage: &JsonValue) -> JsonValue {
        json!({
            "name": self.name,
            "dynamicConfig": self.dynamic_config,
            "state": {
                "movement": {"position": self.mc.position, "velocity": self.mc.velocity, "rotation": self.mc.rotation},
                "damageTeam": self.damage_team.to_json(),
                "persistent": persistent,
                "scriptStorage": if script_storage.is_object() { script_storage.clone() } else { json!({}) },
            }
        })
    }

    /// `Vehicle::diskLoad`: returns (persistent, scriptStorage).
    pub fn disk_load(&mut self, state: &JsonValue) -> Result<(bool, JsonValue)> {
        let movement = state.get("movement").context("vehicle store requires movement")?;
        self.mc.set_position(movement.get("position").and_then(v2).context("vehicle movement.position")?);
        self.mc.set_velocity(movement.get("velocity").and_then(v2).context("vehicle movement.velocity")?);
        self.mc.set_rotation(movement.get("rotation").and_then(JsonValue::as_f64).context("vehicle movement.rotation")? as f32);
        self.damage_team = EntityDamageTeam::from_json(state.get("damageTeam").context("vehicle store requires damageTeam")?)?;
        let persistent = state.get("persistent").and_then(JsonValue::as_bool).context("vehicle store requires persistent")?;
        Ok((persistent, state.get("scriptStorage").cloned().unwrap_or_else(|| json!({}))))
    }
}

/// Vanilla `LuaConverter<bool>::to`: nil (or absent) is false, a boolean is
/// itself, anything else is true.
pub fn lua_bool(value: Option<&JsonValue>) -> bool {
    match value {
        None | Some(JsonValue::Null) => false,
        Some(JsonValue::Bool(b)) => *b,
        Some(_) => true,
    }
}

fn json_text(value: &JsonValue) -> String {
    match value { JsonValue::String(s) => s.clone(), other => other.to_string() }
}

/// `NetElementData<List<PersistentStatusEffect>>`: VLQ count, then each
/// MVariant<StatModifier, String> (1 = modifier, 2 = unique effect name);
/// StatModifier is MVariant<StatValueModifier, StatBaseMultiplier,
/// StatEffectiveMultiplier>.
fn write_persistent_effects(effects: &[JsonValue]) -> Result<Vec<u8>> {
    use super::status::{PersistentStatusEffect, StatModifier};
    let parsed = effects.iter().map(PersistentStatusEffect::from_json).collect::<Result<Vec<_>>>()?;
    Ok(net::bytes(|w| {
        w.write_vlq_u64(parsed.len() as u64);
        for effect in &parsed {
            match effect {
                PersistentStatusEffect::Unique(name) => { w.write_u8(2); w.write_string(name); }
                PersistentStatusEffect::Modifier(m) => {
                    w.write_u8(1);
                    let (index, stat, value) = match m {
                        StatModifier::Amount { stat, amount } => (1, stat, *amount),
                        StatModifier::BaseMultiplier { stat, base_multiplier } => (2, stat, *base_multiplier),
                        StatModifier::EffectiveMultiplier { stat, effective_multiplier } => (3, stat, *effective_multiplier),
                    };
                    w.write_u8(index);
                    w.write_string(stat);
                    w.write_f32(value);
                }
            }
        }
    }))
}

/// Inverse of [`write_persistent_effects`], as the JSON the config uses.
fn read_persistent_effects(r: &mut crate::network::protocol::data_stream::DataReader<'_>) -> Result<Vec<JsonValue>> {
    use super::client_wire::codec::{count, float, string};
    (0..count(r, 4096)?).map(|_| Ok(match r.read_u8()? {
        2 => json!(string(r)?),
        1 => {
            let key = match r.read_u8()? {
                1 => "amount",
                2 => "baseMultiplier",
                3 => "effectiveMultiplier",
                n => bail!("invalid stat modifier {n}"),
            };
            let stat = string(r)?;
            json!({ "stat": stat, key: float(r)? })
        }
        n => bail!("invalid persistent status effect {n}"),
    })).collect()
}

/// `Vehicle` as a ServerEntity: spawn spec + state. `position` is the
/// spawn position (`world.spawnVehicle` / dungeon brush / command).
pub fn spawn_spec(root: &RustRoot, databases: &EntityDatabases, name: &str, position: Vec2<f32>, dynamic_config: JsonValue)
    -> Result<(ServerEntitySpec, VehicleState)>
{
    let mut state = VehicleState::create(root, name, dynamic_config)?;
    state.mc.set_position([position.x, position.y]);
    let script = state.config_value("script").and_then(|v| v.as_str().map(str::to_owned));
    let script = script.map(|s| crate::assets::AssetReference::relative_to(&state.path, &s).map(|r| r.join())).transpose()?;
    let delta = state.config_value("scriptDelta").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
    let merged = Arc::new(crate::starbound_lua::host::json_merge(state.base_config.as_ref().clone(), state.dynamic_config.clone()));
    let (body, movement) = databases.stagehand_body().clone();
    let spec = ServerEntitySpec {
        class: ServerEntityClass::Vehicle,
        archetype: Arc::from(name),
        parameters: merged.clone(),
        seed: 0,
        unique_id: None,
        transform: EntityTransform { position, velocity: Vec2::new(0.0, 0.0), facing: 1 },
        body,
        movement,
        status: Default::default(),
        script: script.map(|script| EntityScriptSpec {
            context: ScriptContextKind::Vehicle,
            scripts: Arc::from(vec![script]),
            config: merged.clone(),
            parameters: merged.clone(),
            initial_update_delta: delta.max(1),
        }),
        vitals: EntityVitals { health: 1.0, maximum_health: 1.0, invulnerable: true },
        persistent: state.persistent_default(),
        keep_alive: false,
        activation_radius: 32.0,
        background_tick_interval: 1,
        brain: super::ai::EntityBrain::new(super::ai::BrainKind::Stationary, position, Default::default()),
    };
    Ok((spec, state))
}
