//! Asset-driven numeric function database used by item Lua builders.
//!
//! This translates the `.functions` and `.2functions` formats consumed by
//! Vanilla `FunctionDatabase`.  Evaluation preserves interpolation and bound
//! modes instead of replacing generated-item scaling with ad-hoc formulas.

use crate::assets::AssetDatabase;
use anyhow::{bail, Context, Result};
use serde_json::Value as JsonValue;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InterpolationMode { HalfStep, Linear, Cubic }

impl InterpolationMode {
    fn parse(value: &str, context: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "halfstep" => Ok(Self::HalfStep),
            "linear" => Ok(Self::Linear),
            "cubic" => Ok(Self::Cubic),
            other => bail!("{context} has unrecognized interpolation mode '{other}'"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundMode { Clamp, Extrapolate, Wrap }

impl BoundMode {
    fn parse(value: &str, context: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "clamp" => Ok(Self::Clamp),
            "extrapolate" => Ok(Self::Extrapolate),
            "wrap" => Ok(Self::Wrap),
            other => bail!("{context} has unrecognized bound mode '{other}'"),
        }
    }
}

#[derive(Debug, Clone)]
struct StoredFunction {
    interpolation: InterpolationMode,
    bound: BoundMode,
    points: Arc<[(f64, f64)]>,
}

impl StoredFunction {
    fn parse(value: &JsonValue, context: &str) -> Result<Self> {
        let values = value.as_array().with_context(|| format!("{context} must be an array"))?;
        if values.len() < 3 { bail!("{context} must contain interpolation mode, bound mode and at least one point"); }
        let interpolation = InterpolationMode::parse(
            values[0].as_str().with_context(|| format!("{context}[0] must be a string"))?, context,
        )?;
        let bound = BoundMode::parse(
            values[1].as_str().with_context(|| format!("{context}[1] must be a string"))?, context,
        )?;
        let mut points = Vec::with_capacity(values.len() - 2);
        for (index, value) in values[2..].iter().enumerate() {
            let pair = value.as_array().with_context(|| format!("{context}[{}] must be [index, value]", index + 2))?;
            if pair.len() != 2 { bail!("{context}[{}] must contain exactly two numbers", index + 2); }
            points.push((number(&pair[0], &format!("{context}[{}][0]", index + 2))?, number(&pair[1], &format!("{context}[{}][1]", index + 2))?));
        }
        points.sort_by(|left, right| left.0.total_cmp(&right.0));
        if points.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            bail!("{context} contains duplicate function indexes");
        }
        Ok(Self { interpolation, bound, points: points.into() })
    }

    fn evaluate(&self, value: f64) -> f64 {
        let indexes = self.points.iter().map(|point| point.0).collect::<Vec<_>>();
        let samples = self.points.iter().map(|point| point.1).collect::<Vec<_>>();
        interpolate_parametric(&indexes, &samples, value, self.interpolation, self.bound)
    }
}

#[derive(Debug, Clone)]
struct StoredFunction2 {
    interpolation: InterpolationMode,
    bound: BoundMode,
    x_axis: Arc<[f64]>,
    y_axis: Arc<[f64]>,
    // Row-major [y][x], matching the JSON grid.
    values: Arc<[Arc<[f64]>]>,
}

impl StoredFunction2 {
    fn parse(value: &JsonValue, context: &str) -> Result<Self> {
        let descriptor = value.as_array().with_context(|| format!("{context} must be an array"))?;
        if descriptor.len() != 3 { bail!("{context} must contain interpolation mode, bound mode and grid"); }
        let interpolation = InterpolationMode::parse(
            descriptor[0].as_str().with_context(|| format!("{context}[0] must be a string"))?, context,
        )?;
        let bound = BoundMode::parse(
            descriptor[1].as_str().with_context(|| format!("{context}[1] must be a string"))?, context,
        )?;
        let grid = descriptor[2].as_array().with_context(|| format!("{context}[2] must be an array"))?;
        if grid.len() < 2 { bail!("{context} grid must contain an X-axis row and at least one data row"); }
        let x_row = grid[0].as_array().with_context(|| format!("{context}[2][0] must be an array"))?;
        if x_row.len() < 2 { bail!("{context} X-axis row must contain a label cell and at least one coordinate"); }
        let x_axis = x_row[1..].iter().enumerate()
            .map(|(index, value)| number(value, &format!("{context}.xAxis[{index}]")))
            .collect::<Result<Vec<_>>>()?;
        validate_axis(&x_axis, &format!("{context}.xAxis"))?;

        let mut y_axis = Vec::with_capacity(grid.len() - 1);
        let mut rows = Vec::with_capacity(grid.len() - 1);
        for (row_index, row) in grid[1..].iter().enumerate() {
            let row = row.as_array().with_context(|| format!("{context} data row {row_index} must be an array"))?;
            if row.len() != 2 { bail!("{context} data row {row_index} must contain [y, cells]"); }
            y_axis.push(number(&row[0], &format!("{context}.yAxis[{row_index}]"))?);
            let cells = row[1].as_array().with_context(|| format!("{context} data row {row_index} cells must be an array"))?;
            if cells.len() != x_axis.len() {
                bail!("{context} data row {row_index} has {} cells but X-axis has {} coordinates", cells.len(), x_axis.len());
            }
            rows.push(cells.iter().enumerate()
                .map(|(column, value)| number(value, &format!("{context}.values[{row_index}][{column}]")))
                .collect::<Result<Vec<_>>>()?.into());
        }
        validate_axis(&y_axis, &format!("{context}.yAxis"))?;
        Ok(Self { interpolation, bound, x_axis: x_axis.into(), y_axis: y_axis.into(), values: rows.into() })
    }

    fn evaluate(&self, x: f64, y: f64) -> f64 {
        if self.values.is_empty() || self.x_axis.is_empty() || self.y_axis.is_empty() { return 0.0; }
        let x_index = inverse_linear_index(&self.x_axis, x);
        let y_index = inverse_linear_index(&self.y_axis, y);
        let row_values = self.values.iter().map(|row| {
            interpolate_list(row, x_index, self.interpolation, self.bound)
        }).collect::<Vec<_>>();
        interpolate_list(&row_values, y_index, self.interpolation, self.bound)
    }
}

#[derive(Clone, Default)]
pub(crate) struct StoredFunctionDatabase {
    functions: Arc<BTreeMap<Arc<str>, Arc<StoredFunction>>>,
    functions2: Arc<BTreeMap<Arc<str>, Arc<StoredFunction2>>>,
}

impl StoredFunctionDatabase {
    pub(crate) fn compile(assets: &AssetDatabase) -> Result<Self> {
        let mut functions = BTreeMap::<Arc<str>, Arc<StoredFunction>>::new();
        for path in assets.scan_suffix(".functions") {
            let value = assets.read_json(&path).with_context(|| format!("load stored functions {path}"))?;
            let object = value.as_object().with_context(|| format!("{path} must be an object"))?;
            for (name, value) in object {
                if functions.contains_key(name.as_str()) {
                    bail!("Named Function '{name}' defined twice, second time from {path}");
                }
                functions.insert(Arc::from(name.as_str()), Arc::new(StoredFunction::parse(value, &format!("{path}:{name}"))?));
            }
        }
        let mut functions2 = BTreeMap::<Arc<str>, Arc<StoredFunction2>>::new();
        for path in assets.scan_suffix(".2functions") {
            let value = assets.read_json(&path).with_context(|| format!("load stored 2-functions {path}"))?;
            let object = value.as_object().with_context(|| format!("{path} must be an object"))?;
            for (name, value) in object {
                if functions2.contains_key(name.as_str()) {
                    bail!("Named 2-ary Function '{name}' defined twice, second time from {path}");
                }
                functions2.insert(Arc::from(name.as_str()), Arc::new(StoredFunction2::parse(value, &format!("{path}:{name}"))?));
            }
        }
        Ok(Self { functions: Arc::new(functions), functions2: Arc::new(functions2) })
    }

    pub(crate) fn evaluate(&self, name: &str, value: f64) -> Result<f64> {
        let function = self.functions.get(name).with_context(|| format!("unknown stored function '{name}'"))?;
        Ok(function.evaluate(value))
    }

    pub(crate) fn evaluate2(&self, name: &str, x: f64, y: f64) -> Result<f64> {
        let function = self.functions2.get(name).with_context(|| format!("unknown stored 2-function '{name}'"))?;
        Ok(function.evaluate(x, y))
    }

    pub(crate) fn len(&self) -> usize { self.functions.len() }
    pub(crate) fn len2(&self) -> usize { self.functions2.len() }
}

fn number(value: &JsonValue, context: &str) -> Result<f64> {
    let value = value.as_f64().with_context(|| format!("{context} must be numeric"))?;
    if !value.is_finite() { bail!("{context} must be finite"); }
    Ok(value)
}

fn validate_axis(values: &[f64], context: &str) -> Result<()> {
    if values.is_empty() { bail!("{context} cannot be empty"); }
    if values.windows(2).any(|pair| pair[0] >= pair[1]) {
        bail!("{context} must be strictly increasing");
    }
    Ok(())
}

fn interpolate_parametric(indexes: &[f64], values: &[f64], position: f64, interpolation: InterpolationMode, bound: BoundMode) -> f64 {
    if values.is_empty() { return 0.0; }
    if values.len() == 1 { return values[0]; }
    let index_position = inverse_linear_index(indexes, position);
    interpolate_list(values, index_position, interpolation, bound)
}

fn inverse_linear_index(values: &[f64], target: f64) -> f64 {
    if values.len() < 2 { return 0.0; }
    let mut upper = 1usize;
    while upper + 1 < values.len() && values[upper] < target { upper += 1; }
    let lower = upper - 1;
    let distance = values[upper] - values[lower];
    if distance == 0.0 { lower as f64 } else { lower as f64 + (target - values[lower]) / distance }
}

fn interpolate_list(values: &[f64], position: f64, interpolation: InterpolationMode, bound: BoundMode) -> f64 {
    match interpolation {
        InterpolationMode::HalfStep => {
            let (i0, i1, offset) = bound2(position, values.len(), bound);
            if offset < 0.5 { values[i0] } else { values[i1] }
        }
        InterpolationMode::Linear => {
            let (i0, i1, offset) = bound2(position, values.len(), bound);
            values[i0] * (1.0 - offset) + values[i1] * offset
        }
        InterpolationMode::Cubic if values.len() < 4 => {
            let (i0, i1, offset) = bound2(position, values.len(), bound);
            values[i0] * (1.0 - offset) + values[i1] * offset
        }
        InterpolationMode::Cubic => {
            let (indices, offset) = bound4(position, values.len(), bound);
            let x2 = offset * offset;
            let x3 = x2 * offset;
            let weights = [
                -0.5 * x3 + x2 - 0.5 * offset,
                1.5 * x3 - 2.5 * x2 + 1.0,
                -1.5 * x3 + 2.0 * x2 + 0.5 * offset,
                0.5 * x3 - 0.5 * x2,
            ];
            indices.iter().zip(weights).map(|(index, weight)| values[*index] * weight).sum()
        }
    }
}

fn bound2(mut position: f64, extent: usize, mode: BoundMode) -> (usize, usize, f64) {
    if extent <= 1 { return (0, 0, 0.0); }
    let mut extrapolation = 0.0;
    match mode {
        BoundMode::Wrap => position = positive_mod(position, extent as f64),
        BoundMode::Clamp | BoundMode::Extrapolate => {
            let clamped = position.clamp(0.0, (extent - 1) as f64);
            if mode == BoundMode::Extrapolate { extrapolation = position - clamped; }
            position = clamped;
        }
    }
    let mut i0 = position as usize;
    let i1;
    if i0 == extent - 1 {
        if mode == BoundMode::Wrap { i1 = 0; }
        else { i1 = i0; i0 -= 1; }
    } else { i1 = i0 + 1; }
    (i0, i1, extrapolation + position - i0 as f64)
}

fn bound4(mut position: f64, extent: usize, mode: BoundMode) -> ([usize; 4], f64) {
    if extent <= 1 { return ([0, 0, 0, 0], 0.0); }
    let mut extrapolation = 0.0;
    match mode {
        BoundMode::Wrap => position = positive_mod(position, extent as f64),
        BoundMode::Clamp | BoundMode::Extrapolate => {
            let clamped = position.clamp(0.0, (extent - 1) as f64);
            if mode == BoundMode::Extrapolate { extrapolation = position - clamped; }
            position = clamped;
        }
    }
    let raw = position as usize;
    let (i0, i1, i2, i3) = if raw == extent - 1 {
        if mode == BoundMode::Wrap { (raw - 1, raw, 0, 1) }
        else { (extent - 4, extent - 3, extent - 2, extent - 1) }
    } else if raw == extent - 2 {
        if mode == BoundMode::Wrap { (raw - 1, raw, raw + 1, 0) }
        else { (extent - 4, extent - 3, extent - 2, extent - 1) }
    } else if raw == 0 {
        if mode == BoundMode::Wrap { (extent - 1, 0, 1, 2) }
        else { (0, 1, 2, 3) }
    } else { (raw - 1, raw, raw + 1, raw + 2) };
    let offset = extrapolation + position - i1 as f64;
    ([i0, i1, i2, i3], offset)
}

fn positive_mod(value: f64, modulus: f64) -> f64 {
    let result = value % modulus;
    if result < 0.0 { result + modulus } else { result }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn linear_function_clamps_and_extrapolates() {
        let clamp = StoredFunction::parse(&json!(["Linear", "Clamp", [0, 0], [10, 100]]), "test").unwrap();
        assert_eq!(clamp.evaluate(-2.0), 0.0);
        assert_eq!(clamp.evaluate(5.0), 50.0);
        assert_eq!(clamp.evaluate(20.0), 100.0);
        let extrapolate = StoredFunction::parse(&json!(["Linear", "Extrapolate", [0, 0], [10, 100]]), "test").unwrap();
        assert_eq!(extrapolate.evaluate(-2.0), -20.0);
        assert_eq!(extrapolate.evaluate(20.0), 200.0);
    }

    #[test]
    fn two_function_interpolates_grid() {
        let function = StoredFunction2::parse(&json!([
            "Linear", "Clamp",
            [[null, 0, 10], [0, [0, 10]], [10, [10, 20]]]
        ]), "test").unwrap();
        assert_eq!(function.evaluate(5.0, 5.0), 10.0);
    }
}
