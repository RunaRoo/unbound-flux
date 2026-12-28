//! Immutable gameplay databases compiled from the resolved Starbound assets.
//!
//! The JSON asset graph is resolved exactly once during `RustRoot` construction.
//! World simulation uses numeric IDs and compact immutable tables; it never
//! performs JSON parsing, path scans, or string lookup in a hot tick path.

use crate::{
    assets::{star_json::{star_json_eq, star_uint_cast, StarJsonExt}, AssetDatabase},
    world::tile_protocol::TileDamageType,
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::{collections::BTreeMap, sync::Arc};

pub const EMPTY_MATERIAL_ID: u16 = 65_535;
pub const NULL_MATERIAL_ID: u16 = 65_534;
pub const STRUCTURE_MATERIAL_ID: u16 = 65_533;
pub const BIOME5_MATERIAL_ID: u16 = 65_532;
pub const BIOME4_MATERIAL_ID: u16 = 65_531;
pub const BIOME3_MATERIAL_ID: u16 = 65_530;
pub const BIOME2_MATERIAL_ID: u16 = 65_529;
pub const BIOME1_MATERIAL_ID: u16 = 65_528;
pub const BIOME_MATERIAL_ID: u16 = 65_527;
pub const BOUNDARY_MATERIAL_ID: u16 = 65_526;
pub const OBJECT_SOLID_MATERIAL_ID: u16 = 65_500;
pub const OBJECT_PLATFORM_MATERIAL_ID: u16 = 65_501;
pub const FIRST_META_MATERIAL_ID: u16 = 65_000;
pub const FIRST_ENGINE_META_MATERIAL_ID: u16 = 65_500;

pub const NO_MOD_ID: u16 = 65_535;
pub const BIOME_MOD_ID: u16 = 65_534;
pub const UNDERGROUND_BIOME_MOD_ID: u16 = 65_533;
pub const FIRST_META_MOD_ID: u16 = 65_520;

pub const EMPTY_LIQUID_ID: u8 = 0;
const MISSING_DENSE_INDEX: u16 = u16::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CollisionKind {
    Null,
    None,
    Platform,
    Dynamic,
    Slippery,
    Block,
}

impl CollisionKind {
    fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "null" => Ok(Self::Null),
            "none" => Ok(Self::None),
            "platform" => Ok(Self::Platform),
            "dynamic" => Ok(Self::Dynamic),
            "slippery" => Ok(Self::Slippery),
            "block" => Ok(Self::Block),
            other => bail!("unknown collisionKind '{other}'"),
        }
    }

    pub fn is_solid(self) -> bool {
        matches!(self, Self::Null | Self::Dynamic | Self::Slippery | Self::Block)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemDescriptor {
    pub name: Arc<str>,
    pub count: u64,
    pub parameters: Arc<JsonValue>,
}

impl ItemDescriptor {
    pub fn empty() -> Self {
        Self {
            name: Arc::from(""),
            count: 0,
            parameters: Arc::new(JsonValue::Object(JsonMap::new())),
        }
    }

    pub fn parse(spec: &JsonValue) -> Result<Self> {
        match spec {
            JsonValue::Null => Ok(Self::empty()),
            JsonValue::String(name) => Ok(Self::new(name, 1, JsonValue::Object(JsonMap::new()))?),
            JsonValue::Array(values) => {
                let name = values.first().and_then(JsonValue::as_str)
                    .context("item descriptor array element 0 must be an item name")?;
                let count = values.get(1).map(parse_item_count).transpose()?.unwrap_or(1);
                let parameters = values.get(2).cloned().unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
                Self::new(name, count, parameters)
            }
            JsonValue::Object(object) => {
                let name = object.get("name").or_else(|| object.get("item"))
                    .and_then(JsonValue::as_str).context("item descriptor object is missing name/item")?;
                let count = object.get("count").map(parse_item_count).transpose()?.unwrap_or(1);
                let parameters = object.get("parameters").or_else(|| object.get("data"))
                    .cloned().unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
                Self::new(name, count, parameters)
            }
            other => bail!("item descriptor must be null, string, array, or object; got {other}"),
        }
    }

    pub fn new(name: &str, count: u64, mut parameters: JsonValue) -> Result<Self> {
        if parameters.is_null() {
            parameters = JsonValue::Object(JsonMap::new());
        }
        if !parameters.is_object() {
            bail!("item descriptor parameters must be an object");
        }
        Ok(Self {
            name: Arc::from(name),
            count,
            parameters: Arc::new(parameters),
        })
    }

    pub fn name(&self) -> &str { &self.name }
    pub fn count(&self) -> u64 { self.count }
    pub fn parameters(&self) -> &Arc<JsonValue> { &self.parameters }
    pub fn singular(&self) -> Self { Self { name: Arc::clone(&self.name), count: 1, parameters: Arc::clone(&self.parameters) } }
    pub fn with_count(&self, count: u64) -> Self { Self { name: Arc::clone(&self.name), count, parameters: Arc::clone(&self.parameters) } }
    pub fn multiply(&self, count: u64) -> Self { self.with_count(self.count.wrapping_mul(count)) }
    pub fn apply_parameters(&self, parameters: &JsonMap<String, JsonValue>) -> Self {
        let mut merged = self.parameters.as_object().cloned().unwrap_or_default();
        merged.extend(parameters.clone());
        Self { name: Arc::clone(&self.name), count: self.count, parameters: Arc::new(JsonValue::Object(merged)) }
    }
    pub fn is_null(&self) -> bool { self.name.is_empty() }
    pub fn is_empty(&self) -> bool { self.name.is_empty() || self.count == 0 }
    pub fn matches(&self, other: &Self, exact_match: bool) -> bool {
        self.name == other.name && (!exact_match || star_json_eq(&self.parameters, &other.parameters))
    }
    pub fn to_json(&self) -> JsonValue {
        if self.is_null() { JsonValue::Null } else {
            serde_json::json!({ "name": self.name.as_ref(), "count": self.count, "parameters": self.parameters.as_ref() })
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialDamageProfile {
    damage_factors: [f32; 7],
    recovery_per_second: f32,
    maximum_effect_time: f32,
    total_health: f32,
    required_harvest_level: u32,
}

impl MaterialDamageProfile {
    /// Direct `TileDamageParameters::damageDone(damage) / totalHealth()`
    /// semantics. Vanilla deliberately does not special-case zero health: IEEE
    /// floating-point division is allowed to produce `inf` / `NaN`, and the
    /// subsequent `min(1.0, current + delta)` in `TileDamageStatus::damage`
    /// gives zero-health stock Mods their observed one-hit behaviour.
    pub fn damage_fraction(self, damage_type: TileDamageType, amount: f32) -> f32 {
        self.damage_factors[damage_type as usize] * amount / self.total_health
    }

    pub fn maximum_effect_time(self) -> f32 { self.maximum_effect_time }
    pub fn recovery_per_second(self) -> f32 { self.recovery_per_second }
    pub fn required_harvest_level(self) -> u32 { self.required_harvest_level }
    pub fn total_health(self) -> f32 { self.total_health }
    pub fn damage_factor(self, damage_type: TileDamageType) -> f32 {
        self.damage_factors[damage_type as usize]
    }

    /// Vanilla `TileDamageParameters::sum` used when a Mod declares
    /// `breaksWithTile`. Health and recovery add; harvest/effect constraints
    /// take the maximum; damage factors are combined so the resulting damage
    /// percentage is equivalent to damaging both layers together.
    pub fn sum(self, other: Self) -> Self {
        let total_health = self.total_health + other.total_health;
        let mut damage_factors = [0.0; 7];
        for (index, slot) in damage_factors.iter_mut().enumerate() {
            let left = self.damage_factors[index];
            let right = other.damage_factors[index];
            // Vanilla only emits a summed factor for damage kinds
            // present in both component maps. Its second loop accidentally
            // iterates the left map again, so left-only and right-only kinds
            // both resolve to zero. Preserve that observable quirk.
            *slot = if left > 0.0 && right > 0.0 && total_health > 0.0 {
                let denominator = self.total_health / left + other.total_health / right;
                if denominator.is_finite() && denominator > 0.0 {
                    total_health / denominator
                } else {
                    0.0
                }
            } else {
                0.0
            };
        }
        Self {
            damage_factors,
            recovery_per_second: self.recovery_per_second + other.recovery_per_second,
            maximum_effect_time: self.maximum_effect_time.max(other.maximum_effect_time),
            total_health,
            required_harvest_level: self.required_harvest_level.max(other.required_harvest_level),
        }
    }

    fn ordinary_default() -> Self {
        Self {
            damage_factors: [0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0],
            recovery_per_second: 0.0,
            maximum_effect_time: 1.5,
            total_health: 1.0,
            required_harvest_level: 1,
        }
    }

    fn indestructible() -> Self {
        Self {
            damage_factors: [0.0; 7],
            recovery_per_second: 0.0,
            maximum_effect_time: 0.0,
            total_health: 1.0,
            required_harvest_level: u32::MAX,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialDefinition {
    pub id: u16,
    pub name: Arc<str>,
    pub path: Arc<str>,
    pub meta: bool,
    pub item_drop: ItemDescriptor,
    pub tillable_mod: u16,
    pub soil: bool,
    pub falling: bool,
    pub cascading: bool,
    pub collision_kind: CollisionKind,
    pub foreground_only: bool,
    pub supports_mods: bool,
    pub multi_colored: bool,
    pub blocks_liquid_flow: bool,
    pub damage: MaterialDamageProfile,
    pub light: MaterialLight,
}

/// Lighting part of `MaterialRenderProfile` (parseMaterialRenderProfile):
/// what `MaterialDatabase::foregroundLightTransparent`,
/// `backgroundLightTransparent` and `radiantLight` answer.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialLight {
    pub foreground_transparent: bool,
    pub background_transparent: bool,
    pub radiant: [f32; 3],
    /// `MaterialRenderProfile::multiColor`.
    pub multi_color: bool,
}

impl MaterialLight {
    /// A material without a render profile: transparent, no light.
    pub const NONE: Self = Self { foreground_transparent: true, background_transparent: true, radiant: [0.0; 3], multi_color: false };

    /// `jsonMerge(renderTemplate, renderParameters)` of a material or mod
    /// config; `None` without a `renderTemplate`.
    fn from_config(assets: &AssetDatabase, path: &str, value: &JsonValue) -> Result<Option<Self>> {
        let Some(template) = value.get("renderTemplate") else { return Ok(None) };
        let template = assets.fetch_json(path, template).with_context(|| format!("{path} renderTemplate"))?;
        let parameters = value.get("renderParameters");
        let get = |key: &str| parameters.and_then(|p| p.get(key)).or_else(|| template.get(key));
        let flag = |key: &str, default: bool| get(key).and_then(JsonValue::as_bool).unwrap_or(default);
        let transparent = flag("lightTransparent", false);
        let mut radiant = [0.0f32; 3];
        if let Some(color) = get("radiantLight").and_then(JsonValue::as_array) {
            for (channel, value) in radiant.iter_mut().zip(color) { *channel = value.as_f64().unwrap_or(0.0) as u8 as f32 / 255.0; }
        }
        Ok(Some(Self {
            foreground_transparent: flag("foregroundLightTransparent", transparent),
            background_transparent: flag("backgroundLightTransparent", transparent),
            radiant,
            multi_color: flag("multiColored", false),
        }))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModDefinition {
    pub id: u16,
    pub name: Arc<str>,
    pub path: Arc<str>,
    pub item_drop: ItemDescriptor,
    pub tilled: bool,
    pub breaks_with_tile: bool,
    pub damage: MaterialDamageProfile,
    /// `modRenderProfile->radiantLight`.
    pub radiant_light: [f32; 3],
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiquidEngineParameters {
    pub lateral_move_factor: f32,
    pub spread_overfill_up_factor: f32,
    pub spread_overfill_lateral_factor: f32,
    pub spread_overfill_down_factor: f32,
    pub pressure_equalize_factor: f32,
    pub pressure_move_factor: f32,
    pub maximum_pressure_level_imbalance: f32,
    pub minimum_liven_pressure_change: f32,
    pub minimum_liven_level_change: f32,
    pub minimum_liquid_level: f32,
    pub interact_transformation_level: f32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiquidDefinition {
    pub id: u8,
    pub name: Arc<str>,
    pub path: Arc<str>,
    pub tick_delta: u32,
    pub color: [u8; 4],
    pub radiant_light: [f32; 3],
    pub item_drop: ItemDescriptor,
    pub status_effects: Arc<[JsonValue]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "id", rename_all = "camelCase")]
pub enum LiquidInteractionResult {
    Material(u16),
    Liquid(u8),
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiquidMaterialInteraction {
    pub consume_liquid: f32,
    pub transform_to: u16,
    pub top_only: bool,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiquidModInteraction {
    pub consume_liquid: f32,
    pub transform_to: u16,
    pub top_only: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameplayDatabaseReport {
    pub material_files: usize,
    pub material_errors: usize,
    pub mod_files: usize,
    pub mod_errors: usize,
    pub liquid_files: usize,
    pub liquid_errors: usize,
}

/// Compact immutable Material/Mod/Liquid data shared by every World.
#[derive(Clone)]
pub struct GameplayDatabases {
    materials: Arc<[MaterialDefinition]>,
    material_index: Arc<[u16]>,
    material_names: Arc<BTreeMap<Arc<str>, u16>>,
    real_material_count: usize,

    mods: Arc<[ModDefinition]>,
    mod_index: Arc<[u16]>,
    mod_names: Arc<BTreeMap<Arc<str>, u16>>,

    liquids: Arc<[LiquidDefinition]>,
    liquid_index: Arc<[u16]>,
    liquid_names: Arc<BTreeMap<Arc<str>, u8>>,

    liquid_engine: LiquidEngineParameters,
    background_drain: f32,
    liquid_interactions: Arc<[(u16, LiquidInteractionResult)]>,
    liquid_material_interactions: Arc<[(u32, LiquidMaterialInteraction)]>,
    liquid_mod_interactions: Arc<[(u32, LiquidModInteraction)]>,
    report: GameplayDatabaseReport,
}

impl GameplayDatabases {
    pub fn compile(assets: &AssetDatabase) -> Result<Self> {
        let mut report = GameplayDatabaseReport::default();
        let mut materials = builtin_meta_materials();
        let mut material_names = BTreeMap::<Arc<str>, u16>::new();
        for definition in &materials {
            insert_unique_name(&mut material_names, definition.name.clone(), definition.id, "material")?;
        }
        let meta_config = assets.read_json("/metamaterials.config")
            .context("resolve /metamaterials.config")?;
        let meta_values = meta_config.as_array()
            .context("/metamaterials.config must be an array")?;
        for (index, value) in meta_values.iter().enumerate() {
            let id = required_u16(value, "materialId")
                .with_context(|| format!("/metamaterials.config[{index}].materialId"))?;
            if !(FIRST_META_MATERIAL_ID..FIRST_ENGINE_META_MATERIAL_ID).contains(&id) {
                bail!("configured metamaterial id {id} is outside 65000..65499");
            }
            if materials.iter().any(|existing| existing.id == id) {
                bail!("configured metamaterial id {id} conflicts with an engine metamaterial");
            }
            let raw_name = canonical_required_name(value, "name")?;
            let name: Arc<str> = Arc::from(format!("metamaterial:{raw_name}"));
            let collision_kind = CollisionKind::parse(
                value.get("collisionKind").and_then(JsonValue::as_str)
                    .context("configured metamaterial is missing collisionKind")?,
            )?;
            let definition = MaterialDefinition {
                id,
                name: name.clone(),
                path: Arc::from("/metamaterials.config"),
                meta: true,
                item_drop: ItemDescriptor::empty(),
                tillable_mod: NO_MOD_ID,
                soil: false,
                falling: false,
                cascading: false,
                collision_kind,
                light: MaterialLight::NONE,
                foreground_only: collision_kind != CollisionKind::Block,
                supports_mods: false,
                multi_colored: false,
                blocks_liquid_flow: value.get("blocksLiquidFlow").and_then(JsonValue::as_bool)
                    .unwrap_or(collision_kind.is_solid()),
                damage: MaterialDamageProfile::indestructible(),
            };
            insert_unique_name(&mut material_names, name, id, "material")?;
            materials.push(definition);
        }

        let mut material_interactions = BTreeMap::<u32, LiquidMaterialInteraction>::new();

        let material_paths = assets.scan_suffix(".material");
        report.material_files = material_paths.len();
        for path in material_paths {
            let value = match assets.read_json(&path) {
                Ok(value) => value,
                Err(error) => {
                    report.material_errors += 1;
                    tracing::warn!(asset = %path, %error, "material definition could not be read");
                    continue;
                }
            };
            match parse_material(assets, &path, value.as_ref()) {
                Ok((definition, interactions)) => {
                    if materials.iter().any(|existing| existing.id == definition.id) {
                        bail!("duplicate material id {} in {path}", definition.id);
                    }
                    insert_unique_name(&mut material_names, definition.name.clone(), definition.id, "material")?;
                    for (liquid, interaction) in interactions {
                        material_interactions.insert(liquid_material_key(liquid, definition.id), interaction);
                    }
                    materials.push(definition);
                }
                Err(error) => {
                    report.material_errors += 1;
                    tracing::warn!(asset = %path, error = %format!("{error:#}"), "material definition rejected");
                }
            }
        }
        materials.sort_unstable_by_key(|definition| definition.id);
        let real_material_count = materials.iter().filter(|definition| !definition.meta).count();
        if real_material_count == 0 {
            bail!("RustRoot could not compile any usable .material definitions");
        }
        let material_index = build_dense_index(materials.iter().map(|definition| definition.id))?;

        let mut mods = Vec::new();
        let mut mod_names = BTreeMap::<Arc<str>, u16>::new();
        mod_names.insert(Arc::from("metamod:none"), NO_MOD_ID);
        mod_names.insert(Arc::from("metamod:biome"), BIOME_MOD_ID);
        mod_names.insert(Arc::from("metamod:undergroundbiome"), UNDERGROUND_BIOME_MOD_ID);
        let mut mod_interactions = BTreeMap::<u32, LiquidModInteraction>::new();

        let mod_paths = assets.scan_suffix(".matmod");
        report.mod_files = mod_paths.len();
        for path in mod_paths {
            let value = match assets.read_json(&path) {
                Ok(value) => value,
                Err(error) => {
                    report.mod_errors += 1;
                    tracing::warn!(asset = %path, %error, "mod definition could not be read");
                    continue;
                }
            };
            match parse_mod(assets, &path, value.as_ref()) {
                Ok((definition, interactions)) => {
                    if mods.iter().any(|existing: &ModDefinition| existing.id == definition.id) {
                        bail!("duplicate mod id {} in {path}", definition.id);
                    }
                    insert_unique_name(&mut mod_names, definition.name.clone(), definition.id, "mod")?;
                    for (liquid, interaction) in interactions {
                        mod_interactions.insert(liquid_mod_key(liquid, definition.id), interaction);
                    }
                    mods.push(definition);
                }
                Err(error) => {
                    report.mod_errors += 1;
                    tracing::warn!(asset = %path, error = %format!("{error:#}"), "mod definition rejected");
                }
            }
        }
        mods.sort_unstable_by_key(|definition| definition.id);
        let mod_index = build_dense_index(mods.iter().map(|definition| definition.id))?;

        let liquid_config = assets.read_json("/liquids.config")
            .context("resolve /liquids.config")?;
        let liquid_engine = parse_liquid_engine_parameters(liquid_config.as_ref())?;
        let background_drain = required_f32(liquid_config.as_ref(), "backgroundDrain")?;
        if background_drain < 0.0 {
            bail!("/liquids.config.backgroundDrain must be non-negative");
        }

        let mut liquids = Vec::new();
        let mut liquid_names = BTreeMap::<Arc<str>, u8>::new();
        liquid_names.insert(Arc::from("empty"), EMPTY_LIQUID_ID);
        let mut liquid_interactions = BTreeMap::<u16, LiquidInteractionResult>::new();

        let liquid_paths = assets.scan_suffix(".liquid");
        report.liquid_files = liquid_paths.len();
        for path in liquid_paths {
            let value = match assets.read_json(&path) {
                Ok(value) => value,
                Err(error) => {
                    report.liquid_errors += 1;
                    tracing::warn!(asset = %path, %error, "liquid definition could not be read");
                    continue;
                }
            };
            match parse_liquid(&path, value.as_ref(), &material_names) {
                Ok((definition, interactions)) => {
                    if definition.id == EMPTY_LIQUID_ID {
                        bail!("liquid id 0 is reserved for empty liquid ({path})");
                    }
                    if liquids.iter().any(|existing: &LiquidDefinition| existing.id == definition.id) {
                        bail!("duplicate liquid id {} in {path}", definition.id);
                    }
                    insert_unique_name(&mut liquid_names, definition.name.clone(), definition.id, "liquid")?;
                    for (other, result) in interactions {
                        liquid_interactions.insert(liquid_pair_key(definition.id, other), result);
                    }
                    liquids.push(definition);
                }
                Err(error) => {
                    report.liquid_errors += 1;
                    tracing::warn!(asset = %path, error = %format!("{error:#}"), "liquid definition rejected");
                }
            }
        }
        liquids.sort_unstable_by_key(|definition| definition.id);
        if liquids.is_empty() {
            bail!("RustRoot could not compile any usable .liquid definitions");
        }
        let liquid_index = build_liquid_index(liquids.iter().map(|definition| definition.id))?;

        Ok(Self {
            materials: materials.into(),
            material_index: material_index.into(),
            material_names: Arc::new(material_names),
            real_material_count,
            mods: mods.into(),
            mod_index: mod_index.into(),
            mod_names: Arc::new(mod_names),
            liquids: liquids.into(),
            liquid_index: liquid_index.into(),
            liquid_names: Arc::new(liquid_names),
            liquid_engine,
            background_drain,
            liquid_interactions: liquid_interactions.into_iter().collect::<Vec<_>>().into(),
            liquid_material_interactions: material_interactions.into_iter().collect::<Vec<_>>().into(),
            liquid_mod_interactions: mod_interactions.into_iter().collect::<Vec<_>>().into(),
            report,
        })
    }

    pub fn material_count(&self) -> usize { self.real_material_count }
    pub fn meta_material_count(&self) -> usize { self.materials.len() - self.real_material_count }
    pub fn mod_count(&self) -> usize { self.mods.len() }
    pub fn liquid_count(&self) -> usize { self.liquids.len() }
    pub fn report(&self) -> GameplayDatabaseReport { self.report }

    pub fn material_id(&self, name: &str) -> Option<u16> {
        self.material_names.get(name.trim().to_ascii_lowercase().as_str()).copied()
    }

    pub fn mod_id(&self, name: &str) -> Option<u16> {
        self.mod_names.get(name.trim().to_ascii_lowercase().as_str()).copied()
    }

    pub fn liquid_id(&self, name: &str) -> Option<u8> {
        self.liquid_names.get(name.trim().to_ascii_lowercase().as_str()).copied()
    }

    pub fn material(&self, id: u16) -> Option<&MaterialDefinition> {
        dense_get(&self.materials, &self.material_index, id)
    }

    pub fn material_named(&self, name: &str) -> Option<&MaterialDefinition> {
        self.material_id(name).and_then(|id| self.material(id))
    }

    pub fn tile_mod(&self, id: u16) -> Option<&ModDefinition> {
        dense_get(&self.mods, &self.mod_index, id)
    }

    pub fn mod_named(&self, name: &str) -> Option<&ModDefinition> {
        self.mod_id(name).and_then(|id| self.tile_mod(id))
    }

    pub fn liquid(&self, id: u8) -> Option<&LiquidDefinition> {
        let index = *self.liquid_index.get(id as usize)?;
        (index != MISSING_DENSE_INDEX).then(|| &self.liquids[index as usize])
    }

    pub fn liquid_named(&self, name: &str) -> Option<&LiquidDefinition> {
        self.liquid_id(name).and_then(|id| self.liquid(id))
    }

    pub fn material_damage_profile(&self, id: u16) -> Option<MaterialDamageProfile> {
        self.material(id).map(|definition| definition.damage)
    }

    pub fn liquid_engine_parameters(&self) -> LiquidEngineParameters { self.liquid_engine }
    pub fn background_drain(&self) -> f32 { self.background_drain }

    /// Directional interaction: `target` is the liquid whose definition owns the rule.
    pub fn liquid_interaction(&self, target: u8, other: u8) -> Option<LiquidInteractionResult> {
        binary_lookup(&self.liquid_interactions, liquid_pair_key(target, other))
    }

    pub fn liquid_material_interaction(&self, liquid: u8, material: u16) -> Option<LiquidMaterialInteraction> {
        binary_lookup(&self.liquid_material_interactions, liquid_material_key(liquid, material))
    }

    pub fn liquid_mod_interaction(&self, liquid: u8, tile_mod: u16) -> Option<LiquidModInteraction> {
        binary_lookup(&self.liquid_mod_interactions, liquid_mod_key(liquid, tile_mod))
    }

    pub fn first_real_material(&self) -> Option<&MaterialDefinition> {
        self.materials.iter().find(|definition| !definition.meta)
    }
}

fn builtin_meta_materials() -> Vec<MaterialDefinition> {
    let mut values = vec![
        meta_material("metamaterial:empty", EMPTY_MATERIAL_ID, CollisionKind::None, false),
        meta_material("metamaterial:null", NULL_MATERIAL_ID, CollisionKind::Block, true),
        meta_material("metamaterial:structure", STRUCTURE_MATERIAL_ID, CollisionKind::Block, true),
        meta_material("metamaterial:biome", BIOME_MATERIAL_ID, CollisionKind::Block, true),
        meta_material("metamaterial:biome1", BIOME1_MATERIAL_ID, CollisionKind::Block, true),
        meta_material("metamaterial:biome2", BIOME2_MATERIAL_ID, CollisionKind::Block, true),
        meta_material("metamaterial:biome3", BIOME3_MATERIAL_ID, CollisionKind::Block, true),
        meta_material("metamaterial:biome4", BIOME4_MATERIAL_ID, CollisionKind::Block, true),
        meta_material("metamaterial:biome5", BIOME5_MATERIAL_ID, CollisionKind::Block, true),
        meta_material("metamaterial:boundary", BOUNDARY_MATERIAL_ID, CollisionKind::Slippery, true),
        meta_material("metamaterial:objectsolid", OBJECT_SOLID_MATERIAL_ID, CollisionKind::Block, true),
        meta_material("metamaterial:objectplatform", OBJECT_PLATFORM_MATERIAL_ID, CollisionKind::Platform, false),
    ];
    values.sort_unstable_by_key(|definition| definition.id);
    values
}

fn meta_material(name: &'static str, id: u16, collision_kind: CollisionKind, blocks_liquid_flow: bool) -> MaterialDefinition {
    MaterialDefinition {
        id,
        name: Arc::from(name),
        path: Arc::from("<engine>"),
        meta: true,
        item_drop: ItemDescriptor::empty(),
        tillable_mod: NO_MOD_ID,
        soil: false,
        falling: false,
        cascading: false,
        collision_kind,
        // MaterialDatabase::*LightTransparent: StructureMaterialId is opaque.
        light: MaterialLight { foreground_transparent: id != STRUCTURE_MATERIAL_ID, background_transparent: id != STRUCTURE_MATERIAL_ID, ..MaterialLight::NONE },
        foreground_only: collision_kind != CollisionKind::Block,
        supports_mods: false,
        multi_colored: false,
        blocks_liquid_flow,
        damage: MaterialDamageProfile::indestructible(),
    }
}

fn parse_material(
    assets: &AssetDatabase,
    path: &str,
    value: &JsonValue,
) -> Result<(MaterialDefinition, Vec<(u8, LiquidMaterialInteraction)>)> {
    let id = required_u16(value, "materialId")?;
    if id >= FIRST_META_MATERIAL_ID {
        bail!("materialId {id} is outside the real material range");
    }
    let name = canonical_required_name(value, "materialName")?;
    let collision_kind = CollisionKind::parse(value.get("collisionKind").and_then(JsonValue::as_str).unwrap_or("block"))?;
    let falling = value.get("falling").and_then(JsonValue::as_bool).unwrap_or(false);
    let cascading = value.get("cascading").and_then(JsonValue::as_bool).unwrap_or(false);
    let item_drop = string_item_drop(value.get("itemDrop"))?;
    let damage = resolve_damage_profile(assets, value, "requiredHarvestLevel")?;
    let light = MaterialLight::from_config(assets, path, value).unwrap_or_else(|error| {
        tracing::warn!(material = path, error = %format!("{error:#}"), "material render profile could not be read");
        None
    }).unwrap_or(MaterialLight::NONE);

    let mut interactions = Vec::new();
    for (index, interaction) in optional_array(value, "liquidInteractions")?.iter().enumerate() {
        let liquid = required_u8(interaction, "liquidId")
            .with_context(|| format!("liquidInteractions[{index}].liquidId"))?;
        let consume_liquid = optional_f32(interaction, "consumeLiquid", 0.0)?;
        if consume_liquid < 0.0 {
            bail!("liquidInteractions[{index}].consumeLiquid must be non-negative");
        }
        interactions.push((liquid, LiquidMaterialInteraction {
            consume_liquid,
            transform_to: optional_u16(interaction, "transformMaterialId", NULL_MATERIAL_ID)?,
            top_only: interaction.get("topOnly").and_then(JsonValue::as_bool).unwrap_or(false),
        }));
    }

    Ok((MaterialDefinition {
        id,
        name: Arc::from(name),
        path: Arc::from(path),
        meta: false,
        item_drop,
        tillable_mod: optional_u16(value, "tillableMod", NO_MOD_ID)?,
        soil: value.get("soil").and_then(JsonValue::as_bool).unwrap_or(false),
        falling,
        cascading,
        collision_kind,
        foreground_only: value.get("foregroundOnly").and_then(JsonValue::as_bool)
            .unwrap_or(collision_kind != CollisionKind::Block),
        supports_mods: value.get("supportsMods").and_then(JsonValue::as_bool)
            .unwrap_or(!(falling || cascading || collision_kind != CollisionKind::Block)),
        multi_colored: light.multi_color,
        light,
        blocks_liquid_flow: value.get("blocksLiquidFlow").and_then(JsonValue::as_bool)
            .unwrap_or(collision_kind.is_solid()),
        damage,
    }, interactions))
}

fn parse_mod(
    assets: &AssetDatabase,
    path: &str,
    value: &JsonValue,
) -> Result<(ModDefinition, Vec<(u8, LiquidModInteraction)>)> {
    let id = required_u16(value, "modId")?;
    if id >= FIRST_META_MOD_ID {
        bail!("modId {id} is outside the real mod range");
    }
    let name = canonical_required_name(value, "modName")?;
    let mut interactions = Vec::new();
    for (index, interaction) in optional_array(value, "liquidInteractions")?.iter().enumerate() {
        let liquid = required_u8(interaction, "liquidId")
            .with_context(|| format!("liquidInteractions[{index}].liquidId"))?;
        let consume_liquid = optional_f32(interaction, "consumeLiquid", 0.0)?;
        if consume_liquid < 0.0 {
            bail!("liquidInteractions[{index}].consumeLiquid must be non-negative");
        }
        interactions.push((liquid, LiquidModInteraction {
            consume_liquid,
            transform_to: optional_u16(interaction, "transformModId", NO_MOD_ID)?,
            top_only: interaction.get("topOnly").and_then(JsonValue::as_bool).unwrap_or(false),
        }));
    }

    Ok((ModDefinition {
        id,
        name: Arc::from(name),
        path: Arc::from(path),
        item_drop: string_item_drop(value.get("itemDrop"))?,
        tilled: value.get("tilled").and_then(JsonValue::as_bool).unwrap_or(false),
        breaks_with_tile: value.get("breaksWithTile").and_then(JsonValue::as_bool).unwrap_or(false),
        damage: resolve_damage_profile(assets, value, "harvestLevel")?,
        radiant_light: MaterialLight::from_config(assets, path, value).ok().flatten().map_or([0.0; 3], |light| light.radiant),
    }, interactions))
}

fn parse_liquid(
    path: &str,
    value: &JsonValue,
    material_names: &BTreeMap<Arc<str>, u16>,
) -> Result<(LiquidDefinition, Vec<(u8, LiquidInteractionResult)>)> {
    let id = required_u8(value, "liquidId")?;
    let name = canonical_required_name(value, "name")?;
    let color = parse_color(value.get("color").context("liquid is missing color")?, true)?;
    let radiant_light = match value.get("radiantLight") {
        Some(value) => {
            let values = parse_color(value, false)?;
            [values[0] as f32 / 255.0, values[1] as f32 / 255.0, values[2] as f32 / 255.0]
        }
        None => [0.0; 3],
    };
    let status_effects = optional_array(value, "statusEffects")?.to_vec();
    let mut interactions = Vec::new();
    for (index, interaction) in optional_array(value, "interactions")?.iter().enumerate() {
        let other = required_u8(interaction, "liquid")
            .with_context(|| format!("interactions[{index}].liquid"))?;
        let result = if let Some(material_name) = interaction.get("materialResult").and_then(JsonValue::as_str) {
            let canonical = material_name.trim().to_ascii_lowercase();
            let material = material_names.get(canonical.as_str()).copied()
                .with_context(|| format!("interactions[{index}] references unknown materialResult '{material_name}'"))?;
            LiquidInteractionResult::Material(material)
        } else if let Some(liquid) = interaction.get("liquidResult") {
            LiquidInteractionResult::Liquid(parse_u8(liquid)
                .with_context(|| format!("interactions[{index}].liquidResult"))?)
        } else {
            bail!("interactions[{index}] must specify materialResult or liquidResult");
        };
        interactions.push((other, result));
    }

    Ok((LiquidDefinition {
        id,
        name: Arc::from(name),
        path: Arc::from(path),
        tick_delta: required_u32(value, "tickDelta")?,
        color,
        radiant_light,
        item_drop: ItemDescriptor::parse(value.get("itemDrop").unwrap_or(&JsonValue::Null))?,
        status_effects: status_effects.into(),
    }, interactions))
}

fn parse_liquid_engine_parameters(config: &JsonValue) -> Result<LiquidEngineParameters> {
    let parameters = config.get("liquidEngineParameters")
        .context("/liquids.config is missing liquidEngineParameters")?;
    let parsed = LiquidEngineParameters {
        lateral_move_factor: required_f32(parameters, "lateralMoveFactor")?,
        spread_overfill_up_factor: required_f32(parameters, "spreadOverfillUpFactor")?,
        spread_overfill_lateral_factor: required_f32(parameters, "spreadOverfillLateralFactor")?,
        spread_overfill_down_factor: required_f32(parameters, "spreadOverfillDownFactor")?,
        pressure_equalize_factor: required_f32(parameters, "pressureEqualizeFactor")?,
        pressure_move_factor: required_f32(parameters, "pressureMoveFactor")?,
        maximum_pressure_level_imbalance: required_f32(parameters, "maximumPressureLevelImbalance")?,
        minimum_liven_pressure_change: required_f32(parameters, "minimumLivenPressureChange")?,
        minimum_liven_level_change: required_f32(parameters, "minimumLivenLevelChange")?,
        minimum_liquid_level: required_f32(parameters, "minimumLiquidLevel")?,
        interact_transformation_level: required_f32(parameters, "interactTransformationLevel")?,
    };
    if [
        parsed.lateral_move_factor,
        parsed.spread_overfill_up_factor,
        parsed.spread_overfill_lateral_factor,
        parsed.spread_overfill_down_factor,
        parsed.pressure_equalize_factor,
        parsed.pressure_move_factor,
        parsed.maximum_pressure_level_imbalance,
        parsed.minimum_liven_pressure_change,
        parsed.minimum_liven_level_change,
        parsed.minimum_liquid_level,
        parsed.interact_transformation_level,
    ].iter().any(|value| !value.is_finite() || *value < 0.0) {
        bail!("liquid engine parameters must be finite and non-negative");
    }
    Ok(parsed)
}

fn resolve_damage_profile(assets: &AssetDatabase, owner: &JsonValue, harvest_key: &str) -> Result<MaterialDamageProfile> {
    let damage_path = owner.get("damageTable").and_then(JsonValue::as_str)
        .unwrap_or("/tiles/defaultDamage.config");
    let damage = assets.read_json(damage_path)
        .with_context(|| format!("resolve damage table {damage_path}"))?;
    let factors = damage.get("damageFactors").and_then(JsonValue::as_object)
        .context("damage table is missing damageFactors")?;
    let mut profile = MaterialDamageProfile::ordinary_default();
    for (index, name) in ["protected", "plantish", "blockish", "beamish", "explosive", "fire", "tilling"]
        .into_iter().enumerate()
    {
        profile.damage_factors[index] = factors.get(name).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
    }
    profile.recovery_per_second = damage.get("damageRecovery").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
    profile.maximum_effect_time = damage.get("maximumEffectTime").and_then(JsonValue::as_f64).unwrap_or(1.5) as f32;
    profile.total_health = owner.get("health").and_then(JsonValue::as_f64)
        .or_else(|| damage.get("totalHealth").and_then(JsonValue::as_f64)).unwrap_or(1.0) as f32;
    profile.required_harvest_level = match owner.get(harvest_key).filter(|value| !value.is_null()) {
        Some(value) => value.star_u64(),
        None => match damage.get("harvestLevel").filter(|value| !value.is_null()) {
            Some(value) => value.star_u64(),
            None => Ok(1),
        },
    }?
    .try_into()?;

    // Vanilla permits zero-health material-mod damage components. They are
    // combined with the underlying material profile before damage is applied,
    // so rejecting them during Root compilation discards valid stock assets.
    if !profile.total_health.is_finite() || profile.total_health < 0.0 {
        bail!("damage totalHealth must be finite and non-negative");
    }
    if !profile.maximum_effect_time.is_finite() || profile.maximum_effect_time < 0.0 {
        bail!("maximumEffectTime must be finite and non-negative");
    }
    if !profile.recovery_per_second.is_finite() || profile.recovery_per_second < 0.0 {
        bail!("damageRecovery must be finite and non-negative");
    }
    if profile.damage_factors.iter().any(|value| !value.is_finite() || *value < 0.0) {
        bail!("damage factors must be finite and non-negative");
    }
    Ok(profile)
}

fn string_item_drop(value: Option<&JsonValue>) -> Result<ItemDescriptor> {
    match value {
        None | Some(JsonValue::Null) => Ok(ItemDescriptor::empty()),
        Some(JsonValue::String(value)) if value.is_empty() => Ok(ItemDescriptor::empty()),
        Some(JsonValue::String(value)) => ItemDescriptor::parse(&JsonValue::String(value.clone())),
        Some(other) => bail!("itemDrop must be a string for material/mod definitions; got {other}"),
    }
}

/// The asset's name as written (Vanilla reports it unchanged, e.g.
/// `metamaterial:lockedDoor`); lookups use the lowercase key that
/// `insert_unique_name` stores.
fn canonical_required_name<'a>(value: &'a JsonValue, key: &str) -> Result<String> {
    let name = value.get(key).and_then(JsonValue::as_str)
        .with_context(|| format!("missing string {key}"))?
        .trim().to_owned();
    if name.is_empty() { bail!("{key} must not be empty"); }
    Ok(name)
}

fn insert_unique_name<T: Copy + PartialEq + std::fmt::Display>(
    names: &mut BTreeMap<Arc<str>, T>,
    name: Arc<str>,
    id: T,
    kind: &str,
) -> Result<()> {
    let name: Arc<str> = Arc::from(name.to_ascii_lowercase());
    if let Some(previous) = names.insert(name.clone(), id) {
        if previous != id {
            bail!("duplicate {kind} name '{name}' maps to both {previous} and {id}");
        }
    }
    Ok(())
}

fn build_dense_index(ids: impl IntoIterator<Item = u16>) -> Result<Vec<u16>> {
    let mut index = vec![MISSING_DENSE_INDEX; u16::MAX as usize + 1];
    for (position, id) in ids.into_iter().enumerate() {
        let position = u16::try_from(position).context("gameplay definition table exceeds u16 index capacity")?;
        if index[id as usize] != MISSING_DENSE_INDEX {
            bail!("duplicate dense id {id}");
        }
        index[id as usize] = position;
    }
    Ok(index)
}

fn build_liquid_index(ids: impl IntoIterator<Item = u8>) -> Result<Vec<u16>> {
    let mut index = vec![MISSING_DENSE_INDEX; u8::MAX as usize + 1];
    for (position, id) in ids.into_iter().enumerate() {
        let position = u16::try_from(position).context("liquid table exceeds u16 index capacity")?;
        if index[id as usize] != MISSING_DENSE_INDEX {
            bail!("duplicate liquid id {id}");
        }
        index[id as usize] = position;
    }
    Ok(index)
}

fn dense_get<'a, T>(values: &'a [T], index: &[u16], id: u16) -> Option<&'a T> {
    let position = *index.get(id as usize)?;
    (position != MISSING_DENSE_INDEX).then(|| &values[position as usize])
}

fn binary_lookup<T: Copy, K: Ord + Copy>(values: &[(K, T)], key: K) -> Option<T> {
    values.binary_search_by_key(&key, |(stored, _)| *stored).ok().map(|index| values[index].1)
}

fn liquid_pair_key(target: u8, other: u8) -> u16 {
    ((target as u16) << 8) | other as u16
}

fn liquid_material_key(liquid: u8, material: u16) -> u32 {
    ((liquid as u32) << 16) | material as u32
}

fn liquid_mod_key(liquid: u8, tile_mod: u16) -> u32 {
    ((liquid as u32) << 16) | tile_mod as u32
}

fn optional_array<'a>(value: &'a JsonValue, key: &str) -> Result<&'a [JsonValue]> {
    match value.get(key) {
        None | Some(JsonValue::Null) => Ok(&[]),
        Some(JsonValue::Array(values)) => Ok(values),
        Some(_) => bail!("{key} must be an array"),
    }
}

fn parse_color(value: &JsonValue, alpha: bool) -> Result<[u8; 4]> {
    let values = value.as_array().context("color must be an array")?;
    let required = if alpha { 4 } else { 3 };
    if values.len() != required {
        bail!("color must contain exactly {required} channels");
    }
    let mut result = [0, 0, 0, 255];
    for (index, value) in values.iter().enumerate() {
        result[index] = parse_u8(value).with_context(|| format!("color[{index}]"))?;
    }
    Ok(result)
}

fn required_u8(value: &JsonValue, key: &str) -> Result<u8> {
    parse_u8(value.get(key).with_context(|| format!("missing {key}"))?)
}

fn required_u16(value: &JsonValue, key: &str) -> Result<u16> {
    parse_u16(value.get(key).with_context(|| format!("missing {key}"))?)
}

fn optional_u16(value: &JsonValue, key: &str, default: u16) -> Result<u16> {
    value.get(key).map(parse_u16).transpose().map(|value| value.unwrap_or(default))
}

fn required_u32(value: &JsonValue, key: &str) -> Result<u32> {
    value
        .get(key)
        .with_context(|| format!("missing unsigned integer {key}"))?
        .star_u32()
        .with_context(|| format!("{key} must be readable with Vanilla Json::getUInt semantics"))
}

fn required_f32(value: &JsonValue, key: &str) -> Result<f32> {
    value
        .get(key)
        .with_context(|| format!("missing number {key}"))?
        .star_f32()
        .with_context(|| format!("{key} must be numeric and finite"))
}

fn optional_f32(value: &JsonValue, key: &str, default: f32) -> Result<f32> {
    match value.get(key) {
        None => Ok(default),
        Some(value) => value
            .star_f32()
            .with_context(|| format!("{key} must be numeric and finite")),
    }
}

fn parse_u8(value: &JsonValue) -> Result<u8> {
    Ok(u8::try_from(value.star_u64()?)?)
}

fn parse_u16(value: &JsonValue) -> Result<u16> {
    Ok(u16::try_from(value.star_u64()?)?)
}

/// `ItemDescriptor(Json)`: `getInt` stored as `uint64_t`, so a negative count
/// is a huge one, which an item then cuts to its maxStack.
fn parse_item_count(value: &JsonValue) -> Result<u64> {
    star_uint_cast(value).context("item count must be a number")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_numeric_accessors_accept_float_tokens_at_typed_call_sites() {
        assert_eq!(parse_u8(&serde_json::json!(7.9)).unwrap(), 7);
        assert_eq!(required_u32(&serde_json::json!({"value": 12.0}), "value").unwrap(), 12);
    }

    #[test]
    fn item_descriptor_accepts_vanilla_shapes() {
        let string = ItemDescriptor::parse(&JsonValue::String("dirtmaterial".into())).unwrap();
        assert_eq!(string.name.as_ref(), "dirtmaterial");
        assert_eq!(string.count, 1);

        let array = ItemDescriptor::parse(&serde_json::json!(["copperore", 4, {"level": 2}])).unwrap();
        assert_eq!(array.count, 4);
        assert_eq!(array.parameters["level"], 2);

        let object = ItemDescriptor::parse(&serde_json::json!({"item": "water", "count": 3, "data": {}})).unwrap();
        assert_eq!(object.name.as_ref(), "water");
        assert_eq!(object.count, 3);
    }

    #[test]
    fn tile_damage_sum_preserves_bundled_left_only_factor_quirk() {
        let left = MaterialDamageProfile {
            damage_factors: [0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            recovery_per_second: 1.0,
            maximum_effect_time: 1.25,
            total_health: 4.0,
            required_harvest_level: 1,
        };
        let right = MaterialDamageProfile {
            damage_factors: [0.0, 4.0, 3.0, 0.0, 0.0, 0.0, 0.0],
            recovery_per_second: 2.0,
            maximum_effect_time: 2.0,
            total_health: 6.0,
            required_harvest_level: 2,
        };
        let sum = left.sum(right);
        assert_eq!(sum.total_health(), 10.0);
        assert_eq!(sum.recovery_per_second(), 3.0);
        assert_eq!(sum.required_harvest_level(), 2);
        assert_eq!(sum.damage_factor(TileDamageType::Blockish), 0.0);
        assert!((sum.damage_factor(TileDamageType::Plantish) - (20.0 / 7.0)).abs() < 0.0001);
    }

    #[test]
    fn zero_health_damage_keeps_vanilla_ieee_division_semantics() {
        let profile = MaterialDamageProfile {
            damage_factors: [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0],
            recovery_per_second: 0.0,
            maximum_effect_time: 1.5,
            total_health: 0.0,
            required_harvest_level: 1,
        };
        assert!(profile.damage_fraction(TileDamageType::Beamish, 1.0).is_infinite());
        assert!(profile.damage_fraction(TileDamageType::Protected, 1.0).is_nan());
    }

    #[test]
    fn directional_liquid_pair_key_does_not_alias() {
        assert_ne!(liquid_pair_key(1, 2), liquid_pair_key(2, 1));
    }

    #[test]
    fn dense_index_handles_high_meta_material_ids() {
        let index = build_dense_index([1, OBJECT_PLATFORM_MATERIAL_ID, EMPTY_MATERIAL_ID]).unwrap();
        assert_eq!(index[1], 0);
        assert_eq!(index[OBJECT_PLATFORM_MATERIAL_ID as usize], 1);
        assert_eq!(index[EMPTY_MATERIAL_ID as usize], 2);
    }
}
