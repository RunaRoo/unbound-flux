//! World-owned Starbound gameplay Lua execution.
//!
//! This module is the single Rust execution point for authoritative gameplay
//! Lua.  It owns scheduling, context isolation, callback ownership and the two
//! shared per-World VM lanes.  `starbound_lua` remains the low-level audited API
//! contract/base compatibility layer; server plugins remain separate in
//! `crate::plugin`, and original Object Lua is in `world_runtime::object`.

pub mod ownership;
mod signatures;
pub mod types;
pub mod world_runtime;

pub use types::{CallbackOwner, EntityScriptSpec, GameplayLuaLane, GameplayTileView, DungeonChange, ScriptedSpawn, GameplayWorldSnapshot, GameplayEntitySnapshot, GameplayEntityExtra};
pub use world_runtime::{LentObject, ObjectFrameLender, WorldGameplayLuaFactory, WorldGameplayLuaRuntime};
