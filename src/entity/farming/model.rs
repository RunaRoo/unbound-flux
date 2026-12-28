//! Persistent and transient state for Vanilla `FarmableObject` behavior.

use crate::entity::object_runtime::ObjectAnchor;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FarmStage {
    pub duration: [f64; 2],
    pub alts: u32,
    #[serde(default)]
    pub tree: bool,
    pub harvest_pool: Option<Arc<str>>,
    pub reset_to_stage: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FarmableState {
    /// Config-derived fields are rebuilt from the current `.object` asset on
    /// load, matching `FarmableObject` construction before `readStoredData`.
    #[serde(skip, default)]
    pub stages: Vec<FarmStage>,
    pub stage: usize,
    pub stage_alt: i32,
    pub stage_enter_time: f64,
    pub next_stage_time: f64,
    #[serde(skip, default)]
    pub final_stage: bool,
    #[serde(skip, default)]
    pub consume_soil_moisture: bool,
    #[serde(skip, default)]
    pub min_immersion: f32,
    #[serde(skip, default)]
    pub max_immersion: f32,
    #[serde(skip, default)]
    pub immersion_samples: Vec<f32>,
    #[serde(skip, default)]
    pub immersion_index: usize,
    /// Remaining GameTimer time before the next SlidingWindow sample. The
    /// SlidingWindow itself is transient in Vanilla and resets after reload.
    #[serde(skip, default)]
    pub immersion_timer: f32,
    #[serde(skip, default)]
    pub tree_stem_name: Option<Arc<str>>,
    #[serde(skip, default)]
    pub tree_stem_hue_shift: f32,
    #[serde(skip, default)]
    pub tree_foliage_name: Option<Arc<str>>,
    #[serde(skip, default)]
    pub tree_foliage_hue_shift: f32,
}

#[derive(Debug, Clone)]
pub struct FarmableAdvanceCandidate {
    pub object_id: u64,
    pub position: [i32; 2],
    pub anchors: Vec<ObjectAnchor>,
    pub consume_soil_moisture: bool,
}

#[derive(Debug, Clone)]
pub struct FarmableTreeTransition {
    pub object_id: u64,
    pub position: [i32; 2],
    pub stem_name: Arc<str>,
    pub stem_hue_shift: f32,
    pub foliage_name: Arc<str>,
    pub foliage_hue_shift: f32,
}

#[derive(Debug, Clone)]
pub struct PendingFarmableTree {
    pub transition: FarmableTreeTransition,
    pub seed: u64,
    /// Vanilla uses `world()->timer(2, ...)` before adding the Plant.
    pub due_world_step: u64,
}

