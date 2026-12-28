//! Asset/config compilation for `FarmableObject` crop state.
//!
//! The Item layer is responsible for resolving Starbound instance parameters;
//! once resolved, Farmable-specific stage semantics live here with the rest of
//! the entity runtime.

use super::{validate_stages, FarmStage, FarmableState};
use anyhow::{bail, Context, Result};
use serde_json::Value as JsonValue;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct FarmableConfigSpec {
    pub stages: JsonValue,
    pub starting_stage: i64,
    pub consume_soil_moisture: bool,
    pub min_immersion: f32,
    pub max_immersion: f32,
    pub tree_stem_name: Option<Arc<str>>,
    pub tree_stem_hue_shift: f32,
    pub tree_foliage_name: Option<Arc<str>>,
    pub tree_foliage_hue_shift: f32,
}

pub fn compile_farmable_state(
    spec: FarmableConfigSpec,
    immersion_resolution: usize,
    immersion_sample_interval: f32,
) -> Result<FarmableState> {
    if immersion_resolution == 0 { bail!("FarmableObject immersionResolution must be positive"); }
    if !immersion_sample_interval.is_finite() || immersion_sample_interval <= 0.0 {
        bail!("FarmableObject immersion sample interval must be finite and positive");
    }
    if !spec.min_immersion.is_finite() || !spec.max_immersion.is_finite() {
        bail!("FarmableObject immersion bounds must be finite");
    }
    if spec.min_immersion > spec.max_immersion {
        bail!("FarmableObject minImmersion exceeds maxImmersion");
    }

    let values = spec.stages.as_array().context("FarmableObject stages must be an array")?;
    if values.is_empty() { bail!("FarmableObject stages cannot be empty"); }
    let mut stages = Vec::with_capacity(values.len());
    for (index, stage) in values.iter().enumerate() {
        let object = stage.as_object().with_context(|| format!("FarmableObject stages[{index}] must be an object"))?;
        let alts = object.get("alts").and_then(JsonValue::as_u64).unwrap_or(1);
        let alts = u32::try_from(alts).context("FarmableObject alts exceeds u32")?;
        let reset_to_stage = object.get("resetToStage").map(|value| {
            let value = value.as_i64().context("FarmableObject resetToStage must be an integer")?;
            i32::try_from(value).context("FarmableObject resetToStage exceeds i32")
        }).transpose()?;
        stages.push(FarmStage {
            duration: parse_duration(object.get("duration"), &format!("FarmableObject stages[{index}].duration"))?,
            alts,
            tree: object.get("tree").and_then(JsonValue::as_bool).unwrap_or(false),
            harvest_pool: object.get("harvestPool").and_then(JsonValue::as_str).map(Arc::<str>::from),
            reset_to_stage,
        });
    }

    // The constructor stores startingStage verbatim, then the first master
    // `enterStage(m_stage)` clamps it into the configured stage range. Flux
    // stores stage as usize, so perform that same clamp at construction.
    validate_stages(&stages)?;
    let last_stage = i64::try_from(stages.len() - 1).context("FarmableObject stages length exceeds i64")?;
    let stage = spec.starting_stage.clamp(0, last_stage) as usize;

    // Constructor parity: stageAlt is -1 until the first master enterStage().
    let initial_immersion = (spec.min_immersion + spec.max_immersion) / 2.0;
    Ok(FarmableState {
        stages,
        stage,
        stage_alt: -1,
        stage_enter_time: 0.0,
        next_stage_time: 0.0,
        final_stage: false,
        consume_soil_moisture: spec.consume_soil_moisture,
        min_immersion: spec.min_immersion,
        max_immersion: spec.max_immersion,
        immersion_samples: vec![initial_immersion; immersion_resolution],
        immersion_index: 0,
        immersion_timer: immersion_sample_interval,
        tree_stem_name: spec.tree_stem_name,
        tree_stem_hue_shift: spec.tree_stem_hue_shift,
        tree_foliage_name: spec.tree_foliage_name,
        tree_foliage_hue_shift: spec.tree_foliage_hue_shift,
    })
}

fn parse_duration(value: Option<&JsonValue>, field: &str) -> Result<[f64; 2]> {
    // FarmableObject uses jsonToVec2F(stage.get("duration", [0,0])).
    // Keep that exact shape instead of accepting a scalar compatibility form.
    let Some(value) = value else { return Ok([0.0, 0.0]); };
    let values = value.as_array().with_context(|| format!("{field} must be [min,max]"))?;
    if values.len() != 2 { bail!("{field} must contain two values"); }
    let minimum = values[0].as_f64().with_context(|| format!("{field}[0] must be numeric"))?;
    let maximum = values[1].as_f64().with_context(|| format!("{field}[1] must be numeric"))?;
    if !minimum.is_finite() || !maximum.is_finite() || minimum < 0.0 || maximum < minimum {
        bail!("{field} must be a finite ordered non-negative range");
    }
    Ok([minimum, maximum])
}
