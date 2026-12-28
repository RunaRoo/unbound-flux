//! W2 Rust-owned World state, compact tile sectors and persistence.
//!
//! W1 deterministic state and W2 storage are owned by the same `WorldActor`.
//! Each World has exactly one backend; there is no shadow mode, dual execution,
//! or mutable World-state lock exposed outside the actor.

pub mod cache;
pub mod celestial;
pub mod instances;
pub mod ships;
pub mod ship_chunks;
mod vanilla_worlds;
pub mod repository;
pub mod sector;
pub mod service;
pub mod types;
pub mod validate;

pub use sector::DenseTile;
pub use service::{
    canonical_world_key, RustWorldClientSnapshot, W2Services, WorldPacketBroadcast,
};
#[allow(unused_imports)]
pub use types::{
    ProtectionMutationResult, TileProtectionInfo, WorldBackend, WorldInfo,
    WorldPerformanceStats, WorldPhaseStats, WorldStats, WorldStorageStats, WorldTopology, WeatherState,
};
pub use validate::validate;
