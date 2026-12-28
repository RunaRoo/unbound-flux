//! Vanilla-style ObjectDatabase asset authority.
//!
//! `ItemDatabase` intentionally indexes only Objects with `hasObjectItem=true`.
//! World generation, DungeonGenerator, Lua `world.placeObject`, and persisted
//! Object rehydration must instead resolve every patched `.object` definition.
//! This module owns that second namespace without making world-only Objects
//! legal inventory items.

use super::{asset_directory, ItemDefinition, ItemType, ResolvedItemConfig, SourceKind};
use crate::assets::AssetDatabase;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectDatabaseReport {
    pub object_files: usize,
    pub objects: usize,
    pub rejected_objects: usize,
    pub world_only_objects: usize,
}

#[derive(Debug, Clone)]
struct ObjectDefinition {
    path: Arc<str>,
    definition: Arc<ItemDefinition>,
    has_object_item: bool,
}

/// Immutable index of every resolved `.object` asset.
///
/// The stored `ItemDefinition` is only a compact source/path carrier reused by
/// the existing Object wire/compiler code. It is never inserted into
/// `ItemDatabase`, so `hasObjectItem=false` objects remain impossible to spawn
/// as inventory items while still being legal world Objects exactly as in
/// Vanilla `ObjectDatabase`.
#[derive(Clone)]
pub struct ObjectDatabase {
    assets: Arc<AssetDatabase>,
    by_name: Arc<BTreeMap<Arc<str>, ObjectDefinition>>,
    report: ObjectDatabaseReport,
}

impl ObjectDatabase {
    pub fn compile(assets: Arc<AssetDatabase>, mod_error_policy: &str) -> Result<Self> {
        let lenient = matches!(
            mod_error_policy.trim().to_ascii_lowercase().as_str(),
            "lenient" | "unsafe_debug"
        );
        let mut by_name = BTreeMap::<Arc<str>, ObjectDefinition>::new();
        let mut report = ObjectDatabaseReport::default();

        for path in assets.scan_suffix(".object") {
            report.object_files = report.object_files.saturating_add(1);
            let compiled = (|| -> Result<(Arc<str>, ObjectDefinition)> {
                let config = assets.read_json(&path)
                    .with_context(|| format!("load ObjectDatabase asset {path}"))?;
                let name = config.get("objectName").and_then(JsonValue::as_str)
                    .with_context(|| format!("{path} is missing string objectName"))?;
                if name.is_empty() { bail!("{path}.objectName cannot be empty"); }
                let has_object_item = match config.get("hasObjectItem") {
                    None => true,
                    Some(JsonValue::Bool(value)) => *value,
                    Some(_) => bail!("{path}.hasObjectItem must be boolean"),
                };
                let directory = asset_directory(&path)?;
                // Object runtime code needs only source path/name/directory from
                // ItemDefinition. Inventory-only fields intentionally stay empty.
                let definition = Arc::new(ItemDefinition {
                    id: 0,
                    item_type: ItemType::ObjectItem,
                    name: Arc::from(name),
                    friendly_name: Arc::from(config.get("shortdescription").and_then(JsonValue::as_str).unwrap_or("")),
                    tags: Arc::<[Arc<str>]>::from([]),
                    aging_scripts: Arc::<[Arc<str>]>::from([]),
                    assets_config: Some(Arc::from(path.as_str())),
                    custom_config: Arc::new(JsonValue::Null),
                    directory: Arc::from(directory),
                    source_kind: SourceKind::Object,
                    has_builder: false,
        animator: Default::default(),
                });
                Ok((
                    Arc::from(name),
                    ObjectDefinition {
                        path: Arc::from(path.as_str()),
                        definition,
                        has_object_item,
                    },
                ))
            })();

            match compiled {
                Ok((name, definition)) => {
                    if by_name.contains_key(name.as_ref()) {
                        let error = anyhow::anyhow!("duplicate ObjectDatabase objectName '{name}'");
                        if lenient {
                            report.rejected_objects = report.rejected_objects.saturating_add(1);
                            tracing::error!(object = %name, error = %error, "Lenient ObjectDatabase skipped duplicate Object definition");
                            continue;
                        }
                        return Err(error);
                    }
                    if !definition.has_object_item {
                        report.world_only_objects = report.world_only_objects.saturating_add(1);
                    }
                    by_name.insert(name, definition);
                }
                Err(error) if lenient => {
                    report.rejected_objects = report.rejected_objects.saturating_add(1);
                    tracing::error!(asset = %path, error = %format!("{error:#}"), "Lenient ObjectDatabase skipped broken Object asset");
                }
                Err(error) => return Err(error),
            }
        }

        if by_name.is_empty() {
            bail!("ObjectDatabase could not index any .object assets");
        }
        report.objects = by_name.len();
        Ok(Self { assets, by_name: Arc::new(by_name), report })
    }

    pub fn report(&self) -> ObjectDatabaseReport { self.report.clone() }
    pub fn count(&self) -> usize { self.by_name.len() }
    pub fn contains(&self, name: &str) -> bool { self.by_name.contains_key(name) }
    pub fn has_object_item(&self, name: &str) -> Option<bool> { self.by_name.get(name).map(|entry| entry.has_object_item) }
    pub fn path(&self, name: &str) -> Option<&str> { self.by_name.get(name).map(|entry| entry.path.as_ref()) }

    /// Vanilla `ObjectDatabase::getConfig` + instance parameter boundary.
    /// Unlike `ItemDatabase::resolveConfig`, this does not add inventory-only
    /// defaults, remove scripts, run Item builders, or require hasObjectItem.
    pub fn resolve_config(&self, object_name: &str, parameters: JsonValue) -> Result<ResolvedItemConfig> {
        let entry = self.by_name.get(object_name)
            .with_context(|| format!("No such object '{object_name}'"))?;
        // Vanilla Object accepts JSON null as "no instance parameters" and
        // internally keeps an empty parameter map.  Only non-null, non-object
        // values are invalid.  Normalise null here so every downstream Object
        // wire/state path sees the same empty JsonObject Vanilla exposes.
        let parameters = normalize_instance_parameters(object_name, parameters)?;
        let config = self.assets.read_json(entry.path.as_ref())
            .with_context(|| format!("load ObjectConfig '{}' from {}", object_name, entry.path))?;
        let declared = config.get("objectName").and_then(JsonValue::as_str)
            .with_context(|| format!("{}.objectName must be a string", entry.path))?;
        if declared != object_name {
            bail!("ObjectDatabase index mismatch: requested '{object_name}', asset declares '{declared}'");
        }
        Ok(ResolvedItemConfig {
            definition: entry.definition.clone(),
            directory: Arc::clone(&entry.definition.directory),
            config,
            parameters: Arc::new(parameters),
        })
    }
}


fn normalize_instance_parameters(object_name: &str, parameters: JsonValue) -> Result<JsonValue> {
    match parameters {
        JsonValue::Null => Ok(JsonValue::Object(Default::default())),
        JsonValue::Object(_) => Ok(parameters),
        _ => bail!("ObjectDatabase parameters for '{object_name}' must be JSON null or a JSON object"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn vanilla_object_parameters_accept_null_or_object_only() {
        assert_eq!(normalize_instance_parameters("woodendoor", JsonValue::Null).unwrap(), json!({}));
        assert_eq!(normalize_instance_parameters("woodendoor", json!({"locked": true})).unwrap(), json!({"locked": true}));
        assert!(normalize_instance_parameters("woodendoor", json!([])).is_err());
        assert!(normalize_instance_parameters("woodendoor", json!(1)).is_err());
    }

    // Full ObjectDatabase tests require an AssetDatabase fixture; integration
    // coverage lives in worldgen tests where hasObjectItem=false crops are
    // resolved without entering ItemDatabase.
}
