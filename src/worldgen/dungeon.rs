use crate::{
    assets::{star_json::StarJsonExt, AssetDatabase},
    game::{TilePos, WorldGeometry},
    root::GameplayDatabases,
};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value as JsonValue;
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

use super::{
    dungeon_stamp::{read_parts, DungeonBaseTile, DungeonStampAttempt, Part},
    microdungeon::MicroDungeonFactory,
};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DungeonDefinitionSummary {
    pub name: String,
    pub display_name: String,
    pub species: String,
    pub protected: bool,
    pub max_radius: i32,
    pub max_parts: i32,
    /// DungeonDefinition::extendSurfaceFreeSpace, consumed by the terrestrial
    /// custom space-region hull when blendWithTerrain is enabled.
    pub extend_surface_free_space: i32,
    pub anchors: Vec<String>,
    pub asset_path: String,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DungeonDatabaseSummary {
    pub definitions: usize,
}

pub(super) struct CompiledDungeonDefinition {
    pub(super) summary: DungeonDefinitionSummary,
    pub(super) parts: crate::core::star_hash::StarStringMap<Arc<Part>>,
    /// `summary.anchors` in order; None for a name without a part.
    pub(super) anchors: Vec<Option<Arc<super::dungeon_stamp::Part>>>,
}

#[derive(Clone)]
pub(crate) struct DungeonDefinition {
    /// Vanilla's `DungeonDefinitions` constructor reads only this name while
    /// indexing `.dungeon` assets. Every other field is compiled lazily when
    /// the definition is selected through `get()`.
    pub(crate) index_name: String,
    pub(crate) directory: String,
    pub(crate) raw: Arc<JsonValue>,
    pub(crate) asset_path: String,
    compiled: OnceLock<std::result::Result<Arc<CompiledDungeonDefinition>, Arc<str>>>,
}

impl DungeonDefinition {
    pub(super) fn compiled(&self, assets: &AssetDatabase) -> Result<&CompiledDungeonDefinition> {
        match self.compiled.get_or_init(|| {
            self.compile_selected(assets).map(Arc::new).map_err(|error| {
                Arc::<str>::from(format!(
                    "compile selected dungeon '{}' from '{}': {error:#}",
                    self.index_name, self.asset_path
                ))
            })
        }) {
            Ok(compiled) => Ok(compiled.as_ref()),
            Err(error) => bail!("{error}"),
        }
    }

    fn compile_selected(&self, assets: &AssetDatabase) -> Result<CompiledDungeonDefinition> {
        let raw = self
            .raw
            .as_object()
            .context("dungeon definition must be an object")?;
        let metadata = raw
            .get("metadata")
            .and_then(JsonValue::as_object)
            .context("dungeon metadata must be an object")?;
        let name = required_text(metadata.get("name"), "dungeon metadata.name")?;
        let anchors = string_array(
            metadata
                .get("anchor")
                .context("dungeon metadata.anchor is required")?,
            "dungeon metadata.anchor",
        )?;
        let summary = DungeonDefinitionSummary {
            name,
            display_name: metadata
                .get("displayName")
                .map(|value| {
                    value
                        .as_str()
                        .context("dungeon metadata.displayName must be a string")
                        .map(str::to_owned)
                })
                .transpose()?
                .unwrap_or_default(),
            species: required_text(metadata.get("species"), "dungeon metadata.species")?,
            protected: metadata
                .get("protected")
                .map(|value| {
                    value
                        .as_bool()
                        .context("dungeon metadata.protected must be a boolean")
                })
                .transpose()?
                .unwrap_or(false),
            max_radius: integer_or(
                metadata.get("maxRadius"),
                100,
                "dungeon metadata.maxRadius",
            )?,
            max_parts: integer_or(
                metadata.get("maxParts"),
                100,
                "dungeon metadata.maxParts",
            )?,
            extend_surface_free_space: integer_or(
                metadata.get("extendSurfaceFreeSpace"),
                0,
                "dungeon metadata.extendSurfaceFreeSpace",
            )?,
            anchors,
            asset_path: self.asset_path.clone(),
        };
        let parts = read_parts(self, assets)?;
        let anchors = summary.anchors.iter().map(|name| parts.get(&name.trim().to_ascii_lowercase()).cloned()).collect();
        Ok(CompiledDungeonDefinition { summary, parts, anchors })
    }
}

#[derive(Clone)]
pub struct DungeonDatabase {
    definitions: BTreeMap<String, Arc<DungeonDefinition>>,
}

impl DungeonDatabase {
    pub fn compile(assets: &AssetDatabase) -> Result<Self> {
        let mut definitions = BTreeMap::new();
        for path in assets.scan_suffix(".dungeon") {
            let json = assets
                .read_json(&path)
                .with_context(|| format!("read dungeon definition '{path}'"))?;
            let metadata = json
                .get("metadata")
                .and_then(JsonValue::as_object)
                .with_context(|| format!("{path}.metadata must be an object"))?;
            let name = metadata
                .get("name")
                .and_then(JsonValue::as_str)
                .with_context(|| format!("{path}.metadata.name must be a string"))?
                .to_owned();

            // `DungeonDefinitions::DungeonDefinitions` uses StringMap::insert,
            // which retains the first exact-case name and never compiles an
            // ignored duplicate definition.
            if definitions.contains_key(&name) {
                tracing::debug!(dungeon = %name, ignored = %path, "duplicate dungeon definition ignored using Vanilla first-definition-wins semantics");
                continue;
            }
            let definition = DungeonDefinition {
                index_name: name.clone(),
                directory: asset_directory(&path),
                raw: json,
                asset_path: path,
                compiled: OnceLock::new(),
            };
            definitions.insert(name, Arc::new(definition));
        }
        if definitions.is_empty() {
            bail!("resolved assets contain no .dungeon definitions");
        }
        Ok(Self { definitions })
    }

    /// Raw `.dungeon` JSON (metadata: protected, gravity, breathable).
    pub fn raw(&self, name: &str) -> Option<Arc<JsonValue>> {
        self.definition(name).map(|definition| definition.raw.clone())
    }

    /// Reads the named dungeons' part maps side by side. Each is otherwise
    /// read at its first use, one after another. Errors stay with that use.
    pub(crate) fn prepare(&self, names: std::collections::BTreeSet<&str>, assets: &AssetDatabase) {
        let definitions: Vec<_> = names.into_iter().filter_map(|name| self.definition(name)).collect();
        super::parallel::map(definitions.len(), 1, |index| { let _ = definitions[index].compiled(assets); });
    }

    fn definition(&self, name: &str) -> Option<&DungeonDefinition> {
        self.definitions.get(name).map(Arc::as_ref)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_micro_stamp_plan<F>(
        &self,
        factory: &MicroDungeonFactory,
        name: &str,
        assets: &AssetDatabase,
        gameplay: &GameplayDatabases,
        geometry: WorldGeometry,
        bounds: [i32; 4],
        position: TilePos,
        seed: u64,
        threat_level: f32,
        dungeon_id: u16,
        force_placement: bool,
        base_tile: F,
    ) -> Result<DungeonStampAttempt>
    where
        F: FnMut(TilePos) -> Result<DungeonBaseTile>,
    {
        let definition = self
            .definition(name)
            .with_context(|| format!("unknown microdungeon definition '{name}'"))?;
        factory
            .generate(
                definition,
                assets,
                gameplay,
                geometry,
                bounds,
                position,
                seed,
                threat_level,
                dungeon_id,
                force_placement,
                base_tile,
            )
            .with_context(|| {
                format!(
                    "build microdungeon '{}' from '{}'",
                    definition.index_name, definition.asset_path
                )
            })
    }

    pub fn len(&self) -> usize {
        self.definitions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.definitions.is_empty()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.definitions.contains_key(name)
    }

    /// Raw Vanilla dungeon metadata object exposed by `root.dungeonMetadata`.
    /// Definitions validate this object and its name during database compile,
    /// so this lookup does not trigger the heavier compiled-dungeon path.
    pub fn metadata(&self, name: &str) -> Result<JsonValue> {
        let definition = self
            .definition(name)
            .with_context(|| format!("unknown dungeon definition '{name}'"))?;
        definition
            .raw
            .get("metadata")
            .cloned()
            .with_context(|| format!("dungeon definition '{}' has no metadata", definition.asset_path))
    }

    pub fn get(
        &self,
        name: &str,
        assets: &AssetDatabase,
    ) -> Result<Option<&DungeonDefinitionSummary>> {
        self.definition(name)
            .map(|definition| {
                definition
                    .compiled(assets)
                    .map(|compiled| &compiled.summary)
            })
            .transpose()
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.definitions.keys().map(String::as_str)
    }

    pub fn summary(&self) -> DungeonDatabaseSummary {
        DungeonDatabaseSummary {
            definitions: self.len(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_stamp_plan<F>(
        &self,
        name: &str,
        assets: &AssetDatabase,
        gameplay: &GameplayDatabases,
        geometry: WorldGeometry,
        anchor: TilePos,
        seed: u64,
        threat_level: f32,
        dungeon_id: u16,
        base_tile: F,
    ) -> Result<DungeonStampAttempt>
    where
        F: FnMut(TilePos) -> Result<DungeonBaseTile>,
    {
        self.build_stamp_plan_with(name, assets, gameplay, geometry, anchor, seed, threat_level, dungeon_id, false, base_tile)
    }

    /// Terrestrial layer dungeon (`WorldTemplate::dungeons`: force false,
    /// blendWithTerrain true): `DungeonGenerator::generate` with
    /// markSurfaceAndTerrain, so placement rules use `anchor.y` as the
    /// surface instead of the not yet blended terrain.
    #[allow(clippy::too_many_arguments)]
    pub fn build_blended_stamp_plan<F>(
        &self,
        name: &str,
        assets: &AssetDatabase,
        gameplay: &GameplayDatabases,
        geometry: WorldGeometry,
        anchor: TilePos,
        seed: u64,
        threat_level: f32,
        dungeon_id: u16,
        base_tile: F,
    ) -> Result<DungeonStampAttempt>
    where
        F: FnMut(TilePos) -> Result<DungeonBaseTile>,
    {
        self.build_stamp_plan_inner(name, assets, gameplay, geometry, anchor, seed, threat_level, dungeon_id, false, Some(anchor.y), base_tile)
    }

    /// `build_stamp_plan` with Vanilla's `forcePlacement`.
    #[allow(clippy::too_many_arguments)]
    pub fn build_stamp_plan_with<F>(
        &self,
        name: &str,
        assets: &AssetDatabase,
        gameplay: &GameplayDatabases,
        geometry: WorldGeometry,
        anchor: TilePos,
        seed: u64,
        threat_level: f32,
        dungeon_id: u16,
        force_placement: bool,
        base_tile: F,
    ) -> Result<DungeonStampAttempt>
    where
        F: FnMut(TilePos) -> Result<DungeonBaseTile>,
    {
        self.build_stamp_plan_inner(name, assets, gameplay, geometry, anchor, seed, threat_level, dungeon_id, force_placement, None, base_tile)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_stamp_plan_inner<F>(
        &self,
        name: &str,
        assets: &AssetDatabase,
        gameplay: &GameplayDatabases,
        geometry: WorldGeometry,
        anchor: TilePos,
        seed: u64,
        threat_level: f32,
        dungeon_id: u16,
        force_placement: bool,
        terrain_marking_surface_level: Option<i32>,
        base_tile: F,
    ) -> Result<DungeonStampAttempt>
    where
        F: FnMut(TilePos) -> Result<DungeonBaseTile>,
    {
        let definition = self
            .definition(name)
            .with_context(|| format!("unknown dungeon definition '{name}'"))?;
        super::dungeon_stamp::build_stamp_plan(
            definition,
            assets,
            gameplay,
            geometry,
            anchor,
            seed,
            threat_level,
            dungeon_id,
            force_placement,
            terrain_marking_surface_level,
            base_tile,
        )
        .with_context(|| {
            format!(
                "build dungeon '{}' from '{}'",
                definition.index_name, definition.asset_path
            )
        })
    }
}

fn asset_directory(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(directory, _)| {
            if directory.is_empty() {
                "/".to_owned()
            } else {
                directory.to_owned()
            }
        })
        .unwrap_or_else(|| "/".to_owned())
}

fn required_text(value: Option<&JsonValue>, path: &str) -> Result<String> {
    value
        .and_then(JsonValue::as_str)
        .with_context(|| format!("{path} must be a string"))
        .map(str::to_owned)
}

fn string_array(value: &JsonValue, path: &str) -> Result<Vec<String>> {
    value
        .as_array()
        .with_context(|| format!("{path} must be an array"))?
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .as_str()
                .with_context(|| format!("{path}[{index}] must be a string"))
                .map(str::to_owned)
        })
        .collect()
}

fn integer_or(value: Option<&JsonValue>, default: i32, path: &str) -> Result<i32> {
    match value {
        None => Ok(default),
        Some(value) => value
            .star_i32()
            .with_context(|| format!("{path} must be readable with Vanilla Json::getInt semantics")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::AssetDatabaseOptions;
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temporary_asset_directory(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "unbound-flux-{label}-{}-{nonce}",
            crate::runtime::process_id()
        ))
    }

    fn open_assets(root: &PathBuf) -> AssetDatabase {
        fs::write(root.join("_metadata"), r#"{"name":"dungeon-test"}"#).unwrap();
        AssetDatabase::discover(&[root.clone()], AssetDatabaseOptions::default()).unwrap()
    }

    #[test]
    fn selected_dungeon_is_compiled_lazily() {
        let root = temporary_asset_directory("lazy-dungeon-definition");
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("lazy.dungeon"),
            r#"{
                "metadata": {
                    "name": "lazy",
                    "species": "human",
                    "anchor": ["root"],
                    "maxParts": "not-an-integer"
                },
                "parts": []
            }"#,
        )
        .unwrap();

        let assets = open_assets(&root);
        let database = DungeonDatabase::compile(&assets).unwrap();
        assert!(database.contains("lazy"));
        assert!(database.get("lazy", &assets).is_err());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn dungeon_parts_are_compiled_lazily() {
        let root = temporary_asset_directory("lazy-dungeon-parts");
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("lazy.dungeon"),
            r#"{
                "metadata": {
                    "name": "lazy",
                    "species": "human",
                    "anchor": ["root"]
                },
                "parts": "not-an-array"
            }"#,
        )
        .unwrap();

        let assets = open_assets(&root);
        let database = DungeonDatabase::compile(&assets).unwrap();
        assert!(database.contains("lazy"));
        assert!(database.get("lazy", &assets).is_err());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ignored_duplicate_dungeon_is_not_compiled() {
        let root = temporary_asset_directory("duplicate-dungeon-definition");
        fs::create_dir_all(&root).unwrap();
        for file in ["a.dungeon", "b.dungeon"] {
            fs::write(
                root.join(file),
                r#"{
                    "metadata": {
                        "name": "placeholder",
                        "species": "human",
                        "anchor": []
                    },
                    "parts": []
                }"#,
            )
            .unwrap();
        }

        let assets = open_assets(&root);
        let ordered = assets.scan_suffix(".dungeon");
        assert_eq!(ordered.len(), 2);
        let selected = ordered[0].trim_start_matches('/');
        let ignored = ordered[1].trim_start_matches('/');
        fs::write(
            root.join(selected),
            r#"{
                "metadata": {
                    "name": "duplicate",
                    "species": "human",
                    "anchor": []
                },
                "parts": []
            }"#,
        )
        .unwrap();
        fs::write(
            root.join(ignored),
            r#"{
                "metadata": {
                    "name": "duplicate",
                    "maxParts": "bad",
                    "species": "human",
                    "anchor": []
                },
                "parts": "this-losing-definition-must-not-be-compiled"
            }"#,
        )
        .unwrap();

        let database = DungeonDatabase::compile(&assets).unwrap();
        assert_eq!(database.len(), 1);
        let definition = database.definition("duplicate").unwrap();
        assert_eq!(definition.asset_path, ordered[0]);
        assert!(database.get("duplicate", &assets).unwrap().is_some());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn dungeon_names_remain_case_sensitive_like_vanilla_string_map() {
        let root = temporary_asset_directory("case-sensitive-dungeon-names");
        fs::create_dir_all(&root).unwrap();
        for (file, name) in [("a.dungeon", "CaseName"), ("b.dungeon", "casename")] {
            fs::write(
                root.join(file),
                format!(
                    r#"{{"metadata":{{"name":"{name}","species":"human","anchor":[]}},"parts":[]}}"#
                ),
            )
            .unwrap();
        }

        let assets = open_assets(&root);
        let database = DungeonDatabase::compile(&assets).unwrap();
        assert_eq!(database.len(), 2);
        assert!(database.contains("CaseName"));
        assert!(database.contains("casename"));

        let _ = fs::remove_dir_all(root);
    }
}
