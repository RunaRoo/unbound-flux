//! Vanilla platformer pathfinding: `AStar`,
//! `PlatformerAStar` and `PathController` from
//! `ActorMovementController`.
//!
//! Deviations (documented): collision blocks are whole tiles until the
//! `CollisionGenerator` slope port lands, so walking neighbours never detect
//! slopes; `validateEdge` does not open doors yet; there are no moving
//! collisions (vehicles/platform entities) in Flux.
use crate::game::{Vec2, WorldGeometry};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{cmp::Ordering, collections::{BTreeMap, BTreeSet}};

pub type V = Vec2<f32>;
#[inline] fn v(x: f32, y: f32) -> V { Vec2::new(x, y) }
#[inline] fn add(a: V, b: V) -> V { v(a.x + b.x, a.y + b.y) }
#[inline] fn sub(a: V, b: V) -> V { v(a.x - b.x, a.y - b.y) }
#[inline] fn mul(a: V, s: f32) -> V { v(a.x * s, a.y * s) }
#[inline] fn mag(a: V) -> f32 { (a.x * a.x + a.y * a.y).sqrt() }
#[inline] fn normalized(a: V) -> V { let m = mag(a); if m == 0.0 { v(0.0, 0.0) } else { v(a.x / m, a.y / m) } }

/// Vanilla `CollisionKind` indices.
pub const COLLISION_NULL: u8 = 0;
pub const COLLISION_PLATFORM: u8 = 2;
pub const COLLISION_DYNAMIC: u8 = 3;
pub const COLLISION_SLIPPERY: u8 = 4;
pub const COLLISION_BLOCK: u8 = 5;
type CollisionSet = &'static [u8];
// PlatformerAStar collision sets.
const SOLID: CollisionSet = &[COLLISION_NULL, COLLISION_SLIPPERY, COLLISION_BLOCK];
const FLOOR_ONLY: CollisionSet = &[COLLISION_NULL, COLLISION_BLOCK, COLLISION_SLIPPERY, COLLISION_PLATFORM];
const DYNAMIC: CollisionSet = &[COLLISION_DYNAMIC];
const ANY: CollisionSet = &[COLLISION_NULL, COLLISION_PLATFORM, COLLISION_DYNAMIC, COLLISION_SLIPPERY, COLLISION_BLOCK];

const NODE_GRANULARITY: f32 = 1.0;
const SIMULATE_ARC_GRANULARITY: f32 = 0.5;
const DEFAULT_MAX_DISTANCE: f32 = 50.0;
const DEFAULT_SMALL_JUMP_MULTIPLIER: f32 = 0.75;
const DEFAULT_JUMP_DROP_X_MULTIPLIER: f32 = 0.125;
const DEFAULT_SWIM_COST: f32 = 40.0;
const DEFAULT_JUMP_COST: f32 = 3.0;
const DEFAULT_LIQUID_JUMP_COST: f32 = 10.0;
const DEFAULT_DROP_COST: f32 = 3.0;
const DEFAULT_MAX_LANDING_VELOCITY: f32 = -5.0;
const BOUND_BOX_ROUNDING_ERROR_SCALING: f32 = 0.99;

/// Tile access the pathfinder needs (World::rectTileCollision, liquidLevel,
/// gravity).
pub trait PathWorld {
    fn geometry(&self) -> WorldGeometry;
    /// Collision kind and (liquid id, level) of one tile; out-of-range tiles
    /// are Vanilla's default tile.
    fn tile(&mut self, x: i32, y: i32) -> Result<(u8, Option<(u8, f32)>)>;
    /// Vanilla `World::gravity(pos)`.
    fn gravity(&mut self, position: V) -> Result<f32>;
}

/// Integral rect [xMin, yMin, xMax, yMax], max exclusive (RectI).
type RectI = [i32; 4];
type RectF = [f32; 4];

fn integral(r: RectF) -> RectI { [r[0].floor() as i32, r[1].floor() as i32, r[2].ceil() as i32, r[3].ceil() as i32] }

/// `WorldImpl::rectTileCollision`.
fn rect_tile_collision(world: &mut dyn PathWorld, r: RectI, set: CollisionSet) -> Result<bool> {
    for y in r[1]..r[3] {
        for x in r[0]..r[2] {
            if set.contains(&world.tile(x, y)?.0) { return Ok(true); }
        }
    }
    Ok(false)
}

/// `WorldImpl::liquidLevel(RectF)`: total level, most common liquid ignored.
fn liquid_level(world: &mut dyn PathWorld, region: RectF) -> Result<f32> {
    if !(region[0] < region[2] && region[1] < region[3]) { return Ok(0.0); }
    let sample = integral(region);
    let mut total_space = 0.0f32;
    let mut totals: BTreeMap<u8, f32> = BTreeMap::new();
    for y in sample[1]..sample[3] {
        for x in sample[0]..sample[2] {
            let overlap = (region[2].min(x as f32 + 1.0) - region[0].max(x as f32)).max(0.0)
                * (region[3].min(y as f32 + 1.0) - region[1].max(y as f32)).max(0.0);
            total_space += overlap;
            if let (_, Some((liquid, level))) = world.tile(x, y)? {
                if liquid != 0 { *totals.entry(liquid).or_default() += level.min(1.0) * overlap; }
            }
        }
    }
    let total: f32 = totals.values().sum();
    Ok(total / total_space)
}

/// PathWorld seen as a physics World (tile collision kinds only).
struct PathPhysics<'a>(&'a mut dyn PathWorld);

impl crate::entity::physics::PhysicsWorld for PathPhysics<'_> {
    fn geometry(&self) -> WorldGeometry { self.0.geometry() }
    fn gravity(&mut self, position: [f32; 2]) -> Result<f32> { self.0.gravity(v(position[0], position[1])) }
    fn tile_collision(&mut self, x: i32, y: i32) -> Result<crate::entity::physics::CollisionKind> {
        crate::entity::physics::CollisionKind::from_byte(self.0.tile(x, y)?.0)
    }
    fn liquid_level(&mut self, region: &crate::entity::physics::RectF) -> Result<(u8, f32)> {
        Ok((0, liquid_level(&mut *self.0, region.to_array())?))
    }
    fn liquid_level_at(&mut self, tile: [i32; 2]) -> Result<(u8, f32)> {
        let (x, y) = (tile[0] as f32, tile[1] as f32);
        Ok((0, liquid_level(&mut *self.0, [x, y, x + 1.0, y + 1.0])?))
    }
}

thread_local! {
    static PATH_SCRATCH: std::cell::RefCell<crate::entity::physics::PhysicsScratch> = Default::default();
}

/// `World::polyCollision(poly, DefaultCollisionSet)` against the real
/// CollisionGenerator blocks (slopes, platforms, null tiles).
pub fn poly_collision(world: &mut dyn PathWorld, poly: &[V]) -> Result<bool> {
    let poly = crate::entity::physics::PolyF::new(poly.iter().map(|p| [p.x, p.y]).collect());
    let mut adapter = PathPhysics(world);
    PATH_SCRATCH.with(|scratch| crate::entity::physics::poly_collision(
        &poly, crate::entity::physics::DEFAULT_COLLISION_SET, &mut adapter, &mut scratch.borrow_mut()))
}

/// `CollisionSet` from the gameplay Lua [Null, None, Platform, Dynamic,
/// Slippery, Block] flags.
pub fn collision_set(flags: &[bool; 6]) -> crate::entity::physics::CollisionSet {
    use crate::entity::physics::CollisionKind::*;
    let kinds = [Null, None, Platform, Dynamic, Slippery, Block];
    let selected: Vec<_> = kinds.iter().zip(flags).filter(|(_, on)| **on).map(|(k, _)| *k).collect();
    crate::entity::physics::CollisionSet::of(&selected)
}

/// `World::polyCollision(poly, set)`.
pub fn poly_collision_set(world: &mut dyn PathWorld, poly: &[V], set: crate::entity::physics::CollisionSet) -> Result<bool> {
    let poly = crate::entity::physics::PolyF::new(poly.iter().map(|p| [p.x, p.y]).collect());
    let mut adapter = PathPhysics(world);
    PATH_SCRATCH.with(|scratch| crate::entity::physics::poly_collision(&poly, set, &mut adapter, &mut scratch.borrow_mut()))
}

/// `WorldCallbacks::resolvePolyCollision`:
/// the smallest correction that moves `poly` (at `position`) out of the
/// collision blocks of `set`, within `maximum_correction`; first free SAT
/// separation (2 loops), then 16 direction-limited attempts.
pub fn resolve_poly_collision(world: &mut dyn PathWorld, poly: &[V], position: V, maximum_correction: f32,
    set: crate::entity::physics::CollisionSet) -> Result<Option<V>> {
    use crate::entity::physics::PolyF;
    let mut poly = PolyF::new(poly.iter().map(|p| [p.x, p.y]).collect());
    poly.translate([position.x, position.y]);
    let mut adapter = PathPhysics(world);
    let mut collisions: Vec<(PolyF, [f32; 2], f32)> = PATH_SCRATCH.with(|scratch| -> Result<_> {
        let mut scratch = scratch.borrow_mut();
        let region = crate::entity::physics::RectI::integral(&poly.bound_box().padded(maximum_correction + 1.0));
        crate::entity::physics::movement_controller::for_each_collision_block(region, &mut adapter, &mut scratch)?;
        Ok(scratch.blocks.iter().filter(|b| set.contains(b.kind))
            .map(|b| (b.poly.clone(), [b.space[0] as f32, b.space[1] as f32], 0.0)).collect())
    })?;
    let magnitude = |v: [f32; 2]| (v[0] * v[0] + v[1] * v[1]).sqrt();
    let mut resolve = |direction: Option<[f32; 2]>, maximum: f32, loops: usize| -> Option<[f32; 2]> {
        let mut body = poly.clone();
        let mut correction = [0.0f32, 0.0];
        for _ in 0..loops {
            let center = body.center();
            for c in collisions.iter_mut() { c.2 = (center[0] - c.1[0]).powi(2) + (center[1] - c.1[1]).powi(2); }
            collisions.sort_by(|a, b| a.2.total_cmp(&b.2));
            let mut any = false;
            for (block, _, _) in collisions.iter() {
                let hit = match direction {
                    Some(d) => body.directional_sat_intersection(block, d, false),
                    None => body.sat_intersection(block),
                };
                if hit.intersects {
                    any = true;
                    body.translate(hit.overlap);
                    correction = [correction[0] + hit.overlap[0], correction[1] + hit.overlap[1]];
                    if magnitude(correction) > maximum { return None; }
                }
            }
            if !any { return Some(correction); }
        }
        if collisions.iter().any(|(block, _, _)| body.intersects(block)) { return None; }
        Some(correction)
    };
    let done = |r: [f32; 2]| Some(V::new(position.x + r[0], position.y + r[1]));
    if let Some(r) = resolve(None, maximum_correction, 2) { return Ok(done(r)); }
    for i in [4, 8, 12, 0, 2, 6, 10, 14, 1, 3, 7, 5, 15, 13, 9, 11] {
        let angle = i as f32 * std::f32::consts::PI / 8.0;
        if let Some(r) = resolve(Some([angle.cos(), angle.sin()]), maximum_correction, 1) { return Ok(done(r)); }
    }
    Ok(None)
}

/// `World::pointCollision`: a collision block poly in the 3x3 tiles around
/// the point contains it.
pub fn point_collision(world: &mut dyn PathWorld, point: V, set: crate::entity::physics::CollisionSet) -> Result<bool> {
    let (cx, cy) = (point.x as i32, point.y as i32);
    let mut adapter = PathPhysics(world);
    PATH_SCRATCH.with(|scratch| {
        let mut scratch = scratch.borrow_mut();
        crate::entity::physics::movement_controller::for_each_collision_block(
            crate::entity::physics::RectI::new(cx - 1, cy - 1, cx + 2, cy + 2), &mut adapter, &mut scratch)?;
        Ok(scratch.blocks.iter().any(|b| set.contains(b.kind) && !b.poly.is_null() && b.poly.contains([point.x, point.y])))
    })
}

/// `World::lineCollision`: nearest block intersection point and the hit
/// side normal (None when the line starts inside a block).
pub fn line_collision_point(world: &mut dyn PathWorld, start: V, end: V, set: crate::entity::physics::CollisionSet) -> Result<Option<(V, Option<V>)>> {
    use crate::combat::geometry::{Line2, v as gv};
    let geometry = world.geometry();
    let mut adapter = PathPhysics(world);
    PATH_SCRATCH.with(|scratch| {
        let mut scratch = scratch.borrow_mut();
        let bounds = crate::entity::physics::RectF::bound_box_of([start.x, start.y], [end.x, end.y]).padded(1.0);
        crate::entity::physics::movement_controller::for_each_collision_block(
            crate::entity::physics::RectI::integral(&bounds), &mut adapter, &mut scratch)?;
        let diff = gv(end.x - start.x, end.y - start.y);
        let mut best: Option<(f32, Option<V>)> = None;
        for block in &scratch.blocks {
            if block.poly.is_null() || !set.contains(block.kind) { continue; }
            let center = block.poly.center();
            let near = gv(geometry.nearest_to_f32(center[0], start.x), start.y);
            let line = Line2::new(near, gv(near.x + diff.x, near.y + diff.y));
            // Polygon::lineIntersection.
            let hit = if block.poly.contains([near.x, near.y]) { Some((0.0, None)) } else {
                let n = block.poly.vertexes.len();
                let mut nearest: Option<(f32, usize)> = None;
                for i in 0..n {
                    let a = block.poly.vertexes[i];
                    let b = block.poly.vertexes[(i + 1) % n];
                    let r = line.intersection(&Line2::new(gv(a[0], a[1]), gv(b[0], b[1])), false);
                    if r.intersects && nearest.is_none_or(|(t, _)| r.t < t) { nearest = Some((r.t, i)); }
                }
                nearest.map(|(t, side)| { let nm = block.poly.normal(side); (t, Some(v(nm[0], nm[1]))) })
            };
            if let Some((t, normal)) = hit {
                if best.is_none_or(|(bt, _)| t < bt) { best = Some((t, normal)); }
            }
        }
        Ok(best.map(|(t, normal)| (v(start.x + (end.x - start.x) * t, start.y + (end.y - start.y) * t), normal)))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action { Walk, Jump, Arc, Drop, Swim, Fly, Land }

impl Action {
    pub fn name(self) -> &'static str {
        match self { Self::Walk => "Walk", Self::Jump => "Jump", Self::Arc => "Arc", Self::Drop => "Drop",
            Self::Swim => "Swim", Self::Fly => "Fly", Self::Land => "Land" }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Node { pub position: V, pub velocity: Option<V> }

impl PartialEq for Node {
    fn eq(&self, o: &Self) -> bool { self.position == o.position && self.velocity == o.velocity }
}
impl Eq for Node {}
fn cmp_f(a: f32, b: f32) -> Ordering { a.partial_cmp(&b).unwrap_or(Ordering::Equal) }
fn cmp_v(a: V, b: V) -> Ordering { cmp_f(a.x, b.x).then(cmp_f(a.y, b.y)) }
/// Vanilla `Node::operator<` (Maybe: nothing sorts first).
impl Ord for Node {
    fn cmp(&self, o: &Self) -> Ordering {
        if self.position == o.position {
            match (self.velocity, o.velocity) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Less,
                (Some(_), None) => Ordering::Greater,
                (Some(a), Some(b)) => cmp_v(a, b),
            }
        } else { cmp_v(self.position, o.position) }
    }
}
impl PartialOrd for Node { fn partial_cmp(&self, o: &Self) -> Option<Ordering> { Some(self.cmp(o)) } }

impl Node {
    fn with_velocity(self, velocity: V) -> Self { Self { position: self.position, velocity: Some(velocity) } }
}

#[derive(Debug, Clone, Copy)]
pub struct Edge { pub cost: f32, pub action: Action, pub jump_velocity: V, pub source: Node, pub target: Node }

impl Edge {
    /// LuaConverter<PlatformerAStar::Path> entry shape.
    pub fn to_json(&self) -> Value {
        let node = |n: &Node| json!({"position": [n.position.x, n.position.y],
            "velocity": n.velocity.map(|v| json!([v.x, v.y]))});
        json!({"cost": self.cost, "action": self.action.name(), "jumpVelocity": [self.jump_velocity.x, self.jump_velocity.y],
            "source": node(&self.source), "target": node(&self.target)})
    }
}

/// Vanilla `PlatformerAStar::Parameters` (LuaConverter field names).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Parameters {
    pub max_distance: Option<f32>,
    pub return_best: bool,
    pub must_end_on_ground: bool,
    pub enable_walk_speed_jumps: bool,
    pub enable_vertical_jump_air_control: bool,
    pub swim_cost: Option<f32>,
    pub jump_cost: Option<f32>,
    pub liquid_jump_cost: Option<f32>,
    pub drop_cost: Option<f32>,
    pub bound_box: Option<RectF>,
    pub standing_bound_box: Option<RectF>,
    pub dropping_bound_box: Option<RectF>,
    pub small_jump_multiplier: Option<f32>,
    pub jump_drop_x_multiplier: Option<f32>,
    pub max_f_score: Option<f64>,
    pub max_nodes_to_search: Option<u32>,
    pub max_landing_velocity: Option<f32>,
}

fn opt_f32(value: &Value, key: &str) -> Option<f32> { value.get(key).and_then(Value::as_f64).map(|v| v as f32) }
fn opt_rect(value: &Value, key: &str) -> Result<Option<RectF>> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) if a.len() == 4 => {
            let mut r = [0.0f32; 4];
            for (slot, x) in r.iter_mut().zip(a) { *slot = x.as_f64().context("rect entries must be numbers")? as f32; }
            Ok(Some(r))
        }
        Some(other) => anyhow::bail!("'{key}' must be a rect [x1, y1, x2, y2], got {other}"),
    }
}

impl Parameters {
    /// Vanilla `LuaConverter<PlatformerAStar::Parameters>::to`.
    pub fn from_json(value: &Value) -> Result<Self> {
        if value.is_null() { return Ok(Self::default()); }
        // A given table must have these.
        for key in ["boundBox", "standingBoundBox", "droppingBoundBox", "maxFScore", "maxNodesToSearch"] {
            if value.get(key).is_none_or(Value::is_null) { anyhow::bail!("pathfinding parameters need '{key}'"); }
        }
        Ok(Self {
            max_distance: opt_f32(value, "maxDistance"),
            return_best: value.get("returnBest").and_then(Value::as_bool).unwrap_or(false),
            must_end_on_ground: value.get("mustEndOnGround").and_then(Value::as_bool).unwrap_or(false),
            enable_walk_speed_jumps: value.get("enableWalkSpeedJumps").and_then(Value::as_bool).unwrap_or(false),
            enable_vertical_jump_air_control: value.get("enableVerticalJumpAirControl").and_then(Value::as_bool).unwrap_or(false),
            swim_cost: opt_f32(value, "swimCost"),
            jump_cost: opt_f32(value, "jumpCost"),
            liquid_jump_cost: opt_f32(value, "liquidJumpCost"),
            drop_cost: opt_f32(value, "dropCost"),
            bound_box: opt_rect(value, "boundBox")?,
            standing_bound_box: opt_rect(value, "standingBoundBox")?,
            dropping_bound_box: opt_rect(value, "droppingBoundBox")?,
            small_jump_multiplier: opt_f32(value, "smallJumpMultiplier"),
            jump_drop_x_multiplier: opt_f32(value, "jumpDropXMultiplier"),
            max_f_score: value.get("maxFScore").and_then(Value::as_f64),
            max_nodes_to_search: value.get("maxNodesToSearch").and_then(Value::as_u64).map(|v| v as u32),
            max_landing_velocity: opt_f32(value, "maxLandingVelocity"),
        })
    }
}

/// The `ActorMovementParameters` fields the pathfinder and PathController
/// read, from the merged parameter JSON.
#[derive(Debug, Clone)]
pub struct MovementInputs {
    pub walk_speed: Option<f32>,
    pub run_speed: Option<f32>,
    pub fly_speed: Option<f32>,
    pub air_force: Option<f32>,
    pub liquid_impedance: Option<f32>,
    pub jump_speed: Option<f32>,
    pub gravity_multiplier: Option<f32>,
    pub gravity_enabled: Option<bool>,
    pub mass: Option<f32>,
    pub air_buoyancy: Option<f32>,
    pub minimum_liquid_percentage: Option<f32>,
    pub path_explore_rate: Option<f32>,
    pub standing_poly_box: RectF,
    pub standing_poly: Vec<V>,
}

impl MovementInputs {
    pub fn from_parameters(p: &Value) -> Result<Self> {
        let poly = p.get("standingPoly").and_then(Value::as_array).context("movement parameters have no standingPoly")?
            .iter().map(crate::combat::geometry::vec_from_json).collect::<Result<Vec<_>>>()?;
        let first = poly.first().copied().context("standingPoly is empty")?;
        let mut b = [first.x, first.y, first.x, first.y];
        for q in &poly { b[0] = b[0].min(q.x); b[1] = b[1].min(q.y); b[2] = b[2].max(q.x); b[3] = b[3].max(q.y); }
        Ok(Self {
            walk_speed: opt_f32(p, "walkSpeed"),
            run_speed: opt_f32(p, "runSpeed"),
            fly_speed: opt_f32(p, "flySpeed"),
            air_force: opt_f32(p, "airForce"),
            liquid_impedance: opt_f32(p, "liquidImpedance"),
            jump_speed: p.get("airJumpProfile").and_then(|j| opt_f32(j, "jumpSpeed")),
            gravity_multiplier: opt_f32(p, "gravityMultiplier"),
            gravity_enabled: p.get("gravityEnabled").and_then(Value::as_bool),
            mass: opt_f32(p, "mass"),
            air_buoyancy: opt_f32(p, "airBuoyancy"),
            minimum_liquid_percentage: opt_f32(p, "minimumLiquidPercentage"),
            path_explore_rate: opt_f32(p, "pathExploreRate"),
            standing_poly_box: b,
            standing_poly: poly,
        })
    }
}

// ---------------------------------------------------------------------------
// AStar::Search

#[derive(Debug, Clone, Copy)]
struct Score { g: f64, h: f64, f: f64 }
impl Default for Score { fn default() -> Self { Self { g: f64::MAX, h: 0.0, f: f64::MAX } } }

#[derive(Debug, Clone, Copy)]
struct Scored { score: Score, node: Node }

#[derive(Debug, Clone, Default)]
struct Meta { score: Score, came_from: Option<Edge> }

/// `std::priority_queue<ScoredNode>` with libstdc++'s heap algorithm, so ties
/// pop in the same order as Vanilla.
#[derive(Debug, Default, Clone)]
struct Heap(Vec<Scored>);
impl Heap {
    // comp(a, b) = a < b = a.f > b.f
    fn comp(a: &Scored, b: &Scored) -> bool { a.score.f > b.score.f }
    fn push_from(&mut self, mut hole: usize, top: usize, value: Scored) {
        let v = &mut self.0;
        let mut parent = hole.wrapping_sub(1) / 2;
        while hole > top && Self::comp(&v[parent], &value) {
            v[hole] = v[parent];
            hole = parent;
            parent = hole.wrapping_sub(1) / 2;
        }
        v[hole] = value;
    }
    fn push(&mut self, value: Scored) {
        self.0.push(value);
        let hole = self.0.len() - 1;
        self.push_from(hole, 0, value);
    }
    fn pop(&mut self) -> Option<Scored> {
        let len = self.0.len();
        if len == 0 { return None; }
        if len == 1 { return self.0.pop(); }
        let top_value = self.0[0];
        let value = self.0[len - 1];
        self.0[len - 1] = top_value;
        // __adjust_heap(first, 0, len - 1, value)
        let n = len - 1;
        let mut hole = 0usize;
        let mut second = 0usize;
        while second < (n - 1) / 2 {
            second = 2 * (second + 1);
            if Self::comp(&self.0[second], &self.0[second - 1]) { second -= 1; }
            self.0[hole] = self.0[second];
            hole = second;
        }
        if n % 2 == 0 && n >= 2 && second == (n - 2) / 2 {
            second = 2 * (second + 1);
            self.0[hole] = self.0[second - 1];
            hole = second - 1;
        }
        self.push_from(hole, 0, value);
        self.0.pop()
    }
    fn is_empty(&self) -> bool { self.0.is_empty() }
}

#[derive(Debug, Clone)]
struct Search {
    goal: Node,
    meta: BTreeMap<Node, Meta>,
    open_queue: Heap,
    open_set: BTreeSet<Node>,
    closed_set: BTreeSet<Node>,
    early: Option<Scored>,
    finished: bool,
    result: Option<Vec<Edge>>,
}

// ---------------------------------------------------------------------------
// PlatformerAStar::PathFinder

#[derive(Clone, Copy, PartialEq)]
enum BoundKind { Full, Drop, Stand }

#[derive(Debug, Clone)]
pub struct PathFinder {
    search_from: V,
    search_to: V,
    movement: MovementInputs,
    params: Parameters,
    search: Search,
}

impl PathFinder {
    /// Vanilla `PathFinder::PathFinder` + `initAStar` + `Search::start`.
    pub fn new(world: &mut dyn PathWorld, from: V, to: V, movement: MovementInputs, params: Parameters) -> Result<Self> {
        let mut finder = Self {
            search_from: from, search_to: to, movement, params,
            search: Search { goal: Node { position: v(0.0, 0.0), velocity: None }, meta: BTreeMap::new(), open_queue: Heap::default(),
                open_set: BTreeSet::new(), closed_set: BTreeSet::new(), early: None, finished: false, result: None },
        };
        let start = Node { position: finder.round_to_node(from), velocity: None };
        let goal = Node { position: finder.round_to_node(to), velocity: None };
        finder.search.goal = goal;
        let h = finder.heuristic(world, start.position, goal.position) as f64;
        let score = Score { g: 0.0, h, f: h };
        finder.search.meta.entry(start).or_default().score = score;
        finder.search.open_set.insert(start);
        finder.search.open_queue.push(Scored { score, node: start });
        Ok(finder)
    }

    pub fn result(&self) -> Option<&Vec<Edge>> { self.search.result.as_ref() }

    /// Vanilla `AStar::Search::explore`.
    pub fn explore(&mut self, world: &mut dyn PathWorld, mut max_explore: Option<u32>) -> Result<Option<bool>> {
        if self.search.finished { return Ok(Some(self.search.result.is_some())); }
        let mut neighbors = Vec::new();
        loop {
            let over = self.params.max_nodes_to_search.is_some_and(|max| self.search.closed_set.len() > max as usize);
            if over || (self.search.open_queue.is_empty() && self.search.early.is_none()) {
                self.search.finished = true;
                if self.params.return_best {
                    let mut best_score = f64::MAX;
                    let mut best = None;
                    let closed = self.search.closed_set.iter().copied().collect::<Vec<_>>();
                    for node in closed {
                        let meta = self.search.meta.entry(node).or_default().clone();
                        if let Some(came_from) = meta.came_from {
                            if !self.validate_end(world, &came_from)? { continue; }
                        }
                        if meta.score.h < best_score { best_score = meta.score.h; best = Some(node); }
                    }
                    if let Some(best) = best { self.search.result = Some(self.reconstruct(best)); }
                }
                return Ok(Some(false));
            }
            if let Some(max) = max_explore.as_mut() {
                if *max == 0 { return Ok(None); }
                *max -= 1;
            }
            let current = if let Some(early) = self.search.early.take() {
                early
            } else {
                let scored = self.search.open_queue.pop().context("A* queue underflow")?;
                if !self.search.open_set.remove(&scored.node) { continue; }
                scored
            };
            if self.goal_reached(world, &current.node)? {
                self.search.finished = true;
                self.search.result = Some(self.reconstruct(current.node));
                return Ok(Some(true));
            }
            self.search.closed_set.insert(current.node);
            neighbors.clear();
            self.neighbors_filtered(world, &current.node, &mut neighbors)?;
            for edge in neighbors.iter().copied() {
                if self.search.closed_set.contains(&edge.target) { continue; }
                let new_g = current.score.g + edge.cost as f64;
                let h = self.heuristic(world, edge.target.position, self.search.goal.position) as f64;
                let in_open = self.search.open_set.contains(&edge.target);
                let meta = self.search.meta.entry(edge.target).or_default();
                if !in_open || new_g < meta.score.g {
                    meta.came_from = Some(edge);
                    meta.score.g = new_g;
                    meta.score.h = h;
                    meta.score.f = new_g + h;
                    let score = meta.score;
                    if self.params.max_f_score.is_some_and(|max| score.f > max) { continue; }
                    if score.f <= current.score.f {
                        match self.search.early {
                            None => { self.search.early = Some(Scored { score, node: edge.target }); continue; }
                            Some(early) if early.score.f > score.f => {
                                self.search.open_set.insert(early.node);
                                self.search.open_queue.push(early);
                                self.search.early = Some(Scored { score, node: edge.target });
                                continue;
                            }
                            _ => {}
                        }
                    }
                    self.search.open_set.insert(edge.target);
                    self.search.open_queue.push(Scored { score, node: edge.target });
                }
            }
        }
    }

    fn reconstruct(&mut self, mut current: Node) -> Vec<Edge> {
        let mut path = Vec::new();
        while let Some(meta) = self.search.meta.get(&current) {
            let Some(edge) = meta.came_from else { break };
            path.push(edge);
            current = edge.source;
        }
        path.reverse();
        path
    }

    fn goal_reached(&self, world: &mut dyn PathWorld, node: &Node) -> Result<bool> {
        if self.params.must_end_on_ground && (!self.on_ground(world, node.position, BoundKind::Full)? || node.velocity.is_some()) {
            return Ok(false);
        }
        Ok(self.distance(world, node.position, self.search_to) < NODE_GRANULARITY)
    }

    fn validate_end(&self, world: &mut dyn PathWorld, edge: &Edge) -> Result<bool> {
        if !self.params.must_end_on_ground { return Ok(true); }
        Ok(self.on_ground(world, edge.target.position, BoundKind::Full)? && edge.action != Action::Jump)
    }

    fn neighbors_filtered(&self, world: &mut dyn PathWorld, node: &Node, out: &mut Vec<Edge>) -> Result<()> {
        self.neighbors(world, node, out)?;
        let max = self.params.max_distance.unwrap_or(DEFAULT_MAX_DISTANCE);
        let from = self.search_from;
        let g = world.geometry();
        out.retain(|edge| mag(v(g.diff_f32(edge.source.position.x, from.x), edge.source.position.y - from.y)) <= max);
        Ok(())
    }

    fn heuristic(&self, world: &mut dyn PathWorld, from: V, to: V) -> f32 {
        let g = world.geometry();
        2.0 * (g.diff_f32(from.x, to.x).abs() + (from.y - to.y).abs())
    }

    fn default_edge(&self, world: &mut dyn PathWorld, action: Action, source: Node, target: Node) -> Edge {
        Edge { cost: self.distance(world, source.position, target.position), action, jump_velocity: v(0.0, 0.0), source, target }
    }

    fn neighbors(&self, world: &mut dyn PathWorld, node: &Node, out: &mut Vec<Edge>) -> Result<()> {
        if node.velocity.is_some() {
            self.arc_neighbors(world, node, out)
        } else if self.in_liquid(world, node.position)? {
            self.swimming_neighbors(world, node, out)
        } else if self.acceleration(world, node.position)?.y == 0.0 {
            self.flying_neighbors(world, node, out)
        } else if self.on_ground(world, node.position, BoundKind::Full)? {
            self.walking_neighbors_in_direction(world, node, out, NODE_GRANULARITY)?;
            self.walking_neighbors_in_direction(world, node, out, -NODE_GRANULARITY)?;
            if !self.on_solid_ground(world, node.position)? { self.drop_neighbors(world, node, out)?; }
            self.jumping_neighbors(world, node, out)
        } else {
            self.falling_neighbors(world, node, out)
        }
    }

    fn drop_neighbors(&self, world: &mut dyn PathWorld, node: &Node, out: &mut Vec<Edge>) -> Result<()> {
        let drop_position = add(node.position, v(0.0, -1.0));
        if !self.on_solid_ground(world, drop_position)? {
            let cost = self.params.drop_cost.unwrap_or(DEFAULT_DROP_COST);
            let acc = self.acceleration(world, node.position)?.y;
            let drop_speed = acc * (2.0f64 / acc.abs() as f64).sqrt() as f32;
            out.push(Edge { cost, action: Action::Drop, jump_velocity: v(0.0, 0.0), source: *node,
                target: Node { position: drop_position, velocity: Some(v(0.0, drop_speed)) } });
        }
        Ok(())
    }

    fn walking_neighbors_in_direction(&self, world: &mut dyn PathWorld, node: &Node, out: &mut Vec<Edge>, direction: f32) -> Result<()> {
        let forward = add(node.position, v(direction, 0.0));
        let forward_up = add(node.position, v(direction, 1.0));
        let forward_down = add(node.position, v(direction, -1.0));
        // Slope detection needs CollisionGenerator polygons; whole-tile
        // blocks have no diagonal sides, so both stay false (see module docs).
        let (slope_up, slope_down) = (false, false);
        let mut targets = Vec::new();
        if slope_up && self.on_ground(world, forward_up, BoundKind::Full)? && self.valid_position(world, forward_up, BoundKind::Full)? {
            targets.push(Node { position: forward_up, velocity: None });
        } else if self.valid_position(world, forward, BoundKind::Full)? && self.on_ground(world, forward, BoundKind::Full)? {
            targets.push(Node { position: forward, velocity: None });
        } else if slope_down && self.valid_position(world, forward, BoundKind::Full)? && self.valid_position(world, forward_down, BoundKind::Full)?
            && self.on_ground(world, forward_down, BoundKind::Full)? {
            targets.push(Node { position: forward_down, velocity: None });
        } else if self.valid_position(world, forward, BoundKind::Full)? {
            let bounds = self.movement.standing_poly_box;
            let back = if direction > 0.0 { bounds[0] } else { bounds[2] };
            let mut forward = forward;
            forward.x -= (1.0 - (back.abs() % 1.0)) * direction;
            if let Some(walk) = self.movement.walk_speed {
                targets.push(Node { position: forward, velocity: Some(v(walk.abs().copysign(direction), 0.0)) });
            }
            if let Some(run) = self.movement.run_speed {
                targets.push(Node { position: forward, velocity: Some(v(run.abs().copysign(direction), 0.0)) });
            }
        }
        for target in targets {
            let edge = self.default_edge(world, Action::Walk, *node, target);
            out.push(edge);
        }
        Ok(())
    }

    fn falling_neighbors(&self, world: &mut dyn PathWorld, node: &Node, out: &mut Vec<Edge>) -> Result<()> {
        let position = self.round_to_node(node.position);
        for velocity in self.arc_velocities(0.0) {
            self.simulate_arc(world, Node { position, velocity: Some(velocity) }, &mut |finder, world, target, landed| {
                out.push(finder.default_edge(world, Action::Arc, *node, target));
                if landed { out.push(finder.default_edge(world, Action::Land, target, Node { position: target.position, velocity: None })); }
            })?;
        }
        Ok(())
    }

    fn jumping_neighbors(&self, world: &mut dyn PathWorld, node: &Node, out: &mut Vec<Edge>) -> Result<()> {
        let Some(jump_speed) = self.movement.jump_speed else { return Ok(()) };
        let mut cost = self.params.jump_cost.unwrap_or(DEFAULT_JUMP_COST);
        if self.in_liquid(world, node.position)? { cost = self.params.liquid_jump_cost.unwrap_or(DEFAULT_LIQUID_JUMP_COST); }
        let small = jump_speed * self.params.small_jump_multiplier.unwrap_or(DEFAULT_SMALL_JUMP_MULTIPLIER);
        for velocity in self.arc_velocities(jump_speed).into_iter().chain(self.arc_velocities(small)) {
            out.push(Edge { cost, action: Action::Jump, jump_velocity: velocity, source: *node, target: node.with_velocity(velocity) });
        }
        Ok(())
    }

    fn swimming_neighbors(&self, world: &mut dyn PathWorld, node: &Node, out: &mut Vec<Edge>) -> Result<()> {
        let start = out.len();
        self.flying_neighbors(world, node, out)?;
        let bound = self.bound_box(node.position, BoundKind::Full);
        if self.acceleration(world, node.position)?.y != 0.0 && liquid_level(world, bound)? < 1.0 {
            self.jumping_neighbors(world, node, out)?;
        }
        // Vanilla filters / transforms the whole list (it is empty on entry).
        let mut kept = Vec::new();
        for mut edge in out.drain(start..) {
            if self.in_liquid(world, edge.target.position)? {
                if edge.action == Action::Fly { edge.action = Action::Swim; }
                edge.cost *= self.params.swim_cost.unwrap_or(DEFAULT_SWIM_COST);
                kept.push(edge);
            }
        }
        out.extend(kept);
        Ok(())
    }

    fn flying_neighbors(&self, world: &mut dyn PathWorld, node: &Node, out: &mut Vec<Edge>) -> Result<()> {
        let rounded = self.round_to_node(node.position);
        for dx in -1..2 {
            for dy in -1..2 {
                let position = add(rounded, mul(v(dx as f32, dy as f32), NODE_GRANULARITY));
                if self.valid_position(world, position, BoundKind::Full)? {
                    let edge = self.default_edge(world, Action::Fly, *node, Node { position, velocity: None });
                    out.push(edge);
                }
            }
        }
        Ok(())
    }

    fn arc_neighbors(&self, world: &mut dyn PathWorld, node: &Node, out: &mut Vec<Edge>) -> Result<()> {
        self.simulate_arc(world, *node, &mut |finder, world, target, landed| {
            out.push(finder.default_edge(world, Action::Arc, *node, target));
            if landed { out.push(finder.default_edge(world, Action::Land, target, Node { position: target.position, velocity: None })); }
        })
    }

    /// Vanilla `forEachArcVelocity` order.
    fn arc_velocities(&self, y: f32) -> Vec<V> {
        let mut list = vec![v(0.0, y)];
        if self.params.enable_walk_speed_jumps {
            if let Some(walk) = self.movement.walk_speed { list.push(v(walk, y)); list.push(v(-walk, y)); }
        }
        if let Some(run) = self.movement.run_speed { list.push(v(run, y)); list.push(v(-run, y)); }
        list
    }

    fn acceleration(&self, world: &mut dyn PathWorld, position: V) -> Result<V> {
        let m = &self.movement;
        let mut gravity = world.gravity(position)? * m.gravity_multiplier.unwrap_or(1.0);
        if !m.gravity_enabled.unwrap_or(true) || m.mass.unwrap_or(0.0) == 0.0 { gravity = 0.0; }
        let buoyancy = m.air_buoyancy.unwrap_or(0.0);
        Ok(v(0.0, -gravity * (1.0 - buoyancy)))
    }

    fn simulate_arc_collision(&self, world: &mut dyn PathWorld, mut position: V, velocity: V, dt: f32) -> Result<(V, bool, bool)> {
        let new_position = add(position, mul(velocity, dt));
        if self.valid_position(world, new_position, BoundKind::Full)? {
            return Ok((new_position, false, false));
        }
        let (mut cx, mut cy) = (true, true);
        if self.valid_position(world, v(new_position.x, position.y), BoundKind::Full)? {
            cx = false;
            position.x = new_position.x;
        } else if self.valid_position(world, v(position.x, new_position.y), BoundKind::Stand)? {
            cy = false;
            position.y = new_position.y;
        }
        Ok((position, cx, cy))
    }

    fn simulate_arc(&self, world: &mut dyn PathWorld, node: Node,
        func: &mut dyn FnMut(&PathFinder, &mut dyn PathWorld, Node, bool)) -> Result<()> {
        let mut position = node.position;
        let initial_velocity = node.velocity.context("simulateArc requires a velocity")?;
        let mut velocity = initial_velocity;
        let mut jumping = velocity.y > 0.0;
        let max_landing = self.params.max_landing_velocity.unwrap_or(DEFAULT_MAX_LANDING_VELOCITY);
        let acc = self.acceleration(world, position)?;
        if acc.y == 0.0 { return Ok(()); }
        let start = self.round_to_node(node.position);
        let mut rounded = start;
        while rounded == start {
            let speed = mag(velocity);
            let dt = if speed != 0.0 { SIMULATE_ARC_GRANULARITY / speed }
                else { ((SIMULATE_ARC_GRANULARITY as f64 * 2.0 * acc.y.abs() as f64).sqrt()) as f32 };
            let dt = dt.min(0.2);
            let (p, collided_x, collided_y) = self.simulate_arc_collision(world, position, velocity, dt)?;
            position = p;
            rounded = self.round_to_node(position);
            if collided_y {
                if !jumping {
                    if velocity.y < max_landing { func(self, &mut *world, Node { position: rounded, velocity: Some(velocity) }, true); }
                    return Ok(());
                } else if self.on_ground(world, rounded, BoundKind::Stand)? {
                    func(self, &mut *world, Node { position: rounded, velocity: Some(velocity) }, true);
                    return Ok(());
                }
                velocity.y = 0.0;
            } else if collided_x {
                velocity.x = 0.0;
                if jumping { velocity.y = 0.0; jumping = false; }
            }
            velocity = add(velocity, mul(acc, dt));
            if jumping && velocity.y <= 0.0 {
                let crawl = self.params.jump_drop_x_multiplier.unwrap_or(DEFAULT_JUMP_DROP_X_MULTIPLIER);
                if initial_velocity.x != 0.0 || self.params.enable_vertical_jump_air_control {
                    if let Some(run) = self.movement.run_speed {
                        func(self, &mut *world, Node { position, velocity: Some(v(run.abs().copysign(velocity.x), 0.0)) }, false);
                    }
                    if self.params.enable_walk_speed_jumps {
                        if let Some(walk) = self.movement.walk_speed {
                            func(self, &mut *world, Node { position, velocity: Some(v(walk.abs().copysign(velocity.x), 0.0)) }, false);
                            func(self, &mut *world, Node { position, velocity: Some(v((walk * crawl).abs().copysign(velocity.x), 0.0)) }, false);
                        }
                    }
                }
                if initial_velocity.x == 0.0 { func(self, &mut *world, Node { position, velocity: Some(v(0.0, 0.0)) }, false); }
                return Ok(());
            }
        }
        if !jumping && velocity.y < max_landing
            && (self.on_ground(world, rounded, BoundKind::Stand)? || self.in_liquid(world, rounded)?) {
            func(self, &mut *world, Node { position: rounded, velocity: Some(velocity) }, true);
            return Ok(());
        }
        func(self, &mut *world, Node { position, velocity: Some(velocity) }, false);
        Ok(())
    }

    fn valid_position(&self, world: &mut dyn PathWorld, position: V, kind: BoundKind) -> Result<bool> {
        Ok(!rect_tile_collision(world, integral(self.bound_box(position, kind)), SOLID)?)
    }

    fn on_ground(&self, world: &mut dyn PathWorld, position: V, kind: BoundKind) -> Result<bool> {
        let ground = self.ground_collision_rect(position, kind);
        if rect_tile_collision(world, integral(self.bound_box(position, kind)), DYNAMIC)? {
            return rect_tile_collision(world, ground, FLOOR_ONLY);
        }
        Ok(rect_tile_collision(world, ground, ANY)?
            || rect_tile_collision(world, [ground[0], ground[1] + 1, ground[2], ground[3] + 1], SOLID)?)
    }

    fn on_solid_ground(&self, world: &mut dyn PathWorld, position: V) -> Result<bool> {
        rect_tile_collision(world, self.ground_collision_rect(position, BoundKind::Drop), SOLID)
    }

    fn in_liquid(&self, world: &mut dyn PathWorld, position: V) -> Result<bool> {
        Ok(liquid_level(world, self.bound_box(position, BoundKind::Full))? >= self.movement.minimum_liquid_percentage.unwrap_or(0.5))
    }

    fn bound_box(&self, position: V, kind: BoundKind) -> RectF {
        let b = match kind {
            BoundKind::Drop if self.params.dropping_bound_box.is_some() => self.params.dropping_bound_box.unwrap(),
            BoundKind::Stand if self.params.standing_bound_box.is_some() => self.params.standing_bound_box.unwrap(),
            _ => self.params.bound_box.unwrap_or(self.movement.standing_poly_box),
        };
        let s = BOUND_BOX_ROUNDING_ERROR_SCALING;
        [b[0] * s + position.x, b[1] * s + position.y, b[2] * s + position.x, b[3] * s + position.y]
    }

    fn ground_collision_rect(&self, position: V, kind: BoundKind) -> RectI {
        let b = integral(self.bound_box(position, kind));
        [b[0], b[1] - 1, b[2], b[1]]
    }

    fn round_to_node(&self, position: V) -> V {
        let bottom = self.params.bound_box.unwrap_or(self.movement.standing_poly_box)[1];
        let x = (position.x / NODE_GRANULARITY).round() * NODE_GRANULARITY;
        let y = ((position.y + bottom) / NODE_GRANULARITY).round() * NODE_GRANULARITY - bottom;
        v(x, y)
    }

    fn distance(&self, world: &mut dyn PathWorld, a: V, b: V) -> f32 {
        let g = world.geometry();
        mag(v(g.diff_f32(a.x, b.x), a.y - b.y))
    }
}

/// Synchronous search (Vanilla `World::findPlatformerPath`).
pub fn find_path(world: &mut dyn PathWorld, from: V, to: V, movement: MovementInputs, params: Parameters) -> Result<Option<Vec<Edge>>> {
    let mut finder = PathFinder::new(world, from, to, movement, params)?;
    finder.explore(world, None)?;
    Ok(finder.result().cloned())
}

// ---------------------------------------------------------------------------
// PathController

/// The actor state PathController reads and writes.
pub struct PathActor<'a> {
    pub position: &'a mut V,
    pub velocity: &'a mut V,
    pub on_ground: bool,
    pub liquid_movement: bool,
    pub mass: f32,
    pub base: &'a MovementInputs,
    pub active: &'a MovementInputs,
}

#[derive(Debug, Clone, Default)]
pub struct PathController {
    pub parameters: Parameters,
    start_position: Option<V>,
    target_position: Option<V>,
    control_face: Option<i8>,
    path_finder: Option<Box<PathFinder>>,
    path: Option<Vec<Edge>>,
    edge_index: usize,
    edge_timer: f32,
}

const GROUND: CollisionSet = &[COLLISION_NULL, COLLISION_BLOCK, COLLISION_SLIPPERY, COLLISION_PLATFORM];
const SOLID_CONTROLLER: CollisionSet = &[COLLISION_NULL, COLLISION_BLOCK, COLLISION_SLIPPERY];

impl PathController {
    pub fn reset(&mut self) {
        let parameters = std::mem::take(&mut self.parameters);
        *self = Self { parameters, ..Self::default() };
    }
    pub fn pathfinding(&self) -> bool { self.path.is_none() }
    pub fn target_position(&self) -> Option<V> { self.target_position }
    pub fn facing(&self) -> Option<i8> { self.control_face }
    pub fn cur_action(&self) -> Option<Action> {
        self.path.as_ref().and_then(|path| path.get(self.edge_index)).map(|edge| edge.action)
    }

    /// Vanilla `PathController::findPath`.
    pub fn find_path(&mut self, world: &mut dyn PathWorld, actor: &mut PathActor, target: V) -> Result<Option<bool>> {
        let g = world.geometry();
        let diff = |a: V, b: V| mag(v(g.diff_f32(a.x, b.x), a.y - b.y));
        let finished_with_new_target = match (self.path.as_ref(), self.target_position) {
            (Some(path), Some(current)) => self.edge_index == path.len() && diff(current, target) > 0.001,
            _ => false,
        };
        if finished_with_new_target {
            self.reset();
            self.target_position = Some(target);
        }
        if self.target_position.is_none() || (self.path.is_none() && self.path_finder.is_none())
            || self.target_position.is_some_and(|current| diff(current, target) > 2.0) {
            let mut grounded = actor.on_ground;
            if self.path.is_some() { grounded = self.on_ground(world, actor, *actor.position, GROUND)?; }
            if actor.base.gravity_enabled.unwrap_or(true) && !grounded && !actor.liquid_movement {
                return Ok(None);
            }
            self.start_position = Some(*actor.position);
            self.target_position = Some(target);
            self.path_finder = Some(Box::new(PathFinder::new(world, *actor.position, target, actor.base.clone(), self.parameters.clone())?));
        }
        if self.path_finder.is_none() && self.path.as_ref().is_some_and(|path| self.edge_index == path.len()) {
            return Ok(Some(true));
        }
        let rate = actor.base.path_explore_rate.unwrap_or(100.0).max(0.0) as u32;
        let Some(finder) = self.path_finder.as_mut() else { return Ok(None) };
        let Some(found) = finder.explore(world, Some(rate))? else { return Ok(None) };
        let finder = self.path_finder.take().context("path finder disappeared")?;
        if !found {
            self.reset();
            return Ok(Some(false));
        }
        let mut path = finder.result().cloned().unwrap_or_default();
        let mut new_edge_timer = 0.0f32;
        let mut new_edge_index = 0usize;
        let mut merged = false;
        if let Some(current) = self.path.as_ref().filter(|_| !path.is_empty()) {
            if !current.is_empty() {
                let cur = current[self.edge_index.min(current.len() - 1)];
                // Vanilla compares edge.target.position with itself (always true).
                for (i, edge) in path.iter().enumerate() {
                    if cur.action == edge.action && cur.source.position == edge.source.position {
                        new_edge_timer = self.edge_timer;
                        new_edge_index = i;
                        merged = true;
                        break;
                    }
                }
            }
            if !merged {
                let start = path[0];
                // Vanilla increments i twice per iteration here.
                let mut i = self.edge_index;
                while i < current.len() {
                    if current[i].target.position == start.source.position {
                        let mut spliced = current[..i + 1].to_vec();
                        spliced.extend(path.iter().copied());
                        path = spliced;
                        new_edge_timer = self.edge_timer;
                        new_edge_index = self.edge_index;
                        merged = true;
                        break;
                    }
                    i += 2;
                }
            }
        }
        if !merged && Some(*actor.position) != self.start_position {
            let start_position = self.start_position.context("path start position")?;
            let mut bridge = PathFinder::new(world, *actor.position, start_position, actor.base.clone(), self.parameters.clone())?;
            match bridge.explore(world, Some(rate))? {
                Some(true) => {
                    let mut bridged = bridge.result().cloned().unwrap_or_default();
                    bridged.extend(path);
                    path = bridged;
                }
                _ => { self.reset(); return Ok(None); }
            }
        }
        if let Some(first) = path.first().copied() {
            if !self.validate_edge(world, actor, &first)? { self.reset(); return Ok(Some(false)); }
        }
        self.edge_timer = new_edge_timer;
        self.edge_index = new_edge_index;
        let empty = path.is_empty();
        self.path = Some(path);
        if empty { return Ok(Some(true)); }
        Ok(None)
    }

    /// Vanilla `PathController::move` (speedModifier 1, jumping never
    /// suppressed: Flux has no ActorMovementModifiers yet).
    pub fn move_on_path(&mut self, world: &mut dyn PathWorld, actor: &mut PathActor, run: bool, dt: f32) -> Result<Option<bool>> {
        if self.path_finder.is_some() {
            if let Some(target) = self.target_position { self.find_path(world, actor, target)?; }
        }
        if self.path.is_none() { return Ok(None); }
        self.control_face = None;
        let g = world.geometry();
        loop {
            let path = self.path.as_ref().context("path")?;
            if self.edge_index >= path.len() { break; }
            let edge = path[self.edge_index];
            let delta = v(g.diff_f32(edge.target.position.x, edge.source.position.x), edge.target.position.y - edge.source.position.y);
            let (mut source_velocity, mut target_velocity) = (v(0.0, 0.0), v(0.0, 0.0));
            let p = actor.active;
            match edge.action {
                Action::Arc => {
                    source_velocity = edge.source.velocity.unwrap_or(v(0.0, 0.0));
                    target_velocity = edge.target.velocity.unwrap_or(v(0.0, 0.0));
                }
                Action::Drop => target_velocity = edge.target.velocity.unwrap_or(v(0.0, 0.0)),
                Action::Fly => {
                    let angle_factor = { let a = normalized(*actor.velocity); let b = normalized(delta); a.x * b.x + a.y * b.y };
                    let speed_along = angle_factor * mag(*actor.velocity);
                    let acc = p.air_force.unwrap_or(0.0) / actor.mass;
                    source_velocity = mul(normalized(delta), p.fly_speed.unwrap_or(0.0).min(speed_along + acc * crate::game::time::WORLD_TIMESTEP));
                    target_velocity = source_velocity;
                }
                Action::Swim => {
                    source_velocity = mul(normalized(delta), p.fly_speed.unwrap_or(0.0) * (1.0 - p.liquid_impedance.unwrap_or(0.0)));
                    target_velocity = source_velocity;
                }
                Action::Walk => {
                    source_velocity = mul(normalized(delta), if run { p.run_speed.unwrap_or(0.0) } else { p.walk_speed.unwrap_or(0.0) });
                    target_velocity = source_velocity;
                }
                Action::Jump | Action::Land => {}
            }
            let average = mul(add(source_velocity, target_velocity), 0.5);
            let average_speed = mag(average);
            let edge_time = if average_speed > 0.0 { mag(delta) / average_speed } else { 0.2 };
            let progress = self.edge_timer / edge_time;
            if progress > 1.0 {
                self.edge_timer -= edge_time;
                self.edge_index += 1;
                let next = self.path.as_ref().and_then(|path| path.get(self.edge_index)).copied();
                if let Some(next) = next {
                    if !self.validate_edge(world, actor, &next)? { self.reset(); return Ok(None); }
                }
                continue;
            }
            let current = add(source_velocity, mul(sub(target_velocity, source_velocity), progress));
            *actor.velocity = current;
            *actor.position = add(edge.source.position, mul(mul(add(current, source_velocity), 0.5), self.edge_timer));
            if delta.x > 0.0 { self.control_face = Some(1); } else if delta.x < 0.0 { self.control_face = Some(-1); }
            self.edge_timer += dt;
            return Ok(None);
        }
        if let Some(last) = self.path.as_ref().and_then(|path| path.last()).copied() {
            *actor.position = last.target.position;
            *actor.velocity = v(0.0, 0.0);
        }
        Ok(if self.path_finder.is_some() { None } else { Some(true) })
    }

    /// Vanilla `PathController::validateEdge` (no doors / moving collisions yet).
    fn validate_edge(&self, world: &mut dyn PathWorld, actor: &PathActor, edge: &Edge) -> Result<bool> {
        let poly = actor.base.standing_poly.iter().map(|p| add(*p, edge.target.position)).collect::<Vec<_>>();
        if poly_collision(world, &poly)? { return Ok(false); }
        let in_liquid = |world: &mut dyn PathWorld, position: V| -> Result<bool> {
            let b = actor.base.standing_poly_box;
            let bounds = [b[0] + position.x, b[1] + position.y, b[2] + position.x, b[3] + position.y];
            Ok(liquid_level(world, bounds)? >= actor.base.minimum_liquid_percentage.unwrap_or(1.0))
        };
        Ok(match edge.action {
            Action::Walk => self.on_ground(world, actor, edge.source.position, GROUND)?,
            Action::Swim => in_liquid(&mut *world, edge.target.position)?,
            Action::Land => self.on_ground(world, actor, edge.target.position, GROUND)? || in_liquid(&mut *world, edge.target.position)?,
            Action::Drop => self.on_ground(world, actor, edge.source.position, GROUND)?
                && !self.on_ground(world, actor, edge.source.position, SOLID_CONTROLLER)?,
            _ => true,
        })
    }

    /// Vanilla `PathController::onGround`.
    fn on_ground(&self, world: &mut dyn PathWorld, actor: &PathActor, position: V, set: CollisionSet) -> Result<bool> {
        let b = actor.base.standing_poly_box;
        let bounds = integral([b[0] + position.x, b[1] + position.y, b[2] + position.x, b[3] + position.y]);
        rect_tile_collision(world, [bounds[0], bounds[1] - 1, bounds[2], bounds[1]], set)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Flat;
    impl PathWorld for Flat {
        fn geometry(&self) -> WorldGeometry { WorldGeometry::new(1000, 1000) }
        fn tile(&mut self, _x: i32, y: i32) -> Result<(u8, Option<(u8, f32)>)> { Ok((if y < 10 { COLLISION_BLOCK } else { 1 }, None)) }
        fn gravity(&mut self, _p: V) -> Result<f32> { Ok(80.0) }
    }
    /// WorldCallbacks::resolvePolyCollision: a box sunk 0.5 into flat ground
    /// is pushed straight up; one too deep for the limit is not resolved.
    #[test]
    fn resolve_poly_collision_pushes_out_of_ground() {
        use crate::entity::physics::CollisionKind;
        let set = crate::entity::physics::CollisionSet::of(&[CollisionKind::Block, CollisionKind::Dynamic, CollisionKind::Slippery]);
        let poly = [v(-0.5, -0.5), v(0.5, -0.5), v(0.5, 0.5), v(-0.5, 0.5)];
        let resolved = resolve_poly_collision(&mut Flat, &poly, v(100.0, 10.0), 2.0, set).unwrap().unwrap();
        assert!((resolved.x - 100.0).abs() < 1e-4 && (resolved.y - 10.5).abs() < 1e-4, "{resolved:?}");
        assert_eq!(resolve_poly_collision(&mut Flat, &poly, v(100.0, 11.0), 2.0, set).unwrap().map(|p| (p.x, p.y)), Some((100.0, 11.0)));
        assert!(resolve_poly_collision(&mut Flat, &poly, v(100.0, 5.0), 1.0, set).unwrap().is_none());
    }
    #[test]
    fn walks_along_flat_ground() {
        let movement = MovementInputs::from_parameters(&json!({
            "standingPoly": [[-0.5, -1.0], [0.5, -1.0], [0.5, 1.0], [-0.5, 1.0]],
            "walkSpeed": 8.0, "runSpeed": 14.0, "mass": 1.0, "airJumpProfile": {"jumpSpeed": 20.0}})).unwrap();
        let path = find_path(&mut Flat, v(100.0, 11.0), v(105.0, 11.0), movement, Parameters::default()).unwrap().unwrap();
        assert!(!path.is_empty());
        assert!(path.iter().all(|edge| edge.action == Action::Walk));
        let mut heap = Heap::default();
        for f in [5.0, 1.0, 3.0, 1.0, 4.0] {
            heap.push(Scored { score: Score { g: 0.0, h: 0.0, f }, node: Node { position: v(f as f32, 0.0), velocity: None } });
        }
        let order = std::iter::from_fn(|| heap.pop()).map(|s| s.score.f).collect::<Vec<_>>();
        assert_eq!(order, vec![1.0, 1.0, 3.0, 4.0, 5.0]);
    }
}
