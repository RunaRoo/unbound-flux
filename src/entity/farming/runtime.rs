//! Pure FarmableObject lifecycle helpers translated from FarmableObject.

use super::{FarmStage, FarmableState};
use anyhow::{bail, Context, Result};
use crate::worldgen::random;
use std::{collections::BTreeMap, sync::Arc};

/// Advance the SlidingWindow GameTimer without performing a World liquid query.
/// This mirrors `m_immersion.update(bind(&Object::liquidFillLevel, this))`: the
/// callback is invoked only when `wrapTick()` returns true.
pub fn immersion_sample_due(state: &mut FarmableState, dt: f32, interval: f32) -> Result<bool> {
    if !dt.is_finite() || dt < 0.0 { bail!("FarmableObject immersion dt must be finite and non-negative"); }
    if !interval.is_finite() || interval <= 0.0 { bail!("FarmableObject immersion interval must be finite and positive"); }
    state.immersion_timer = (state.immersion_timer - dt).max(0.0);
    if state.immersion_timer > 0.0 { return Ok(false); }
    state.immersion_timer = interval;
    Ok(true)
}

pub fn record_immersion_sample(state: &mut FarmableState, fill_level: f32) -> Result<bool> {
    if !fill_level.is_finite() || fill_level < 0.0 { bail!("FarmableObject liquid fill level must be finite and non-negative"); }
    if state.immersion_samples.is_empty() { bail!("FarmableObject immersion window has zero resolution"); }
    state.immersion_index = (state.immersion_index + 1) % state.immersion_samples.len();
    state.immersion_samples[state.immersion_index] = fill_level;
    let average = state.immersion_samples.iter().copied().sum::<f32>() / state.immersion_samples.len() as f32;
    Ok(average > state.max_immersion || average < state.min_immersion)
}

/// `Random::randf(min, max)` used by `FarmableObject::enterStage`.
pub fn random_stage_duration(range: [f64; 2]) -> f64 {
    if range[0] == range[1] { return range[0]; }
    range[0] + (range[1] - range[0]) * random::process_f64()
}

/// `Random::randInt(alts - 1)` used by `FarmableObject::enterStage`.
pub fn random_alt(alts: u32) -> i32 {
    random::process_index(alts as usize).unwrap_or(0) as i32
}

pub fn enter_stage(
    state: &mut FarmableState,
    _object_id: u64,
    _revision: u64,
    new_stage: usize,
    epoch_time: f64,
    reset_clock: bool,
    image_keys: &mut BTreeMap<Arc<str>, Arc<str>>,
) -> Result<bool> {
    if state.stages.is_empty() { bail!("FarmableObject has no stages"); }
    if !epoch_time.is_finite() { bail!("FarmableObject epoch time must be finite"); }
    let new_stage = new_stage.min(state.stages.len() - 1);
    let previous_stage = state.stage;
    let previous_alts = state.stages.get(previous_stage).context("FarmableObject previous stage disappeared")?.alts;
    let next_alts = state.stages.get(new_stage).context("FarmableObject target stage disappeared")?.alts;

    state.final_stage = new_stage == state.stages.len() - 1;
    if !state.final_stage {
        if reset_clock || state.stage_enter_time == 0.0 {
            state.stage_enter_time = epoch_time;
            state.next_stage_time = epoch_time;
        } else {
            state.stage_enter_time = state.next_stage_time;
        }
        let duration = random_stage_duration(state.stages[new_stage].duration);
        state.next_stage_time += duration;
    }

    // Vanilla preserves the alt when adjacent stages expose the same count.
    if state.stage_alt == -1 || next_alts != previous_alts {
        state.stage_alt = random_alt(next_alts);
    }
    state.stage = new_stage;
    image_keys.insert(Arc::from("stage"), Arc::from(state.stage.to_string()));
    image_keys.insert(Arc::from("alt"), Arc::from(state.stage_alt.to_string()));
    Ok(state.stages[new_stage].harvest_pool.is_some())
}

pub fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

pub fn validate_stages(stages: &[FarmStage]) -> Result<()> {
    if stages.is_empty() { bail!("FarmableObject stages cannot be empty"); }
    for (index, stage) in stages.iter().enumerate() {
        if stage.alts == 0 { bail!("FarmableObject stages[{index}].alts must be positive"); }
        if !stage.duration[0].is_finite() || !stage.duration[1].is_finite()
            || stage.duration[0] < 0.0 || stage.duration[1] < stage.duration[0]
        {
            bail!("FarmableObject stages[{index}].duration must be a finite ordered non-negative range");
        }
        // FarmableObject::enterStage clamps resetToStage into the valid range.
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn farmable() -> FarmableState {
        FarmableState {
            stages: vec![
                FarmStage { duration: [10.0, 10.0], alts: 2, tree: false, harvest_pool: None, reset_to_stage: None },
                FarmStage { duration: [10.0, 10.0], alts: 2, tree: false, harvest_pool: Some(Arc::from("crop")), reset_to_stage: Some(0) },
            ],
            stage: 0,
            stage_alt: -1,
            stage_enter_time: 0.0,
            next_stage_time: 0.0,
            final_stage: false,
            consume_soil_moisture: true,
            min_immersion: 0.0,
            max_immersion: 2.0,
            immersion_samples: vec![1.0; 4],
            immersion_index: 0,
            immersion_timer: 0.25,
            tree_stem_name: None,
            tree_stem_hue_shift: 0.0,
            tree_foliage_name: None,
            tree_foliage_hue_shift: 0.0,
        }
    }

    #[test]
    fn immersion_sampling_is_lazy_like_sliding_window() {
        let mut state = farmable();
        assert!(!immersion_sample_due(&mut state, 0.125, 0.25).unwrap());
        assert!(!immersion_sample_due(&mut state, 0.0625, 0.25).unwrap());
        assert!(immersion_sample_due(&mut state, 0.0625, 0.25).unwrap());
        assert_eq!(state.immersion_timer, 0.25);
    }

    #[test]
    fn adjacent_equal_alt_counts_preserve_variant() {
        let mut state = farmable();
        let mut keys = BTreeMap::new();
        enter_stage(&mut state, 5, 0, 0, 100.0, true, &mut keys).unwrap();
        let alt = state.stage_alt;
        enter_stage(&mut state, 5, 0, 1, 110.0, false, &mut keys).unwrap();
        assert_eq!(state.stage_alt, alt);
        assert!(keys.contains_key("stage"));
        assert!(keys.contains_key("alt"));
    }
}
