//! Authoritative crop/FarmableObject lifecycle.
//!
//! Kept under `entity/farming` so farming behavior is no longer an Item-layer
//! special case.  ObjectItem placement creates the Object, while this module
//! owns stages, moisture/immersion timing, harvesting and tree transitions.

mod config;
mod model;
mod runtime;

pub use config::{compile_farmable_state, FarmableConfigSpec};
pub use model::{
    FarmStage, FarmableAdvanceCandidate, FarmableState,
    FarmableTreeTransition, PendingFarmableTree,
};
pub use runtime::{
    enter_stage, immersion_sample_due, random_alt, random_stage_duration,
    record_immersion_sample, splitmix64, validate_stages,
};
