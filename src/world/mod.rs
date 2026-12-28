//! Rust World rewrite.
//!
//! W0 owns compatibility types and native differential fixtures. W1 owns the
//! asset database and deterministic kernel. W2 places that kernel, compact
//! sectors, persistence and telemetry behind one actor-owned state machine.
//! Rust owns the normal playable World and session routes. Native code is an
//! optional reference/legacy module and is absent from the default build graph.

pub mod actor;
pub mod provider;
pub mod client_state;
pub mod tile_protocol;
pub mod tick_scheduler;
pub mod tick_trace;
pub mod tile_modification;
pub mod tile_rules;
pub mod vanilla_storage;
pub mod tile_damage_runtime;
pub mod cellular_light;
pub mod falling_blocks;
pub mod kernel;
pub mod liquid;
pub mod loaded_area;
pub mod metrics;
pub mod mod_api;
pub mod runtime;
pub mod sky;
pub mod w1;
pub mod w2;
pub mod weather;
pub mod wiring;

pub mod packed;
pub mod writeback;

pub mod player_combat;

pub mod player_lifecycle;
