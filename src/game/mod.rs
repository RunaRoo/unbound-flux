//! Rust-owned game-domain types shared by World, network, ModAPI, tests, and Magma.
//!
//! W0 deliberately contains no gameplay simulation.  It freezes observable
//! Starbound 1.4.4 contracts and provides checked conversion at the native
//! compatibility boundary.

pub mod celestial;
pub mod cpp_sort;
pub mod ids;
pub mod math;
pub mod time;
pub mod tutorial;
pub mod world_id;

#[allow(unused_imports)]
pub use celestial::{CelestialCoordinate, UniverseCoord, UNIVERSE_COORD_BITS};
#[allow(unused_imports)]
pub use ids::{ClientId, DungeonId, EntityId, WorldStep};
#[allow(unused_imports)]
pub use math::{SectorPos, TilePos, Vec2, Vec3, WorldGeometry, WORLD_SECTOR_SIZE};
#[allow(unused_imports)]
pub use time::{SimulationClock, SYSTEM_WORLD_TIMESTEP, WORLD_TIMESTEP};
pub use world_id::{InstanceWorldId, WorldId};
