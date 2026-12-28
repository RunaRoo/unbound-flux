//! Canonical Starbound Lua implementation.
//!
//! `gameplay` contains runtime/context ownership required by stock Vanilla
//! gameplay. The modules at this level define the Starbound-visible API surface
//! and semantics used by stock assets and Vanilla-style mods alike.
//!
//! Content mods use this same Vanilla-first runtime and API implementation.
//! OpenStarbound/xStarbound compatibility is represented by `dialect` contracts
//! layered over the Vanilla baseline; there is no separate mod VM/runtime.
//!
//! Flux server plugins are deliberately separate in `crate::plugin` and never
//! share Starbound gameplay Lua states or public namespaces.

pub mod api;
pub mod convert;
pub mod gameplay;
pub mod guard;
pub mod api_inventory;
pub mod base;
pub mod dialect;
pub mod dialect_manifest;
pub mod manifest;
pub mod name_generator;
pub mod compat;
pub mod require;

#[cfg(feature = "cpplua")]
pub mod json;
#[cfg(feature = "cpplua")]
pub mod root;
#[cfg(feature = "cpplua")]
pub mod utility;

pub mod host;

#[cfg(feature = "rustlua")]
pub mod luars;
#[cfg(feature = "rustlua")]
pub mod luars_bridge;
