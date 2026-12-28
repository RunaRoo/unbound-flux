//! Server-owned entity decision systems.
//!
//! This module is intentionally separate from `llm_interface`: entity AI is
//! deterministic gameplay simulation, while the LLM interface is an external
//! observation/action boundary.

pub mod brain;
pub mod path;
pub mod visibility;

#[allow(unused_imports)]
pub use brain::{AiIntent, AiTarget, BrainKind, BrainProfile, BrainState, EntityBrain};
#[allow(unused_imports)]
pub use path::{find_platform_path, NavigationGrid, PlatformAction, PlatformPath, PlatformPathConfig};
pub use visibility::{line_of_sight, VisibilityGrid};
