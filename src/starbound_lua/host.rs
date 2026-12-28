//! Backend-neutral implementation of the Starbound base Lua namespaces.
//!
//! VM adapters should be deliberately boring: convert VM values to JSON-ish
//! arguments, call this host, and convert the result back.  Gameplay semantics
//! live here so RustLua, PUC Lua, Luau and Pluto cannot drift independently.

use crate::{
    assets::{image_metadata, star_json::{find_star_json, star_json_text}, AssetDatabase},
    entity::EntityDatabases,
    item::{ItemDatabase, TreasureDatabase},
    root::{collections, ItemDescriptor},
    starbound_lua::{convert, name_generator::PatternedNameGenerator, require::AssetLuaModuleCache},
    world::vanilla_storage::VersionedJson,
    worldgen::{
        random::{process_nrand, process_u64, utility_f64, utility_hash64, StaticPart},
        WorldgenDatabases,
    },
};
use anyhow::{bail, Context, Result};
use serde_json::{Map as JsonMap, Number as JsonNumber, Value as JsonValue};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock},
};

static STARBOUND_LOG_MAP: OnceLock<Mutex<BTreeMap<String, String>>> = OnceLock::new();

/// Root callbacks safe during `ItemDatabase` construction.  Procedural item
/// builders run before the process-wide `RustRoot` has finished compiling
/// Treasure / Entity / Worldgen databases, so their Root surface must remain
/// deliberately smaller rather than exposing callbacks that cannot be served.
pub const BOOTSTRAP_ROOT_CALLBACKS: &[&str] = &[
    "assetJson",
    "evalFunction",
    "evalFunction2",
    "imageSize",
    "imageSpaces",
    "nonEmptyRegion",
    "makeCurrentVersionedJson",
    "loadVersionedJson",
    "recipesForItem",
    "itemType",
    "itemTags",
    "itemHasTag",
    "itemConfig",
    "createItem",
    "liquidStatusEffects",
    "generateName",
    "materialConfig",
    "modConfig",
    "liquidConfig",
    "liquidName",
    "liquidId",
    "materialHealth",
    "treeStemDirectory",
    "treeFoliageDirectory",
    "itemDescriptorsMatch",
    "projectileConfig",
    "projectileGravityMultiplier",
    "tenantConfig",
    "getMatchingTenants",
    "questConfig",
    "systemObjectTypeConfig",
];

/// name -> asset path for one asset extension, keyed by a config field
/// (TenantDatabase "name", QuestTemplateDatabase "id", ProjectileDatabase
/// "projectileName"). Built once per process on first use.
fn asset_index(assets: &AssetDatabase, suffix: &'static str, key: &'static str) -> Arc<BTreeMap<String, String>> {
    static INDEXES: std::sync::OnceLock<std::sync::Mutex<BTreeMap<&'static str, Arc<BTreeMap<String, String>>>>> = std::sync::OnceLock::new();
    let cache = INDEXES.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()));
    if let Some(index) = cache.lock().ok().and_then(|c| c.get(suffix).cloned()) { return index; }
    let mut index = BTreeMap::new();
    for path in assets.scan_suffix(suffix) {
        let Ok(config) = assets.read_json(&path) else { continue; };
        if let Some(name) = config.get(key).and_then(JsonValue::as_str) {
            if index.contains_key(name) { tracing::error!(%name, %path, "{suffix} defined twice"); continue; }
            index.insert(name.to_owned(), path);
        }
    }
    let index = Arc::new(index);
    if let Ok(mut c) = cache.lock() { c.insert(suffix, index.clone()); }
    index
}

/// Root callbacks backed by the fully constructed pure-Rust gameplay services.
/// This is the surface reported as normal Vanilla gameplay coverage.
pub const IMPLEMENTED_ROOT_CALLBACKS: &[&str] = &[
    "assetJson",
    "monsterSkillParameter",
    "npcVariant",
    "npcPortrait",
    "monsterPortrait",
    "elementalResistance",
    "evalFunction",
    "evalFunction2",
    "imageSize",
    "imageSpaces",
    "nonEmptyRegion",
    "makeCurrentVersionedJson",
    "loadVersionedJson",
    "npcConfig",
    "recipesForItem",
    "itemType",
    "itemTags",
    "itemHasTag",
    "itemConfig",
    "createItem",
    "liquidStatusEffects",
    "generateName",
    "isTreasurePool",
    "createTreasure",
    "materialConfig",
    "modConfig",
    "liquidConfig",
    "liquidName",
    "liquidId",
    "materialHealth",
    "treeStemDirectory",
    "treeFoliageDirectory",
    "dungeonMetadata",
    "itemDescriptorsMatch",
    "monsterParameters",
    "monsterMovementSettings",
    "techType",
    "hasTech",
    "techConfig",
    "materialMiningSound",
    "materialFootstepSound",
    "createBiome",
    "collection",
    "collectables",
    "projectileConfig",
    "projectileGravityMultiplier",
    "tenantConfig",
    "getMatchingTenants",
    "questConfig",
    "systemObjectTypeConfig",
];

#[derive(Clone)]
pub struct StarboundBaseHost {
    assets: Arc<AssetDatabase>,
    items: Arc<ItemDatabase>,
    names: Arc<PatternedNameGenerator>,
    modules: Arc<AssetLuaModuleCache>,
}

impl StarboundBaseHost {
    pub(crate) fn item_database(&self) -> &Arc<ItemDatabase> { &self.items }

    pub fn from_item_database(items: &ItemDatabase) -> Self {
        Self {
            assets: Arc::clone(items.assets_arc()),
            items: Arc::new(items.clone()),
            names: Arc::clone(items.name_generator_arc()),
            modules: Arc::clone(items.lua_module_cache()),
        }
    }

    pub fn from_shared_items(items: Arc<ItemDatabase>) -> Self {
        Self {
            assets: Arc::clone(items.assets_arc()),
            names: Arc::clone(items.name_generator_arc()),
            modules: Arc::clone(items.lua_module_cache()),
            items,
        }
    }

    pub fn assets(&self) -> &Arc<AssetDatabase> {
        &self.assets
    }

    pub fn modules(&self) -> &Arc<AssetLuaModuleCache> {
        &self.modules
    }

    /// Dispatch a callback from the canonical base `root` namespace.
    ///
    /// This is intentionally limited to services available while ItemDatabase
    /// is being constructed. Root callbacks that require later databases
    /// (Treasure, full NPC authority, Celestial, etc.) are installed by richer
    /// contexts after RustRoot exists; they must not be faked here.
    pub fn call_root(&self, callback: &str, arguments: &[JsonValue]) -> Result<JsonValue> {
        match callback {
            "assetJson" => {
                let path = &*string_arg(arguments, 0, callback)?;
                Ok(self.assets.read_json(path)?.as_ref().clone())
            }
            "evalFunction" => {
                let name = &*string_arg(arguments, 0, callback)?;
                let value = number_arg(arguments, 1, callback)?;
                Ok(number_json(self.items.functions().evaluate(name, value)?)?)
            }
            "evalFunction2" => {
                let name = &*string_arg(arguments, 0, callback)?;
                let x = number_arg(arguments, 1, callback)?;
                let y = number_arg(arguments, 2, callback)?;
                Ok(number_json(self.items.functions().evaluate2(name, x, y)?)?)
            }
            "imageSize" => {
                let path = &*string_arg(arguments, 0, callback)?;
                let [width, height] = image_metadata::image_size(self.assets.as_ref(), path)?;
                Ok(JsonValue::Array(vec![JsonValue::from(width), JsonValue::from(height)]))
            }
            "imageSpaces" => {
                let path = &*string_arg(arguments, 0, callback)?;
                let position = vec2_f32_arg(arguments, 1, callback)?;
                let fill_limit = number_arg(arguments, 2, callback)? as f32;
                let flip = bool_arg(arguments, 3, callback)?;
                Ok(JsonValue::Array(
                    image_metadata::image_spaces(self.assets.as_ref(), path, position, fill_limit, flip)?
                        .into_iter()
                        .map(|space| JsonValue::Array(vec![space.x.into(), space.y.into()]))
                        .collect(),
                ))
            }
            "nonEmptyRegion" => {
                let path = string_arg(arguments, 0, callback)?;
                Ok(serde_json::json!(image_metadata::non_empty_region(self.assets.as_ref(), &path)?))
            }
            "makeCurrentVersionedJson" => {
                let identifier = string_arg(arguments, 0, callback)?;
                Ok(VersionedJson::current(&self.assets, &identifier, value_arg(arguments, 1, callback)?.clone())?.to_json())
            }
            // Records of older versions are read as they are (`vanilla_storage`).
            "loadVersionedJson" => {
                let expected = string_arg(arguments, 1, callback)?;
                let record = VersionedJson::from_json(value_arg(arguments, 0, callback)?)?;
                if record.identifier != expected {
                    bail!("VersionedJson identifier mismatch, expected '{expected}' but got '{}'", record.identifier);
                }
                Ok(record.content)
            }
            "recipesForItem" => {
                let name = &*string_arg(arguments, 0, callback)?;
                Ok(JsonValue::Array(
                    self.items
                        .recipes()
                        .recipes_for_output(name)
                        .into_iter()
                        .map(|recipe| recipe.to_json())
                        .collect(),
                ))
            }
            "itemType" => {
                let name = &*string_arg(arguments, 0, callback)?;
                Ok(JsonValue::String(self.items.item_type(name)?.name().to_owned()))
            }
            "itemTags" => {
                let name = &*string_arg(arguments, 0, callback)?;
                Ok(JsonValue::Array(
                    self.items
                        .item_tags(name)?
                        .into_iter()
                        .map(JsonValue::String)
                        .collect(),
                ))
            }
            "itemHasTag" => {
                let name = &*string_arg(arguments, 0, callback)?;
                let tag = &*string_arg(arguments, 1, callback)?;
                Ok(JsonValue::Bool(self.items.item_has_tag(name, tag)?))
            }
            "itemConfig" => {
                let descriptor = ItemDescriptor::parse(value_arg(arguments, 0, callback)?)?;
                let level = optional_number_arg(arguments, 1, callback)?;
                let seed = optional_u64_arg(arguments, 2, callback)?;
                if !self.items.contains(descriptor.name()) {
                    // Literal Vanilla semantics: unknown descriptor returns
                    // Json null, which the Vanilla Lua dialect exposes as nil.
                    return Ok(JsonValue::Null);
                }
                Ok(self.items.resolve_config(&descriptor, level, seed)?.to_root_json())
            }
            "createItem" => {
                let descriptor = ItemDescriptor::parse(value_arg(arguments, 0, callback)?)?;
                let level = optional_number_arg(arguments, 1, callback)?;
                let seed = optional_u64_arg(arguments, 2, callback)?;
                Ok(self
                    .items
                    .create_with_context(&descriptor, level, seed)?
                    .descriptor()
                    .to_json())
            }
            "liquidStatusEffects" => {
                let liquid_id = u8_integer_arg(arguments, 0, callback)?;
                Ok(self
                    .items
                    .gameplay()
                    .liquid(liquid_id)
                    .map(|liquid| JsonValue::Array(liquid.status_effects.iter().cloned().collect()))
                    .unwrap_or(JsonValue::Null))
            }
            "materialConfig" => {
                let name = &*string_arg(arguments, 0, callback)?;
                let material_id = self.items.gameplay().material_id(name)
                    .with_context(|| format!("invalid material name '{name}'"))?;
                // Vanilla materialPath/materialConfig return empty Maybe values
                // for meta materials, so root.materialConfig(meta) is JSON null.
                let Some(material) = self.items.gameplay().material(material_id) else {
                    return Ok(JsonValue::Null);
                };
                if material.meta {
                    return Ok(JsonValue::Null);
                }
                let config = self.assets.read_json(material.path.as_ref())?;
                Ok(serde_json::json!({
                    "path": material.path.as_ref(),
                    "config": config.as_ref(),
                }))
            }
            "modConfig" => {
                let name = &*string_arg(arguments, 0, callback)?;
                let mod_id = self.items.gameplay().mod_id(name)
                    .with_context(|| format!("invalid mod name '{name}'"))?;
                // Engine meta-mods have names/ids but no backing asset path.
                let Some(tile_mod) = self.items.gameplay().tile_mod(mod_id) else {
                    return Ok(JsonValue::Null);
                };
                let config = self.assets.read_json(tile_mod.path.as_ref())?;
                Ok(serde_json::json!({
                    "path": tile_mod.path.as_ref(),
                    "config": config.as_ref(),
                }))
            }
            "liquidConfig" => {
                let Some(liquid_id) = liquid_id_from_value(value_arg(arguments, 0, callback)?, self.items.gameplay(), callback)? else {
                    // Vanilla returns JSON null when the Lua value is neither a
                    // uint8-compatible id nor a string.
                    return Ok(JsonValue::Null);
                };
                let Some(liquid) = self.items.gameplay().liquid(liquid_id) else {
                    return Ok(JsonValue::Null);
                };
                let config = self.assets.read_json(liquid.path.as_ref())?;
                Ok(serde_json::json!({
                    "path": liquid.path.as_ref(),
                    "config": config.as_ref(),
                }))
            }
            "liquidName" => {
                let liquid_id = u8_integer_arg(arguments, 0, callback)?;
                if liquid_id == crate::root::gameplay::EMPTY_LIQUID_ID {
                    return Ok(JsonValue::String("empty".to_owned()));
                }
                let liquid = self.items.gameplay().liquid(liquid_id)
                    .with_context(|| format!("invalid liquid id {liquid_id}"))?;
                Ok(JsonValue::String(liquid.name.to_string()))
            }
            "liquidId" => {
                let name = &*string_arg(arguments, 0, callback)?;
                let liquid_id = self.items.gameplay().liquid_id(name)
                    .with_context(|| format!("invalid liquid name '{name}'"))?;
                Ok(JsonValue::from(liquid_id))
            }
            "materialHealth" => {
                let name = &*string_arg(arguments, 0, callback)?;
                let material_id = self.items.gameplay().material_id(name)
                    .with_context(|| format!("invalid material name '{name}'"))?;
                let health = self.items.gameplay().material_damage_profile(material_id)
                    .with_context(|| format!("material '{name}' has no damage profile"))?
                    .total_health();
                number_json(f64::from(health))
            }
            "generateName" => {
                let rules_asset = &*string_arg(arguments, 0, callback)?;
                let seed = optional_u64_arg(arguments, 1, callback)?.unwrap_or_else(process_u64);
                Ok(JsonValue::String(self.names.generate_name(
                    self.assets.as_ref(),
                    rules_asset,
                    seed,
                )?))
            }
            "treeStemDirectory" => {
                let name = &*string_arg(arguments, 0, callback)?;
                Ok(self
                    .items
                    .plants()
                    .tree_stem_directory(name)
                    .map(JsonValue::String)
                    .unwrap_or(JsonValue::Null))
            }
            "treeFoliageDirectory" => {
                let name = &*string_arg(arguments, 0, callback)?;
                Ok(self
                    .items
                    .plants()
                    .tree_foliage_directory(name)
                    .map(JsonValue::String)
                    .unwrap_or(JsonValue::Null))
            }
            "itemDescriptorsMatch" => {
                let left = ItemDescriptor::parse(value_arg(arguments, 0, callback)?)?;
                let right = ItemDescriptor::parse(value_arg(arguments, 1, callback)?)?;
                let exact = optional_bool_arg(arguments, 2, callback)?.unwrap_or(false);
                Ok(JsonValue::Bool(left.matches(&right, exact)))
            }
            other => bail!("Starbound root callback '{other}' is not implemented by the base item host"),
        }
    }

    /// Dispatch JSON-compatible callbacks from Vanilla `sb`.
    /// RandomSource and Perlin objects are handled by VM adapters because they
    /// have mutable/userdata identity, but their numeric algorithms remain the
    /// shared Rust implementations used elsewhere by Flux.
    pub fn call_utility(&self, callback: &str, arguments: &[JsonValue]) -> Result<JsonValue> {
        call_utility_base(callback, arguments)
    }
}


/// Root host available after `RustRoot` has compiled the immutable gameplay
/// databases.  It delegates the bootstrap-safe callbacks to `StarboundBaseHost`
/// and owns only the additional process-wide services needed by later Root APIs.
#[derive(Clone)]
pub struct StarboundGameplayHost {
    base: StarboundBaseHost,
    treasure: Arc<TreasureDatabase>,
    entities: Arc<EntityDatabases>,
    worldgen: Arc<WorldgenDatabases>,
    /// The whole Root, for callbacks that span databases (NPC variants).
    root: Arc<crate::root::RustRoot>,
}

impl StarboundGameplayHost {
    pub fn new(root: &crate::root::RustRoot) -> Self {
        Self {
            base: StarboundBaseHost::from_shared_items(Arc::clone(root.items())),
            treasure: Arc::clone(root.treasure()),
            entities: Arc::clone(root.entities()),
            worldgen: Arc::clone(root.worldgen()),
            root: Arc::new(root.clone()),
        }
    }

    pub fn assets(&self) -> &Arc<AssetDatabase> {
        self.base.assets()
    }

    pub fn modules(&self) -> &Arc<AssetLuaModuleCache> {
        self.base.modules()
    }

    pub fn call_root(&self, callback: &str, arguments: &[JsonValue]) -> Result<JsonValue> {
        match callback {
            // LuaRoot monsterSkillParameter -> MonsterDatabase::skillConfigParameter.
            "elementalResistance" => {
                let kind = &*string_arg(arguments, 0, callback)?;
                Ok(JsonValue::String(self.entities.elemental_resistance(kind)?.to_owned()))
            }
            // ProjectileDatabase::projectileConfig / gravityMultiplier.
            "projectileConfig" | "projectileGravityMultiplier" => {
                let name = string_arg(arguments, 0, callback)?;
                let projectiles = crate::entity::projectile::ProjectileDatabase::shared(self.assets())?;
                let projectile = projectiles.config(&name).with_context(|| format!("Unknown projectile with typeName {name}."))?;
                if callback == "projectileConfig" { return Ok(projectile.config.as_ref().clone()); }
                let gravity = projectile.movement_settings.get("gravityMultiplier").and_then(JsonValue::as_f64).unwrap_or(1.0);
                number_json(f64::from(gravity as f32))
            }
            // CollectionDatabase.
            "collection" | "collectables" => {
                let name = string_arg(arguments, 0, callback)?;
                let index = asset_index(self.assets(), ".collection", "name");
                let path = index.get(&*name).with_context(|| format!("Collection '{name}' not found"))?;
                let config = self.assets().read_json(path)?;
                if callback == "collection" { return Ok(collections::collection(&config)); }
                collections::collectables(&self.root, &config)
            }
            // TenantDatabase::getTenant(name)->config.
            "tenantConfig" => {
                let name = &*string_arg(arguments, 0, callback)?;
                let index = asset_index(self.assets(), ".tenant", "name");
                let path = index.get(name).with_context(|| format!("No such tenant named '{name}'"))?;
                Ok(self.assets().read_json(path)?.as_ref().clone())
            }
            // TenantDatabase::getMatchingTenants: colonyTags supermultiset of
            // each tenant's colonyTagCriteria.
            "getMatchingTenants" => {
                let tags: BTreeMap<String, u64> = match value_arg(arguments, 0, callback)? {
                    JsonValue::Object(tags) => tags.iter()
                        .map(|(tag, count)| Ok((tag.clone(), convert::integer(count).context("colony tag counts must be integers")? as u32 as u64)))
                        .collect::<Result<_>>()?,
                    JsonValue::Array(list) if list.iter().all(|count| convert::integer(count).is_some()) => BTreeMap::new(),
                    _ => bail!("getMatchingTenants expects a table of colony tag counts"),
                };
                let index = asset_index(self.assets(), ".tenant", "name");
                let mut out = Vec::new();
                for path in index.values() {
                    let config = self.assets().read_json(path)?;
                    let satisfied = config.get("colonyTagCriteria").and_then(JsonValue::as_object).is_none_or(|criteria| {
                        criteria.iter().all(|(tag, need)| {
                            tags.get(tag).copied().unwrap_or(0) >= need.as_u64().unwrap_or(0)
                        })
                    });
                    if satisfied { out.push(config.as_ref().clone()); }
                }
                Ok(JsonValue::Array(out))
            }
            // QuestTemplateDatabase::questTemplate(id)->config.
            "questConfig" => {
                let id = &*string_arg(arguments, 0, callback)?;
                let index = asset_index(self.assets(), ".questtemplate", "id");
                let path = index.get(id).with_context(|| format!("No such quest template '{id}'"))?;
                Ok(self.assets().read_json(path)?.as_ref().clone())
            }
            // SystemWorld::systemObjectTypeConfig.
            "systemObjectTypeConfig" => {
                let name = &*string_arg(arguments, 0, callback)?;
                let config = self.assets().read_json("/system_objects.config")?;
                config.get(name).cloned().with_context(|| format!("no system object type '{name}'"))
            }
            // RootCallbacks::npcVariant(species, typeName, level, seed, parameters)
            // and npcPortrait(portraitMode, species, typeName, level, seed, parameters).
            "npcVariant" | "npcPortrait" => {
                let first = usize::from(callback == "npcPortrait");
                let species = string_arg(arguments, first, callback)?.into_owned();
                let type_name = &*string_arg(arguments, first + 1, callback)?;
                let level = number_arg(arguments, first + 2, callback)? as f32;
                let seed = optional_u64_arg(arguments, first + 3, callback)?.unwrap_or_else(process_u64);
                let overrides = arguments.get(first + 4).filter(|value| value.is_object()).cloned().unwrap_or_else(|| serde_json::json!({}));
                let variant = crate::entity::npc::generate_variant(&self.root, Some(species), type_name, level, seed, overrides)?;
                if callback == "npcVariant" { return variant.to_json(); }
                let mode = crate::entity::portrait::PortraitMode::parse(&*string_arg(arguments, 0, callback)?)?;
                Ok(JsonValue::Array(crate::entity::portrait::npc_variant_portrait(&self.root, &variant, mode)?))
            }
            // RootCallbacks::monsterPortrait(typeName, parameters): seed 0.
            "monsterPortrait" => {
                let type_name = &*string_arg(arguments, 0, callback)?;
                let parameters = arguments.get(1).filter(|value| value.is_object()).cloned().unwrap_or_else(|| serde_json::json!({}));
                Ok(JsonValue::Array(crate::entity::creature::monster_type_portrait(&self.root, type_name, &parameters)?))
            }
            "monsterSkillParameter" => {
                let skill = &*string_arg(arguments, 0, callback)?;
                let parameter = &*string_arg(arguments, 1, callback)?;
                Ok(self.entities.monster_skill_config_parameter(skill, parameter))
            }
            "npcConfig" => {
                let npc_type = &*string_arg(arguments, 0, callback)?;
                let npc = self.entities.npc(npc_type)
                    .with_context(|| format!("unknown NPC type '{npc_type}'"))?;
                Ok(npc.configuration.as_ref().clone())
            }
            "isTreasurePool" => {
                let pool = &*string_arg(arguments, 0, callback)?;
                Ok(JsonValue::Bool(self.treasure.is_treasure_pool(pool)))
            }
            "createTreasure" => {
                let pool = &*string_arg(arguments, 0, callback)?;
                let level = number_arg(arguments, 1, callback)? as f32;
                if !level.is_finite() {
                    bail!("root.createTreasure level must be finite");
                }
                let seed = optional_u64_arg(arguments, 2, callback)?.unwrap_or_else(process_u64);
                Ok(JsonValue::Array(
                    self.treasure
                        .create_treasure(pool, level, seed)?
                        .into_iter()
                        .map(|item| item.descriptor().to_json())
                        .collect(),
                ))
            }
            // MonsterDatabase::monsterVariant(type, seed = 0).parameters /
            // .movementSettings.
            "monsterParameters" | "monsterMovementSettings" => {
                let name = &*string_arg(arguments, 0, callback)?;
                let seed = optional_u64_arg(arguments, 1, callback)?.unwrap_or(0);
                let sources = crate::entity::creature::VariantSources { entities: &self.entities, assets: self.assets() };
                let parameters = crate::entity::creature::monster_variant_parameters(&sources, name, seed)?;
                if callback == "monsterParameters" { return Ok(parameters); }
                crate::entity::movement::actor_movement_parameters_json(parameters.get("movementSettings").unwrap_or(&JsonValue::Null))
            }
            // TechDatabase: every *.tech by its "name"; type through TechTypeNames.
            "techType" | "hasTech" | "techConfig" => {
                let name = &*string_arg(arguments, 0, callback)?;
                let index = asset_index(self.assets(), ".tech", "name");
                let Some(path) = index.get(name) else {
                    if callback == "hasTech" { return Ok(JsonValue::Bool(false)); }
                    bail!("No such tech '{name}'");
                };
                if callback == "hasTech" { return Ok(JsonValue::Bool(true)); }
                let config = self.assets().read_json(path)?;
                if callback == "techConfig" { return Ok(config.as_ref().clone()); }
                let kind = config.get("type").and_then(JsonValue::as_str).unwrap_or_default();
                let canonical = ["Head", "Body", "Legs"].into_iter().find(|n| n.eq_ignore_ascii_case(kind))
                    .with_context(|| format!("tech '{name}' has invalid type '{kind}'"))?;
                Ok(JsonValue::String(canonical.to_owned()))
            }
            // MaterialDatabase::miningSound / footstepSound (mod first, then
            // material; footstep falls back to /client.config:defaultFootstepSound).
            "materialMiningSound" | "materialFootstepSound" => {
                let gameplay = self.base.item_database().gameplay();
                let material = &*string_arg(arguments, 0, callback)?;
                let material_id = gameplay.material_id(material).with_context(|| format!("invalid material name '{material}'"))?;
                let mod_path = match arguments.get(1).and_then(JsonValue::as_str) {
                    Some(name) => {
                        let id = gameplay.mod_id(name).with_context(|| format!("invalid mod name '{name}'"))?;
                        gameplay.tile_mod(id).map(|m| m.path.clone())
                    }
                    None => None,
                };
                let material_path = gameplay.material(material_id).filter(|m| !m.meta).map(|m| m.path.clone());
                let pick = |path: Option<Arc<str>>| -> Result<Option<String>> {
                    let Some(path) = path else { return Ok(None) };
                    let config = self.assets().read_json(path.as_ref())?;
                    Ok(if callback == "materialMiningSound" {
                        let sounds: Vec<&str> = config.get("miningSounds").and_then(JsonValue::as_array)
                            .map(|a| a.iter().filter_map(JsonValue::as_str).collect()).unwrap_or_default();
                        (!sounds.is_empty()).then(|| sounds[(process_u64() % sounds.len() as u64) as usize].to_owned())
                    } else {
                        config.get("footstepSound").and_then(JsonValue::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
                    })
                };
                if let Some(sound) = pick(mod_path)?.or(pick(material_path)?) { return Ok(JsonValue::String(sound)); }
                if callback == "materialMiningSound" { return Ok(JsonValue::Null); }
                Ok(self.assets().read_json("/client.config")?.get("defaultFootstepSound").cloned().unwrap_or(JsonValue::Null))
            }
            // BiomeDatabase::createBiome(...)->toJson(), null on BiomeException.
            "createBiome" => {
                let name = &*string_arg(arguments, 0, callback)?;
                let seed = optional_u64_arg(arguments, 1, callback)?.unwrap_or(0);
                let mid = number_arg(arguments, 2, callback)? as f32;
                let threat = number_arg(arguments, 3, callback)? as f32;
                match self.worldgen.biomes().resolve(name, seed, mid, threat, self.base.item_database().gameplay(), self.worldgen.functions(), self.assets(), self.entities.plants()) {
                    Ok(biome) => Ok(biome.to_client_json()),
                    Err(_) => Ok(JsonValue::Null),
                }
            }
            "dungeonMetadata" => {
                let name = &*string_arg(arguments, 0, callback)?;
                self.worldgen
                    .dungeons()
                    .metadata(name)
                    .with_context(|| format!("resolve dungeon metadata '{name}'"))
            }
            _ => self.base.call_root(callback, arguments),
        }
    }

    pub fn call_utility(&self, callback: &str, arguments: &[JsonValue]) -> Result<JsonValue> {
        self.base.call_utility(callback, arguments)
    }
}

/// Capability-aware Root host used by VM adapters.  Keeping the phase explicit
/// prevents bootstrap item builders from seeing late services while allowing
/// normal gameplay contexts to expose every honestly implemented callback.
#[derive(Clone)]
pub enum StarboundRootHost {
    Bootstrap(StarboundBaseHost),
    Gameplay(StarboundGameplayHost),
}

impl StarboundRootHost {
    pub fn bootstrap(host: StarboundBaseHost) -> Self {
        Self::Bootstrap(host)
    }

    pub fn gameplay(host: StarboundGameplayHost) -> Self {
        Self::Gameplay(host)
    }

    pub fn callbacks(&self) -> &'static [&'static str] {
        match self {
            Self::Bootstrap(_) => BOOTSTRAP_ROOT_CALLBACKS,
            Self::Gameplay(_) => IMPLEMENTED_ROOT_CALLBACKS,
        }
    }

    pub fn assets(&self) -> &Arc<AssetDatabase> {
        match self {
            Self::Bootstrap(host) => host.assets(),
            Self::Gameplay(host) => host.assets(),
        }
    }

    pub fn modules(&self) -> &Arc<AssetLuaModuleCache> {
        match self {
            Self::Bootstrap(host) => host.modules(),
            Self::Gameplay(host) => host.modules(),
        }
    }

    pub fn call_root(&self, callback: &str, arguments: &[JsonValue]) -> Result<JsonValue> {
        match self {
            Self::Bootstrap(host) => host.call_root(callback, arguments),
            Self::Gameplay(host) => host.call_root(callback, arguments),
        }
    }

    pub fn call_utility(&self, callback: &str, arguments: &[JsonValue]) -> Result<JsonValue> {
        match self {
            Self::Bootstrap(host) => host.call_utility(callback, arguments),
            Self::Gameplay(host) => host.call_utility(callback, arguments),
        }
    }
}

/// Canonical JSON-compatible implementation of Vanilla `sb` scalar callbacks.
/// VM-identity callbacks (`makeRandomSource`, `makePerlinSource`) are adapters,
/// but all pure semantics live here for every Lua backend.
pub fn call_utility_base(callback: &str, arguments: &[JsonValue]) -> Result<JsonValue> {
        match callback {
            "nrand" => Ok(number_json(process_nrand(
                optional_number_arg(arguments, 0, callback)?.unwrap_or(1.0),
                optional_number_arg(arguments, 1, callback)?.unwrap_or(0.0),
            ))?),
            "makeUuid" => Ok(JsonValue::String(make_uuid())),
            "logInfo" | "logWarn" | "logError" => {
                let rendered = string_arg(arguments, 0, callback)?;
                match callback {
                    "logWarn" => tracing::warn!(target: "starbound_lua", "{rendered}"),
                    "logError" => tracing::error!(target: "starbound_lua", "{rendered}"),
                    _ => tracing::info!(target: "starbound_lua", "{rendered}"),
                }
                Ok(JsonValue::Null)
            }
            "setLogMap" => {
                let key = string_arg(arguments, 0, callback)?.into_owned();
                let rendered = string_arg(arguments, 1, callback)?.into_owned();
                STARBOUND_LOG_MAP
                    .get_or_init(|| Mutex::new(BTreeMap::new()))
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Starbound Lua log map lock poisoned"))?
                    .insert(key, rendered);
                Ok(JsonValue::Null)
            }
            "printJson" => {
                let pretty = optional_i64_arg(arguments, 1, callback)?.unwrap_or(0);
                Ok(JsonValue::String(star_json_text(value_arg(arguments, 0, callback)?, pretty.clamp(0, 64) as usize)))
            }
            "interpolateSinEase" => {
                let offset = number_arg(arguments, 0, callback)?;
                let left = value_arg(arguments, 1, callback)?;
                let right = value_arg(arguments, 2, callback)?;
                let eased = ((offset * std::f64::consts::PI - std::f64::consts::FRAC_PI_2).sin()
                    + 1.0)
                    * 0.5;
                interpolate_json(left, right, eased)
            }
            "replaceTags" => {
                let text = string_arg(arguments, 0, callback)?;
                let tags = match value_arg(arguments, 1, callback)? {
                    JsonValue::Object(tags) => tags.iter().map(|(name, value)| (name.clone(), value)).collect(),
                    JsonValue::Array(list) => list.iter().enumerate().map(|(index, value)| ((index + 1).to_string(), value)).collect(),
                    _ => bail!("sb.replaceTags tags must be a table"),
                };
                replace_tags(&text, &tags).map(JsonValue::String)
            }
            "jsonMerge" => Ok(json_merge(
                value_arg(arguments, 0, callback)?.clone(),
                value_arg(arguments, 1, callback)?.clone(),
            )),
            "jsonQuery" => {
                let found = find_star_json(value_arg(arguments, 0, callback)?, &string_arg(arguments, 1, callback)?)?;
                Ok(found.unwrap_or(value_arg(arguments, 2, callback)?).clone())
            }
            "staticRandomI32" => {
                let parts = static_parts(arguments)?;
                let refs = parts.iter().map(OwnedStaticPart::as_part).collect::<Vec<_>>();
                Ok(JsonValue::Number((utility_hash64(&refs) as i32).into()))
            }
            "staticRandomI32Range" => {
                let min = i32_arg(arguments, 0, callback)?;
                let max = i32_arg(arguments, 1, callback)?;
                if max < min {
                    bail!("Maximum bound in staticRandomI32Range must be >= minimum bound!");
                }
                let parts = static_parts(arguments.get(2..).unwrap_or_default())?;
                let refs = parts.iter().map(OwnedStaticPart::as_part).collect::<Vec<_>>();
                let width = (i64::from(max) - i64::from(min) + 1) as u64;
                let denominator = u64::MAX / width;
                let value = ((utility_hash64(&refs) / denominator) as i64 + i64::from(min)) as i32;
                Ok(JsonValue::Number(value.into()))
            }
            "staticRandomDouble" => {
                let parts = static_parts(arguments)?;
                let refs = parts.iter().map(OwnedStaticPart::as_part).collect::<Vec<_>>();
                number_json(utility_f64(&refs))
            }
            "staticRandomDoubleRange" => {
                let min = number_arg(arguments, 0, callback)?;
                let max = number_arg(arguments, 1, callback)?;
                if max < min {
                    bail!("Maximum bound in staticRandomDoubleRange must be >= minimum bound!");
                }
                let parts = static_parts(arguments.get(2..).unwrap_or_default())?;
                let refs = parts.iter().map(OwnedStaticPart::as_part).collect::<Vec<_>>();
                number_json(utility_f64(&refs) * (max - min) + min)
            }
            "makeRandomSource" | "makePerlinSource" => {
                bail!("{callback} requires a VM adapter object and cannot use scalar dispatch")
            }
            other => bail!("unknown Vanilla sb callback '{other}'"),
        }
}

pub(crate) fn json_merge(base: JsonValue, merger: JsonValue) -> JsonValue {
    if merger.is_null() {
        return base;
    }
    match (base, merger) {
        (JsonValue::Object(mut base), JsonValue::Object(merger)) => {
            for (key, value) in merger {
                let merged = match base.remove(&key) {
                    Some(existing) => json_merge(existing, value),
                    None => value,
                };
                base.insert(key, merged);
            }
            JsonValue::Object(base)
        }
        (_, merger) => merger,
    }
}

pub(crate) fn perlin_seed(config: &JsonValue) -> Result<u64> {
    let value = config
        .get("seed")
        .context("sb.makePerlinSource config.seed is required")?;
    if let Some(value) = value.as_u64() {
        return Ok(value);
    }
    if let Some(value) = value.as_i64() {
        return Ok(value as u64);
    }
    bail!("sb.makePerlinSource config.seed must use Vanilla integer semantics")
}

fn interpolate_json(left: &JsonValue, right: &JsonValue, amount: f64) -> Result<JsonValue> {
    if let Some(from) = convert::float(left) {
        let to = convert::float(right).context("interpolateSinEase values must both be numbers")?;
        return number_json(from * (1.0 - amount) + to * amount);
    }
    let (from, to) = convert::vec2(left).zip(convert::vec2(right))
        .context("interpolateSinEase values must both be numbers or two-component vectors")?;
    let ease = |index: usize| number_json(f64::from((f64::from(from[index]) * (1.0 - amount) + f64::from(to[index]) * amount) as f32));
    Ok(JsonValue::Array(vec![ease(0)?, ease(1)?]))
}

fn make_uuid() -> String {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&process_u64().to_be_bytes());
    bytes[8..].copy_from_slice(&process_u64().to_be_bytes());
    let mut output = String::with_capacity(32);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

/// `String::replaceTags`: one pass, unknown tags stay.
fn replace_tags(text: &str, tags: &BTreeMap<String, &JsonValue>) -> Result<String> {
    let tags = tags.iter()
        .map(|(name, value)| Ok((name.as_str(), convert::text(value).with_context(|| format!("tag '{name}' must be a string"))?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while let Some(begin) = rest.find('<') {
        let Some(length) = rest[begin..].find('>') else { break };
        let end = begin + length;
        match tags.get(&rest[begin + 1..end]) {
            Some(value) => { out.push_str(&rest[..begin]); out.push_str(value); }
            None => out.push_str(&rest[..=end]),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[derive(Debug)]
enum OwnedStaticPart {
    Bool(bool),
    I64(i64),
    F64(f64),
    String(String),
}

impl OwnedStaticPart {
    fn as_part(&self) -> StaticPart<'_> {
        match self {
            Self::Bool(value) => StaticPart::Bool(*value),
            Self::I64(value) => StaticPart::I64(*value),
            Self::F64(value) => StaticPart::F64(*value),
            Self::String(value) => StaticPart::Str(value),
        }
    }
}

fn static_parts(values: &[JsonValue]) -> Result<Vec<OwnedStaticPart>> {
    values
        .iter()
        .map(|value| match value {
            JsonValue::Bool(value) => Ok(OwnedStaticPart::Bool(*value)),
            JsonValue::Number(value) if value.as_i64().is_some() => {
                Ok(OwnedStaticPart::I64(value.as_i64().expect("checked")))
            }
            JsonValue::Number(value) => value
                .as_f64()
                .map(OwnedStaticPart::F64)
                .context("unhashable JSON number passed to staticRandomXX binding"),
            JsonValue::String(value) => Ok(OwnedStaticPart::String(value.clone())),
            other => bail!("Unhashable lua type passed to staticRandomXX binding: {other}"),
        })
        .collect()
}

/// A missing argument is nil, as everywhere in Lua.
fn value_arg<'a>(arguments: &'a [JsonValue], index: usize, _callback: &str) -> Result<&'a JsonValue> {
    Ok(arguments.get(index).unwrap_or(&JsonValue::Null))
}

fn string_arg<'a>(arguments: &'a [JsonValue], index: usize, callback: &str) -> Result<Cow<'a, str>> {
    convert::text(value_arg(arguments, index, callback)?)
        .with_context(|| format!("{callback} argument {} must be a string", index + 1))
}

fn number_arg(arguments: &[JsonValue], index: usize, callback: &str) -> Result<f64> {
    convert::float(value_arg(arguments, index, callback)?)
        .with_context(|| format!("{callback} argument {} must be numeric", index + 1))
}

/// LuaConverter<bool>: nil is false, a boolean itself, any other value true.
fn bool_arg(arguments: &[JsonValue], index: usize, _callback: &str) -> Result<bool> {
    Ok(convert::boolean(arguments.get(index)))
}

fn vec2_f32_arg(arguments: &[JsonValue], index: usize, callback: &str) -> Result<[f32; 2]> {
    let vector = convert::vec2(value_arg(arguments, index, callback)?)
        .with_context(|| format!("{callback} argument {} must be a vector of 2 numbers", index + 1))?;
    if vector.iter().any(|value| !value.is_finite()) {
        bail!("{callback} argument {} must contain finite numbers", index + 1);
    }
    Ok(vector)
}

/// A liquid id: Vanilla keeps the low byte of whatever integer it gets.
fn u8_integer_arg(arguments: &[JsonValue], index: usize, callback: &str) -> Result<u8> {
    Ok(optional_i64_arg(arguments, index, callback)?
        .with_context(|| format!("{callback} requires argument {}", index + 1))? as u8)
}

fn liquid_id_from_value(
    value: &JsonValue,
    gameplay: &crate::root::GameplayDatabases,
    callback: &str,
) -> Result<Option<u8>> {
    if let Some(id) = convert::integer(value) { return Ok(Some(id as u8)); }
    if let Some(name) = value.as_str() {
        return gameplay.liquid_id(name)
            .map(Some)
            .with_context(|| format!("{callback}: invalid liquid name '{name}'"));
    }
    Ok(None)
}

fn i32_arg(arguments: &[JsonValue], index: usize, callback: &str) -> Result<i32> {
    let value = optional_i64_arg(arguments, index, callback)?
        .with_context(|| format!("{callback} requires argument {}", index + 1))?;
    i32::try_from(value).with_context(|| format!("{callback} argument {} does not fit i32", index + 1))
}

fn optional_i64_arg(arguments: &[JsonValue], index: usize, callback: &str) -> Result<Option<i64>> {
    let Some(value) = arguments.get(index) else { return Ok(None); };
    if value.is_null() {
        return Ok(None);
    }
    convert::integer(value).map(Some)
        .with_context(|| format!("{callback} argument {} must be an integer", index + 1))
}

pub(crate) fn vanilla_u64_from_json(value: &JsonValue, label: &str) -> Result<u64> {
    // Vanilla's LuaConverter<unsigned long long> uses lua_Integer as the Lua
    // carrier. lua_Integer is signed, so uint64 values with bit 63 set appear
    // to scripts as negative integers and are converted back modulo 2^64.
    // Keep the bit pattern.
    convert::integer(value).map(|value| value as u64)
        .with_context(|| format!("{label} must be an integer"))
}

fn optional_u64_arg(arguments: &[JsonValue], index: usize, callback: &str) -> Result<Option<u64>> {
    let Some(value) = arguments.get(index) else { return Ok(None); };
    if value.is_null() {
        return Ok(None);
    }
    vanilla_u64_from_json(value, &format!("{callback} argument {}", index + 1)).map(Some)
}

fn optional_number_arg(arguments: &[JsonValue], index: usize, callback: &str) -> Result<Option<f64>> {
    let Some(value) = arguments.get(index) else { return Ok(None); };
    if value.is_null() {
        return Ok(None);
    }
    convert::float(value).map(Some)
        .with_context(|| format!("{callback} argument {} must be numeric", index + 1))
}

fn optional_bool_arg(arguments: &[JsonValue], index: usize, _callback: &str) -> Result<Option<bool>> {
    Ok(arguments.get(index).filter(|value| !value.is_null()).map(|value| convert::boolean(Some(value))))
}

fn number_json(value: f64) -> Result<JsonValue> {
    JsonNumber::from_f64(crate::assets::star_json::non_finite_to_json(value))
        .map(JsonValue::Number)
        .context("Lua number cannot be represented as JSON")
}

#[allow(dead_code)]
fn empty_object() -> JsonValue {
    JsonValue::Object(JsonMap::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_merge_matches_starbound_recursive_object_semantics() {
        assert_eq!(
            json_merge(json!({"a": 1, "nested": {"x": 1}}), json!({"nested": {"y": 2}})),
            json!({"a": 1, "nested": {"x": 1, "y": 2}})
        );
        assert_eq!(json_merge(json!({"a": 1}), JsonValue::Null), json!({"a": 1}));
    }

    #[test]
    fn tags_are_replaced_in_one_pass() {
        let (b, n) = (json!("<b>"), json!(2));
        let tags = BTreeMap::from([("a".to_owned(), &b), ("n".to_owned(), &n)]);
        assert_eq!(replace_tags("<a><b> <n> <x> <", &tags).unwrap(), "<b><b> 2 <x> <");
    }

    #[test]
    fn uint64_callbacks_use_vanilla_signed_lua_integer_carrier() {
        assert_eq!(optional_u64_arg(&[json!(-1)], 0, "test").unwrap(), Some(u64::MAX));
        assert_eq!(optional_u64_arg(&[json!(i64::MIN)], 0, "test").unwrap(), Some(1u64 << 63));
        assert_eq!(optional_u64_arg(&[json!(42)], 0, "test").unwrap(), Some(42));
        assert_eq!(optional_u64_arg(&[JsonValue::Null], 0, "test").unwrap(), None);
    }
}
