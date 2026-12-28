//! `PhysicsMovingCollision` and the World's `query<PhysicsEntity>` view of
//! them: collision polygons that PhysicsEntities (Vehicles) carry around,
//! which other movement controllers collide with and ride on.
//!
//! Vanilla queries the live entities while it updates them one by one, so
//! an entity updated after a Vehicle sees where the Vehicle moved this tick.
//! The World owner mirrors that: it publishes every Vehicle's collisions
//! before the entity pass and republishes one right after it updates.

use super::collision::CollisionKind;
use super::force_regions::{read_filter, CategoryFilter};
use super::poly::{PolyF, RectF, V2};
use anyhow::{Context, Result};
use serde_json::Value as JsonValue;
use std::cell::RefCell;
use std::collections::BTreeMap;

/// `MovingCollisionId`: the PhysicsEntity and the index of the collision.
pub type MovingCollisionId = (i32, usize);

/// `PhysicsMovingCollision`.
#[derive(Debug, Clone, PartialEq)]
pub struct PhysicsMovingCollision {
    pub position: V2,
    pub collision: PolyF,
    pub collision_kind: CollisionKind,
    pub category_filter: CategoryFilter,
}

impl PhysicsMovingCollision {
    /// `PhysicsMovingCollision::fromJson`.
    pub fn from_json(json: &JsonValue) -> Result<Self> {
        let position = match json.get("position").filter(|v| !v.is_null()) {
            Some(value) => super::poly::v2_from_json(value, "position")?,
            None => [0.0, 0.0],
        };
        let collision = PolyF::from_json(json.get("collision").context("moving collision requires 'collision'")?, "collision")?;
        let kind = json.get("collisionKind").and_then(JsonValue::as_str).unwrap_or("block");
        Ok(Self {
            position,
            collision,
            collision_kind: CollisionKind::parse(kind)?,
            category_filter: read_filter(json)?,
        })
    }

    /// The collision polygon in world space.
    pub fn world_poly(&self) -> PolyF {
        self.collision.translated(self.position)
    }
}

thread_local! {
    /// Per PhysicsEntity: `movingCollision(i)` for every index (None when
    /// that collision is disabled), for the World ticking on this thread.
    static WORLD_MOVING_COLLISIONS: RefCell<BTreeMap<i32, Vec<Option<PhysicsMovingCollision>>>> =
        RefCell::new(BTreeMap::new());
}

/// Replace every published collision (start of the entity pass).
pub fn publish_all(entries: BTreeMap<i32, Vec<Option<PhysicsMovingCollision>>>) {
    WORLD_MOVING_COLLISIONS.with(|m| *m.borrow_mut() = entries);
}

/// Republish one PhysicsEntity after it moved (empty removes it).
pub fn publish_entity(entity: i32, collisions: Vec<Option<PhysicsMovingCollision>>) {
    WORLD_MOVING_COLLISIONS.with(|m| {
        let mut m = m.borrow_mut();
        if collisions.is_empty() { m.remove(&entity); } else { m.insert(entity, collisions); }
    });
}

/// `world()->get<PhysicsEntity>(id)->movingCollision(index)`.
pub fn get(id: MovingCollisionId) -> Option<PhysicsMovingCollision> {
    WORLD_MOVING_COLLISIONS.with(|m| m.borrow().get(&id.0).and_then(|list| list.get(id.1)).cloned().flatten())
}

/// `MovementController::forEachMovingCollision`: every enabled collision
/// passing the category filter, translated to the image nearest to
/// `region.min` (`nearest_x`), whose bounds intersect the region.
pub fn for_each(
    region: &RectF,
    ignore: Option<i32>,
    categories: &[String],
    nearest_x: impl Fn(f32) -> f32,
    mut callback: impl FnMut(MovingCollisionId, &PhysicsMovingCollision, PolyF, RectF),
) {
    WORLD_MOVING_COLLISIONS.with(|m| {
        for (&entity, list) in m.borrow().iter() {
            if ignore == Some(entity) { continue; }
            for (index, collision) in list.iter().enumerate() {
                let Some(collision) = collision else { continue; };
                if !collision.category_filter.check(categories) { continue; }
                let position = [nearest_x(collision.position[0]), collision.position[1]];
                let poly = collision.collision.translated(position);
                let bounds = poly.bound_box();
                if region.intersects(&bounds, true) {
                    callback((entity, index), collision, poly, bounds);
                }
            }
        }
    });
}
