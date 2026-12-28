//! Backend-neutral scripting primitives.
//!
//! The Starbound gameplay Lua API and the server Plugin API are separate runtimes. This
//! module contains only execution/value machinery that may be reused without
//! sharing states, globals, lifecycle, storage, or public API namespaces.

pub mod backend;
pub mod engine;
pub mod value;
