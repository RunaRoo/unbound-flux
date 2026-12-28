use crate::assets::{star_json::StarJsonExt, AssetDatabase};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value as JsonValue;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigFunctionDefinition {
    pub name: String,
    pub points: Arc<[(i32, JsonValue)]>,
    pub asset_path: String,
}

#[derive(Clone, Default)]
pub struct ConfigFunctionDatabase {
    functions: BTreeMap<String, ConfigFunctionDefinition>,
}

impl ConfigFunctionDatabase {
    pub fn compile(assets: &AssetDatabase) -> Result<Self> {
        let mut functions = BTreeMap::new();
        for path in assets.scan_suffix(".configfunctions") {
            let document = assets
                .read_json(&path)
                .with_context(|| format!("read config functions '{path}'"))?;
            let object = document
                .as_object()
                .with_context(|| format!("{path} must be an object"))?;
            for (name, descriptor) in object {
                let points = parse_points(descriptor, &format!("{path}:{name}"))?;
                let key = name.trim().to_ascii_lowercase();
                if key.is_empty() {
                    bail!("{path} contains an empty config function name");
                }
                let definition = ConfigFunctionDefinition {
                    name: name.clone(),
                    points: points.into(),
                    asset_path: path.clone(),
                };
                if let Some(previous) = functions.insert(key, definition) {
                    bail!(
                        "config function '{}' is defined by both '{}' and '{}'",
                        name,
                        previous.asset_path,
                        path
                    );
                }
            }
        }
        Ok(Self { functions })
    }

    pub fn len(&self) -> usize {
        self.functions.len()
    }

    pub fn evaluate(&self, config_or_name: &JsonValue, value: f32) -> Result<JsonValue> {
        if let Some(name) = config_or_name.as_str() {
            let function = self
                .functions
                .get(&name.trim().to_ascii_lowercase())
                .with_context(|| format!("unknown config function '{name}'"))?;
            return Ok(table_get(&function.points, value));
        }
        let points = parse_points(config_or_name, "inline config function")?;
        Ok(table_get(&points, value))
    }

    /// Return every possible table result for startup-time schema validation.
    /// This lets asset families validate all bins once instead of discovering a
    /// malformed high-threat branch only when a particular planet is created.
    pub fn all_outputs(&self, config_or_name: &JsonValue) -> Result<Vec<JsonValue>> {
        let points = if let Some(name) = config_or_name.as_str() {
            self.functions
                .get(&name.trim().to_ascii_lowercase())
                .with_context(|| format!("unknown config function '{name}'"))?
                .points
                .to_vec()
        } else {
            parse_points(config_or_name, "inline config function")?
        };

        let mut outputs = Vec::new();
        for (_, value) in points {
            if !outputs.iter().any(|existing| crate::assets::star_json::star_json_eq(existing, &value)) {
                outputs.push(value);
            }
        }
        Ok(outputs)
    }
}

fn parse_points(value: &JsonValue, path: &str) -> Result<Vec<(i32, JsonValue)>> {
    let entries = value
        .as_array()
        .with_context(|| format!("{path} must be an array of [threshold, value] pairs"))?;
    if entries.is_empty() {
        bail!("{path} must contain at least one point");
    }
    let mut points = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let pair = entry
            .as_array()
            .with_context(|| format!("{path}[{index}] must be an array"))?;
        if pair.len() != 2 {
            bail!("{path}[{index}] must contain exactly [threshold, value]");
        }
        let threshold = pair[0]
            .star_i32()
            .with_context(|| {
                format!(
                    "{path}[{index}][0] cannot be read with Vanilla Json::getInt semantics"
                )
            })?;
        points.push((threshold, pair[1].clone()));
    }
    points.sort_by_key(|point| point.0);
    for pair in points.windows(2) {
        if pair[0].0 == pair[1].0 {
            bail!("{path} contains duplicate threshold {}", pair[0].0);
        }
    }
    Ok(points)
}

/// Exact `ParametricTable<int, Json>::get` behaviour used by Vanilla config
/// functions. The floating query is first converted to `int` (truncation toward
/// zero), then `lower_bound` is used and the iterator is decremented unless it
/// already points at the first element. Consequently, an exact interior
/// threshold selects the preceding bin.
fn table_get(points: &[(i32, JsonValue)], value: f32) -> JsonValue {
    let query = if value.is_nan() {
        0
    } else if value <= i32::MIN as f32 {
        i32::MIN
    } else if value >= i32::MAX as f32 {
        i32::MAX
    } else {
        value as i32
    };
    let lower_bound = points.partition_point(|(threshold, _)| *threshold < query);
    let selected = if lower_bound == 0 { 0 } else { lower_bound - 1 };
    points[selected].1.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_table_clamps_and_selects_lower_bin() {
        let points = parse_points(&json!([[1, "a"], [3, "b"], [5, "c"]]), "test").unwrap();
        assert_eq!(table_get(&points, 0.0), json!("a"));
        assert_eq!(table_get(&points, 3.0), json!("a"));
        assert_eq!(table_get(&points, 3.9), json!("a")); // query truncates to int 3
        assert_eq!(table_get(&points, 4.0), json!("b"));
        assert_eq!(table_get(&points, 5.0), json!("b"));
        assert_eq!(table_get(&points, 99.0), json!("c"));
    }

    #[test]
    fn config_table_accepts_float_thresholds_like_vanilla_get_int() {
        let points = parse_points(&json!([[1.9, "a"], [3.0, "b"]]), "test").unwrap();
        assert_eq!(points[0].0, 1);
        assert_eq!(points[1].0, 3);
    }
}
