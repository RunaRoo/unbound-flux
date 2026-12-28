//! Starbound gameplay Lua runtime.
//!
//! This module is deliberately separate from `crate::plugin`. Gameplay scripts use
//! Starbound-compatible lifecycle/API contracts; server plugins use Flux's
//! administrative Plugin API and never share Lua states with gameplay scripts.
//!
//! The gameplay Lua API depends on Rust-facing service traits (`host`) rather than
//! Vanilla classes. Native adapters and future Rust World/Universe
//! implementations therefore plug into the same stable API surface.

pub mod context;
pub mod host;
pub mod report;
pub mod runtime;
pub mod types;
