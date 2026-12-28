//! Vanilla physics, ported line by line: `CollisionBlock` /
//! `CollisionGenerator` (tile cells -> smoothed collision polygons),
//! `MovementController` and `ActorMovementController`.
//!
//! Everything here is data-driven: tile collision kinds come from material
//! assets, movement parameters from `/default_movement.config`,
//! `/default_actor_movement.config`, entity configs and Lua
//! `controlParameters` / `controlModifiers` (status effects included). No
//! entity or material is special-cased; mods change behaviour through the
//! same data and scripts.

pub mod actor_movement;
pub mod collision;
pub mod force_regions;
pub mod movement_controller;
pub mod moving_collisions;
pub mod poly;

#[allow(unused_imports)]
pub use actor_movement::{ActorControls, EntityAnchor, ActorJumpProfile, ActorMovementController, ActorMovementModifiers, ActorMovementParameters, GameTimer, PathMove};
#[allow(unused_imports)]
pub use collision::{CollisionBlock, CollisionGenerator, CollisionKind, CollisionSet, BLOCK_COLLISION_SET, DEFAULT_COLLISION_SET};
#[allow(unused_imports)]
pub use movement_controller::{MovementController, MovementParameters, PhysicsScratch, PhysicsWorld, line_collision, poly_collision};
#[allow(unused_imports)]
pub use poly::{PolyF, RectF, RectI, V2};
