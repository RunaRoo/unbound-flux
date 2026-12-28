use crate::assets::AssetDatabase;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value as JsonValue;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerrainSelectorDefinition {
    pub name: String,
    pub selector_type: String,
    pub asset_path: String,
    #[serde(skip)]
    pub config: Arc<JsonValue>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerrainDatabaseSummary {
    pub selectors: usize,
}

#[derive(Clone)]
pub struct TerrainDatabase {
    selectors: BTreeMap<String, TerrainSelectorDefinition>,
}

impl TerrainDatabase {
    pub fn compile(assets: &AssetDatabase) -> Result<Self> {
        let mut selectors = BTreeMap::new();
        for (suffix, fixed_type) in [
            (".karstcave", Some("karstcave")),
            (".wormcave", Some("wormcave")),
            (".ridgeblocks", Some("ridgeblocks")),
            (".terrain", None),
        ] {
            for path in assets.scan_suffix(suffix) {
                let json = assets
                    .read_json(&path)
                    .with_context(|| format!("read terrain selector '{path}'"))?;
                let name = required_string(&json, "name", &path)?;
                let selector_type = match fixed_type {
                    Some(value) => value.to_owned(),
                    None => required_string(&json, "type", &path)?,
                };
                let key = name.to_ascii_lowercase();
                if let Some(previous) = selectors.insert(
                    key,
                    TerrainSelectorDefinition {
                        name: name.clone(),
                        selector_type,
                        asset_path: path.clone(),
                        config: json,
                    },
                ) {
                    bail!(
                        "duplicate terrain selector '{}' in '{}' and '{}'",
                        name,
                        previous.asset_path,
                        path
                    );
                }
            }
        }
        if selectors.is_empty() {
            bail!("resolved assets contain no terrain selectors");
        }
        Ok(Self { selectors })
    }

    pub fn len(&self) -> usize {
        self.selectors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.selectors.is_empty()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.selectors
            .contains_key(&name.trim().to_ascii_lowercase())
    }

    pub fn get(&self, name: &str) -> Option<&TerrainSelectorDefinition> {
        self.selectors.get(&name.trim().to_ascii_lowercase())
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.selectors.values().map(|value| value.name.as_str())
    }

    pub fn summary(&self) -> TerrainDatabaseSummary {
        TerrainDatabaseSummary {
            selectors: self.len(),
        }
    }
}

fn required_string(value: &JsonValue, key: &str, path: &str) -> Result<String> {
    let text = value
        .get(key)
        .and_then(JsonValue::as_str)
        .with_context(|| format!("{path}.{key} must be a string"))?
        .trim();
    if text.is_empty() {
        bail!("{path}.{key} cannot be empty");
    }
    Ok(text.to_owned())
}
