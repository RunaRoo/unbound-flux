//! Asset-driven Starbound item, recipe, codex, treasure and inventory foundation.

mod builder;
pub(crate) use builder::json_merge;
pub mod active_item;
mod functions;
pub mod codex;
pub mod container;
pub mod crafting;
pub mod drop;
pub mod inventory;
pub mod object;
pub mod object_database;
pub mod object_wire;
pub mod player_wire;
pub mod recipe;
pub mod treasure;

#[allow(unused_imports)]
pub use active_item::{active_item_backend_supported, ActiveItemHand, ActiveItemPresentation, ActiveItemRegistry, ActiveItemRuntime};
#[allow(unused_imports)]
pub use codex::{CodexDatabase, CodexDatabaseReport, CodexDefinition};
#[allow(unused_imports)]
pub use container::{ContainerCraftState, ContainerCreateResult, ContainerService, ContainerSnapshot, ContainerState};
#[allow(unused_imports)]
pub use crafting::{CraftResult, CraftingService, ItemUseResult};
#[allow(unused_imports)]
pub use drop::{ItemDropConfig, ItemDropMode, ItemDropService, ItemDropState};
#[allow(unused_imports)]
pub use crate::entity::ObjectAnchor;
#[allow(unused_imports)]
pub use object::{FarmableTreeTransition, ObjectAdvanceCandidate, ObjectAdvanceResult, ObjectAuthorityKind, ObjectHarvestResult, ObjectOrientationAuthority, ObjectPlacementOrientation, ObjectService, ObjectState, ObjectWireUpdate, PersistedObjectWire};
#[allow(unused_imports)]
pub use object_database::{ObjectDatabase, ObjectDatabaseReport};
pub(crate) use object::compile_object_placement_orientations;
#[allow(unused_imports)]
pub use object_wire::{ObjectInitialHeader, ObjectSpawnStore, ValidatedObjectPlacement};
#[allow(unused_imports)]
pub use inventory::{InventoryBagDefinition, PlayerInventory, PlayerInventoryService, PlayerInventorySnapshot, PlayerInventoryReconcileReport};
#[allow(unused_imports)]
pub use player_wire::{CustomBarLink, PlayerInventorySlot, PlayerInventoryWireLayout, PlayerInventoryWireState, SelectedActionBarLocation};
#[allow(unused_imports)]
pub use recipe::{ItemRecipe, RecipeDatabase, RecipeDatabaseReport};
#[allow(unused_imports)]
pub use treasure::{TreasureChestDefinition, TreasureDatabase, TreasureDatabaseReport};

use crate::{
    assets::{star_json::StarJsonExt, AssetDatabase, AssetReference},
    entity::PlantDatabase,
    item::{builder::{ItemBuilderRuntime}, functions::StoredFunctionDatabase, recipe::scan_recipe_files},
    network::protocol::data_stream::{DataReader, DataWriter},
    root::{GameplayDatabases, ItemDescriptor},
    starbound_lua::{dialect::LuaApiContract, require::AssetLuaModuleCache},
    scripting::backend::LuaBackend,
    starbound_lua::name_generator::PatternedNameGenerator,
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::{collections::{BTreeMap, BTreeSet}, sync::{Arc, Mutex}};

impl ItemDescriptor {
    pub fn read(reader: &mut DataReader<'_>) -> Result<Self> {
        let name = reader.read_string()?;
        let count = reader.read_vlq_u64()?;
        let parameters = reader.read_json()?;
        Self::new(&name, count, parameters)
    }

    pub fn write(&self, writer: &mut DataWriter) -> Result<()> {
        writer.write_string(self.name());
        writer.write_vlq_u64(self.count());
        writer.write_json(self.parameters().as_ref())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ItemType {
    Generic, LiquidItem, MaterialItem, ObjectItem, CurrencyItem, MiningTool,
    Flashlight, WireTool, BeamMiningTool, HarvestingTool, TillingTool,
    PaintingBeamTool, HeadArmor, ChestArmor, LegsArmor, BackArmor, Consumable,
    Blueprint, Codex, InspectionTool, InstrumentItem, ThrownItem, UnlockItem,
    ActiveItem, AugmentItem,
}

impl ItemType {
    /// SwingableItem, PointableItem and BeamItem: whoever holds one turns
    /// towards the aim (`ToolUser::setupHumanoidHandItems`).
    pub const fn turns_to_aim(self) -> bool {
        matches!(self, Self::LiquidItem | Self::MaterialItem | Self::ObjectItem | Self::MiningTool | Self::Flashlight
            | Self::WireTool | Self::BeamMiningTool | Self::HarvestingTool | Self::TillingTool | Self::PaintingBeamTool
            | Self::Consumable | Self::Blueprint | Self::Codex | Self::InspectionTool | Self::InstrumentItem
            | Self::ThrownItem | Self::UnlockItem)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Generic => "generic", Self::LiquidItem => "liquid",
            Self::MaterialItem => "material", Self::ObjectItem => "object",
            Self::CurrencyItem => "currency", Self::MiningTool => "miningtool",
            Self::Flashlight => "flashlight", Self::WireTool => "wiretool",
            Self::BeamMiningTool => "beamminingtool", Self::HarvestingTool => "harvestingtool",
            Self::TillingTool => "tillingtool", Self::PaintingBeamTool => "paintingbeamtool",
            Self::HeadArmor => "headarmor", Self::ChestArmor => "chestarmor",
            Self::LegsArmor => "legsarmor", Self::BackArmor => "backarmor",
            Self::Consumable => "consumable", Self::Blueprint => "blueprint",
            Self::Codex => "codex", Self::InspectionTool => "inspectiontool",
            Self::InstrumentItem => "instrument", Self::ThrownItem => "thrownitem",
            Self::UnlockItem => "unlockitem", Self::ActiveItem => "activeitem",
            Self::AugmentItem => "augmentitem",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceKind { Item, Object, Generated }

#[derive(Debug, Clone)]
pub struct ItemDefinition {
    id: u32,
    item_type: ItemType,
    name: Arc<str>,
    friendly_name: Arc<str>,
    tags: Arc<[Arc<str>]>,
    aging_scripts: Arc<[Arc<str>]>,
    assets_config: Option<Arc<str>>,
    custom_config: Arc<JsonValue>,
    directory: Arc<str>,
    source_kind: SourceKind,
    has_builder: bool,
    animator: ObjectAnimatorCache,
}

/// The compiled animator of an ObjectConfig, made on first use.
#[derive(Debug, Clone, Default)]
struct ObjectAnimatorCache(Arc<Mutex<Option<(Arc<JsonValue>, Option<(crate::entity::animator::Animator, f32)>)>>>);

impl ItemDefinition {
    pub fn id(&self) -> u32 { self.id }
    pub fn item_type(&self) -> ItemType { self.item_type }
    pub fn name(&self) -> &str { &self.name }
    pub fn friendly_name(&self) -> &str { &self.friendly_name }
    pub fn tags(&self) -> &[Arc<str>] { &self.tags }
    pub fn aging_scripts(&self) -> &[Arc<str>] { &self.aging_scripts }
    pub fn assets_config(&self) -> Option<&str> { self.assets_config.as_deref() }
    pub fn custom_config(&self) -> &JsonValue { &self.custom_config }
    pub fn directory(&self) -> &str { &self.directory }
    pub fn has_builder(&self) -> bool { self.has_builder }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemDatabaseReport {
    pub item_files: usize,
    pub object_files: usize,
    pub items: usize,
    pub object_items: usize,
    pub rejected_object_items: usize,
    pub builder_items: usize,
    pub recipe_files: usize,
    pub recipes: usize,
    pub rejected_recipes: usize,
    pub generated_blueprints: usize,
    pub codex_files: usize,
    pub codexes: usize,
    pub generated_codex_items: usize,
    pub stored_functions: usize,
    pub stored_functions2: usize,
}

#[derive(Debug, Clone)]
pub struct ResolvedItemConfig {
    pub definition: Arc<ItemDefinition>,
    pub directory: Arc<str>,
    pub config: Arc<JsonValue>,
    pub parameters: Arc<JsonValue>,
}

impl ResolvedItemConfig {
    pub fn to_root_json(&self) -> JsonValue {
        serde_json::json!({
            "directory": self.directory.as_ref(),
            "config": self.config.as_ref(),
            "parameters": self.parameters.as_ref()
        })
    }

    fn instance_value<'a>(&'a self, key: &str, fallback: &'a JsonValue) -> &'a JsonValue {
        self.parameters.get(key).or_else(|| self.config.get(key)).unwrap_or(fallback)
    }
}

/// Player inventories as the owning clients replicate them, by Player UUID
/// (lower case). The session layer writes it; World scripts read it
/// (`world.entityCurrency`, `entityHasCountOfItem`, `entityPortrait`).
#[derive(Debug, Clone, Default)]
pub struct LivePlayerInventories(Arc<std::sync::RwLock<BTreeMap<String, Arc<PlayerInventoryWireState>>>>);

impl LivePlayerInventories {
    pub fn set(&self, player_uuid: &str, inventory: PlayerInventoryWireState) {
        if let Ok(mut map) = self.0.write() { map.insert(player_uuid.to_ascii_lowercase(), Arc::new(inventory)); }
    }
    pub fn remove(&self, player_uuid: &str) {
        if let Ok(mut map) = self.0.write() { map.remove(&player_uuid.to_ascii_lowercase()); }
    }
    pub fn get(&self, player_uuid: &str) -> Option<Arc<PlayerInventoryWireState>> {
        self.0.read().ok()?.get(&player_uuid.to_ascii_lowercase()).cloned()
    }
}

/// Vanilla `EpochTimer`: elapsed World epoch time, counted across unloads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpochTimer {
    #[serde(default)]
    pub last_epoch_time: Option<f64>,
    #[serde(default)]
    pub elapsed_time: f64,
}

impl EpochTimer {
    /// `EpochTimer::update`: time never runs backwards.
    pub fn update(&mut self, epoch_time: f64) {
        if let Some(last) = self.last_epoch_time {
            if epoch_time - last > 0.0 { self.elapsed_time += epoch_time - last; }
        }
        self.last_epoch_time = Some(epoch_time);
    }
}

#[derive(Clone)]
pub struct ItemDatabase {
    assets: Arc<AssetDatabase>,
    gameplay: Arc<GameplayDatabases>,
    definitions: Arc<[Arc<ItemDefinition>]>,
    by_name: Arc<BTreeMap<Arc<str>, u32>>,
    recipes: Arc<RecipeDatabase>,
    codexes: Arc<CodexDatabase>,
    functions: Arc<StoredFunctionDatabase>,
    plants: Arc<PlantDatabase>,
    name_generator: Arc<PatternedNameGenerator>,
    lua_module_cache: Arc<AssetLuaModuleCache>,
    lua_api_contract: LuaApiContract,
    lua_backend: LuaBackend,
    default_max_stack: u64,
    default_price: u64,
    default_time_to_live: f32,
    blueprint_price_factor: f32,
    missing_icon: Arc<JsonValue>,
    object_missing_icon: Arc<JsonValue>,
    default_pickup_sounds: Arc<JsonValue>,
    report: ItemDatabaseReport,
    live_player_inventories: LivePlayerInventories,
}

impl ItemDatabase {
    pub fn assets(&self) -> &Arc<AssetDatabase> { &self.assets }

    pub fn compile(
        assets: Arc<AssetDatabase>,
        gameplay: Arc<GameplayDatabases>,
        plants: Arc<PlantDatabase>,
        lua_error_policy: &str,
        lua_api_contract: LuaApiContract,
        lua_backend: LuaBackend,
    ) -> Result<Self> {
        let functions = Arc::new(StoredFunctionDatabase::compile(assets.as_ref())
            .context("compile item-builder FunctionDatabase")?);
        let name_generator = Arc::new(PatternedNameGenerator::compile(assets.as_ref())
            .context("compile Vanilla PatternedNameGenerator")?);
        // One immutable source cache spans ItemDatabase construction and all
        // later Lua contexts. Temporary compilation views clone this Arc rather
        // than warming throwaway caches.
        let lua_module_cache = Arc::new(AssetLuaModuleCache::new(Arc::clone(&assets)));
        let defaults = assets.read_json("/items/defaultParameters.config")
            .context("resolve /items/defaultParameters.config")?;
        let default_max_stack = required_u64(defaults.get("defaultMaxStack"), "defaultMaxStack")?;
        let default_price = required_u64(defaults.get("defaultPrice"), "defaultPrice")?;
        let default_time_to_live = required_f32(defaults.get("defaultTimeToLive"), "defaultTimeToLive")?;
        let default_craft_duration = required_f32(defaults.get("defaultCraftDuration"), "defaultCraftDuration")?;
        let blueprint_price_factor = required_f32(defaults.get("blueprintPriceFactor"), "blueprintPriceFactor")?;
        if blueprint_price_factor < 0.0 { bail!("blueprintPriceFactor must be non-negative"); }
        let missing_icon = Arc::new(defaults.get("missingIcon").cloned()
            .context("/items/defaultParameters.config is missing missingIcon")?);
        let default_pickup_sounds = Arc::new(defaults.get("pickupSounds").cloned()
            .unwrap_or_else(|| JsonValue::Array(Vec::new())));
        let object_missing_icon = assets.read_json("/objects/defaultParameters.config:missingIcon")
            .context("resolve /objects/defaultParameters.config:missingIcon")?;

        let mut definitions = Vec::<Arc<ItemDefinition>>::new();
        let mut by_name = BTreeMap::<Arc<str>, u32>::new();
        let mut report = ItemDatabaseReport { stored_functions: functions.len(), stored_functions2: functions.len2(), ..ItemDatabaseReport::default() };
        for (item_type, extension) in item_extensions() {
            for path in assets.scan_suffix(&format!(".{extension}")) {
                report.item_files += 1;
                // One broken mod item costs that item, not the server.
                let result = assets.read_json(&path).with_context(|| format!("load item asset {path}")).and_then(|value| {
                    let id = u32::try_from(definitions.len()).context("item definition count exceeds u32")?;
                    insert_definition(&mut definitions, &mut by_name, compile_definition(id, item_type, &path, value.as_ref(), SourceKind::Item)?)
                });
                if let Err(error) = result {
                    tracing::error!(asset = %path, error = %format!("{error:#}"), "Item skipped: its definition cannot be used");
                }
            }
        }
        crate::diagnostics::heap::log_load_step("item definitions");
        let lenient_objects = matches!(lua_error_policy.trim().to_ascii_lowercase().as_str(), "lenient" | "unsafe_debug");
        let mut object_paths = Vec::<String>::new();
        let mut object_names = BTreeSet::<Arc<str>>::new();
        for path in assets.scan_suffix(".object") {
            report.object_files += 1;
            match assets.read_json(&path).and_then(|value| {
                let name = value.get("objectName").and_then(JsonValue::as_str)
                    .with_context(|| format!("{path} is missing string objectName"))?;
                if name.is_empty() { bail!("{path}.objectName cannot be empty"); }
                Ok(Arc::<str>::from(name))
            }) {
                Ok(name) if object_names.insert(name.clone()) => object_paths.push(path),
                Ok(name) => tracing::error!(object = %name, asset = %path, "Object is defined twice; keeping the first definition"),
                Err(error) => {
                    report.rejected_object_items += 1;
                    tracing::error!(asset = %path, error = %format!("{error:#}"), "ObjectDatabase index skipped broken object file");
                }
            }
        }
        crate::diagnostics::heap::log_load_step("object names");
        for path in object_paths {
            let result = (|| -> Result<bool> {
                let value = assets.read_json(&path).with_context(|| format!("load object item asset {path}"))?;
                let has_object_item = match value.get("hasObjectItem") {
                    None => true, Some(JsonValue::Bool(value)) => *value,
                    Some(_) => bail!("{path}.hasObjectItem must be boolean"),
                };
                if !has_object_item { return Ok(false); }
                let definition = compile_definition(
                    u32::try_from(definitions.len()).context("item definition count exceeds u32")?,
                    ItemType::ObjectItem, &path, value.as_ref(), SourceKind::Object,
                )?;
                insert_definition(&mut definitions, &mut by_name, definition)?;
                Ok(true)
            })();
            match result {
                Ok(true) => report.object_items += 1,
                Ok(false) => {}
                Err(error) if lenient_objects => {
                    report.rejected_object_items += 1;
                    tracing::error!(asset = %path, error = %format!("{error:#}"), "Lenient item loader skipped broken object item");
                }
                Err(error) => return Err(error),
            }
        }
        if definitions.is_empty() { bail!("RustRoot could not compile any item definitions"); }
        if !by_name.contains_key("perfectlygenericitem") {
            bail!("resolved item graph has no required 'perfectlygenericitem' fallback");
        }

        crate::diagnostics::heap::log_load_step("object items");
        let codexes = Arc::new(CodexDatabase::compile(assets.as_ref()).context("compile CodexDatabase")?);
        report.codex_files = codexes.report().files;
        report.codexes = codexes.report().codexes;

        // Vanilla ItemDatabase constructor order is scanItems -> addObjectItems
        // -> addCodexes -> scanRecipes -> addBlueprints. Generated codex items
        // must therefore exist before recipe output validation and builder calls.
        for (_, codex) in codexes.all() {
            let item_name = format!("{}-codex", codex.id());
            if by_name.contains_key(item_name.as_str()) {
                tracing::warn!(item = %item_name, "Couldn't create codex item because an item with that name is already defined");
                continue;
            }
            let result = (|| -> Result<()> {
                let mut custom = json_merge(codexes.default_item_config().clone(), codex.item_config().clone());
                let object = custom.as_object_mut().context("generated codex item configuration must be an object")?;
                object.insert("itemName".to_owned(), JsonValue::String(item_name.clone()));
                object.insert("codexId".to_owned(), JsonValue::String(codex.id().to_owned()));
                object.insert("shortdescription".to_owned(), JsonValue::String(codex.title().to_owned()));
                object.insert("description".to_owned(), JsonValue::String(codex.description().to_owned()));
                object.insert("codexIcon".to_owned(), JsonValue::String(codex.icon().to_owned()));
                let id = u32::try_from(definitions.len()).context("item definition count exceeds u32")?;
                let definition = generated_definition(
                    id, ItemType::Codex, &item_name, codex.title(), Arc::from(codex.directory()), custom,
                );
                insert_definition(&mut definitions, &mut by_name, definition)?;
                report.generated_codex_items += 1;
                Ok(())
            })();
            if let Err(error) = result {
                tracing::error!(codex = codex.id(), error = %format!("{error:#}"), "Could not create item for codex");
            }
        }

        let preliminary = Self::from_parts(
            assets.clone(), gameplay.clone(), definitions.clone(), by_name.clone(), Arc::new(RecipeDatabase::empty()), codexes.clone(), functions.clone(), plants.clone(), name_generator.clone(), lua_module_cache.clone(), lua_api_contract, lua_backend,
            default_max_stack, default_price, default_time_to_live, blueprint_price_factor, missing_icon.clone(), object_missing_icon.clone(),
            default_pickup_sounds.clone(), report.clone(),
        );
        crate::diagnostics::heap::log_load_step("codexes");
        let (recipes, recipe_report) = scan_recipe_files(
            assets.as_ref(), default_craft_duration,
            |name| preliminary.item_type(name),
            |descriptor| preliminary.currency_value(descriptor),
            |descriptor| preliminary.output_metadata(descriptor),
        );
        let recipes = Arc::new(RecipeDatabase::from_recipes(recipes, recipe_report.clone()));
        crate::diagnostics::heap::log_load_step("recipes");
        report.recipe_files = recipe_report.files;
        report.recipes = recipes.len();
        report.rejected_recipes = recipe_report.rejected;

        let blueprint_source = Self::from_parts(
            assets.clone(), gameplay.clone(), definitions.clone(), by_name.clone(), recipes.clone(), codexes.clone(), functions.clone(), plants.clone(), name_generator.clone(), lua_module_cache.clone(), lua_api_contract, lua_backend,
            default_max_stack, default_price, default_time_to_live, blueprint_price_factor, missing_icon.clone(), object_missing_icon.clone(),
            default_pickup_sounds.clone(), report.clone(),
        );
        let blueprint_config = assets.read_json("/blueprint.config").context("resolve /blueprint.config")?;
        for recipe in recipes.all() {
            let base_descriptor = &recipe.output;
            let blueprint_name = format!("{}-recipe", base_descriptor.name());
            if by_name.contains_key(blueprint_name.as_str()) { continue; }
            let result = (|| -> Result<()> {
                let base_item = blueprint_source.create(base_descriptor)?;
                let description = blueprint_config.get("description").and_then(JsonValue::as_str)
                    .context("/blueprint.config.description must be a string")?.replace("<item>", base_item.friendly_name());
                let short_description = blueprint_config.get("shortdescription").and_then(JsonValue::as_str)
                    .context("/blueprint.config.shortdescription must be a string")?.replace("<item>", base_item.friendly_name());
                let category = blueprint_config.get("category").and_then(JsonValue::as_str)
                    .context("/blueprint.config.category must be a string")?;
                let mut custom = JsonMap::new();
                custom.insert("recipe".to_owned(), base_descriptor.singular().to_json());
                custom.insert("description".to_owned(), JsonValue::String(description));
                custom.insert("shortdescription".to_owned(), JsonValue::String(short_description.clone()));
                custom.insert("category".to_owned(), JsonValue::String(category.to_owned()));
                custom.insert("itemName".to_owned(), JsonValue::String(blueprint_name.clone()));
                if let Some(icon) = base_item.raw_instance_value("inventoryIcon") {
                    custom.insert("inventoryIcon".to_owned(), icon.clone());
                }
                custom.insert("rarity".to_owned(), JsonValue::String(base_item.rarity()?.to_ascii_lowercase()));
                // BlueprintItem applies blueprintPriceFactor in its constructor;
                // retain the base item price here and apply the factor when the
                // typed ItemStack is instantiated.
                custom.insert("price".to_owned(), JsonValue::Number(base_item.price(&blueprint_source)?.into()));
                let directory = blueprint_source.definition(base_descriptor.name())
                    .context("blueprint base item disappeared")?.directory.clone();
                let id = u32::try_from(definitions.len()).context("item definition count exceeds u32")?;
                let definition = generated_definition(
                    id, ItemType::Blueprint, &blueprint_name, &short_description, directory, JsonValue::Object(custom),
                );
                insert_definition(&mut definitions, &mut by_name, definition)?;
                report.generated_blueprints += 1;
                Ok(())
            })();
            if let Err(error) = result {
                tracing::error!(recipe = %recipe.source, error = %format!("{error:#}"), "Could not create blueprint item from recipe");
            }
        }

        crate::diagnostics::heap::log_load_step("blueprints");
        report.items = definitions.len();
        report.builder_items = definitions.iter().filter(|definition| definition.has_builder).count();
        Ok(Self::from_parts(
            assets, gameplay, definitions, by_name, recipes, codexes, functions, plants, name_generator, lua_module_cache, lua_api_contract, lua_backend,
            default_max_stack, default_price, default_time_to_live, blueprint_price_factor,
            missing_icon, object_missing_icon, default_pickup_sounds, report,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn from_parts(
        assets: Arc<AssetDatabase>, gameplay: Arc<GameplayDatabases>, definitions: Vec<Arc<ItemDefinition>>, by_name: BTreeMap<Arc<str>, u32>,
        recipes: Arc<RecipeDatabase>, codexes: Arc<CodexDatabase>, functions: Arc<StoredFunctionDatabase>, plants: Arc<PlantDatabase>,
        name_generator: Arc<PatternedNameGenerator>, lua_module_cache: Arc<AssetLuaModuleCache>, lua_api_contract: LuaApiContract,
        lua_backend: LuaBackend, default_max_stack: u64, default_price: u64,
        default_time_to_live: f32, blueprint_price_factor: f32, missing_icon: Arc<JsonValue>, object_missing_icon: Arc<JsonValue>,
        default_pickup_sounds: Arc<JsonValue>, report: ItemDatabaseReport,
    ) -> Self {
        Self {
            assets, gameplay, definitions: definitions.into(), by_name: Arc::new(by_name), recipes, codexes, functions, plants, name_generator, lua_module_cache, lua_api_contract, lua_backend,
            default_max_stack, default_price, default_time_to_live, blueprint_price_factor, missing_icon,
            object_missing_icon, default_pickup_sounds, report,
            live_player_inventories: LivePlayerInventories::default(),
        }
    }

    /// Whether `other` is a clone of this database (loading makes several).
    pub(crate) fn is_same_database(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.definitions, &other.definitions) && Arc::ptr_eq(&self.recipes, &other.recipes)
            && Arc::ptr_eq(&self.live_player_inventories.0, &other.live_player_inventories.0)
    }

    /// Vanilla `ItemDatabase::ageItem(item, aging)`: true when the item
    /// changed (it may have become another item, or nothing).
    pub fn age_item(&self, slot: &mut Option<ItemStack>, aging: f64) -> Result<bool> {
        let Some(stack) = slot.as_ref() else { return Ok(false) };
        let scripts = stack.definition().aging_scripts();
        if scripts.is_empty() { return Ok(false); }
        let original = stack.descriptor();
        #[cfg(feature = "rustlua")]
        let aged = {
            let sources = scripts.iter().map(|path| Ok((path.to_string(), self.lua_module_cache().source(path)?))).collect::<Result<Vec<_>>>()?;
            crate::starbound_lua::luars::execute_item_aging(
                self, &sources, &original.to_json(), aging)
                .with_context(|| format!("age item '{}'", original.name()))?
        };
        #[cfg(not(feature = "rustlua"))]
        let aged: Option<JsonValue> = { let _ = aging; None };
        let Some(aged) = aged else { return Ok(false) };
        let aged = ItemDescriptor::parse(&aged)?;
        if aged == original { return Ok(false); }
        *slot = if aged.is_null() { None } else { Some(self.create(&aged)?) };
        Ok(true)
    }

    /// Replicated inventories of the Players currently in a World.
    pub fn live_player_inventories(&self) -> &LivePlayerInventories { &self.live_player_inventories }

    pub fn report(&self) -> ItemDatabaseReport { self.report.clone() }
    pub fn count(&self) -> usize { self.definitions.len() }
    pub fn contains(&self, name: &str) -> bool { self.by_name.contains_key(name) }
    pub fn definition(&self, name: &str) -> Option<&Arc<ItemDefinition>> {
        self.definitions.get(*self.by_name.get(name)? as usize)
    }
    pub fn definition_by_id(&self, id: u32) -> Option<&Arc<ItemDefinition>> { self.definitions.get(id as usize) }
    pub fn recipes(&self) -> &Arc<RecipeDatabase> { &self.recipes }
    pub fn codexes(&self) -> &Arc<CodexDatabase> { &self.codexes }
    pub(crate) fn functions(&self) -> &StoredFunctionDatabase { self.functions.as_ref() }
    pub(crate) fn plants(&self) -> &PlantDatabase { self.plants.as_ref() }
    pub(crate) fn assets_arc(&self) -> &Arc<AssetDatabase> { &self.assets }
    pub(crate) fn gameplay_arc(&self) -> &Arc<GameplayDatabases> { &self.gameplay }
    pub(crate) fn gameplay(&self) -> &GameplayDatabases { self.gameplay.as_ref() }
    pub(crate) fn name_generator_arc(&self) -> &Arc<PatternedNameGenerator> { &self.name_generator }
    pub(crate) fn lua_module_cache(&self) -> &Arc<AssetLuaModuleCache> { &self.lua_module_cache }
    pub const fn lua_api_contract(&self) -> LuaApiContract { self.lua_api_contract }
    pub const fn lua_backend(&self) -> LuaBackend { self.lua_backend }
    pub fn item_type(&self, name: &str) -> Result<ItemType> {
        self.definition(name).map(|value| value.item_type()).with_context(|| format!("No such item '{name}'"))
    }
    pub fn item_tags(&self, name: &str) -> Result<Vec<String>> {
        Ok(self.definition(name).with_context(|| format!("No such item '{name}'"))?.tags.iter().map(ToString::to_string).collect())
    }
    pub fn item_has_tag(&self, name: &str, tag: &str) -> Result<bool> {
        Ok(self.definition(name).with_context(|| format!("No such item '{name}'"))?.tags.iter().any(|value| value.as_ref() == tag))
    }

    pub fn resolve_config(&self, descriptor: &ItemDescriptor, level: Option<f64>, seed: Option<u64>) -> Result<ResolvedItemConfig> {
        if descriptor.is_null() { bail!("cannot resolve a null item descriptor"); }
        let definition = self.definition(descriptor.name()).cloned()
            .with_context(|| format!("No such item '{}'", descriptor.name()))?;
        let mut config = if let Some(path) = definition.assets_config() {
            self.assets.read_json(path).with_context(|| format!("load item configuration {path}"))?.as_ref().clone()
        } else {
            JsonValue::Object(JsonMap::new())
        };
        config = json_merge(config, definition.custom_config().clone());
        if definition.source_kind == SourceKind::Object {
            let object = config.as_object_mut().context("object item source must be a JSON object")?;
            if !object.contains_key("inventoryIcon") { object.insert("inventoryIcon".to_owned(), self.object_missing_icon.as_ref().clone()); }
            object.insert("itemName".to_owned(), JsonValue::String(definition.name().to_owned()));
            object.entry("tooltipKind".to_owned()).or_insert_with(|| JsonValue::String("object".to_owned()));
            if !object.contains_key("printable") { object.insert("printable".to_owned(), JsonValue::Bool(object.contains_key("price"))); }
            object.remove("scripts");
        }
        let mut parameters = descriptor.parameters().as_ref().clone();
        if let Some(builder) = config.get("builder").and_then(JsonValue::as_str).map(str::to_owned) {
            (config, parameters) = ItemBuilderRuntime::execute(
                self, self.assets.as_ref(), &builder, definition.directory(), config, parameters, level, seed, definition.name(),
            )?;
        }
        Ok(ResolvedItemConfig {
            directory: Arc::clone(&definition.directory), definition,
            config: Arc::new(config), parameters: Arc::new(parameters),
        })
    }

    pub fn create(&self, descriptor: &ItemDescriptor) -> Result<ItemStack> { self.create_with_context(descriptor, None, None) }

    /// Instantiate one or more legal stacks without re-running a Lua builder
    /// for every chunk. Vanilla `Item::setCount` clamps one Item to maxStack;
    /// services that must preserve a larger aggregate count use this splitter.
    pub fn create_stacks(&self, descriptor: &ItemDescriptor) -> Result<Vec<ItemStack>> {
        if descriptor.is_empty() { return Ok(Vec::new()); }
        let prototype = self.create(descriptor)?;
        // An absurd count (a negative one wraps) is one full stack, as it is
        // for a Vanilla item, instead of filling the memory with stacks.
        const MAX_STACKS: u64 = 4096;
        let mut remaining = descriptor.count();
        if remaining / prototype.max_stack().max(1) > MAX_STACKS { remaining = prototype.max_stack(); }
        let mut stacks = Vec::new();
        while remaining > 0 {
            let count = remaining.min(prototype.max_stack());
            let mut stack = prototype.clone();
            let overflow = stack.set_count(count, false);
            debug_assert_eq!(overflow, 0);
            stacks.push(stack);
            remaining -= count;
        }
        Ok(stacks)
    }

    pub fn create_with_context(&self, descriptor: &ItemDescriptor, level: Option<f64>, seed: Option<u64>) -> Result<ItemStack> {
        let resolved = match self.resolve_config(descriptor, level, seed) {
            Ok(config) => config,
            Err(error) => {
                let error_text = format!("{error:#}");
                crate::starbound_lua::gameplay::report::record_error(
                    crate::starbound_lua::gameplay::report::classify_error(&error_text),
                    "ItemBuilder",
                    descriptor.name(),
                    &error_text,
                );
                tracing::error!(item = %descriptor.name(), error = %error_text, "could not instantiate item; using perfectlygenericitem");
                let fallback = ItemDescriptor::new("perfectlygenericitem", descriptor.count(), JsonValue::Object(JsonMap::new()))?;
                self.resolve_config(&fallback, None, None)?
            }
        };
        ItemStack::from_resolved(resolved, descriptor.count(), self)
    }

    fn currency_value(&self, descriptor: &ItemDescriptor) -> Result<(String, u64)> {
        let item = self.create(descriptor)?;
        if item.definition().item_type() != ItemType::CurrencyItem { bail!("item '{}' is not currency", descriptor.name()); }
        let currency = item.raw_instance_value("currency").and_then(JsonValue::as_str)
            .with_context(|| format!("currency item '{}' has no string currency", descriptor.name()))?;
        let value = required_u64(item.raw_instance_value("value"), "currency item value")?;
        Ok((currency.to_owned(), value.checked_mul(item.count()).context("currency total value overflow")?))
    }

    fn output_metadata(&self, descriptor: &ItemDescriptor) -> Result<(String, String)> {
        let item = self.create(descriptor)?;
        Ok((item.rarity()?.to_owned(), item.category().to_owned()))
    }

    /// The item an unknown name stands for (`ItemDatabase::item`).
    pub fn or_generic(&self, descriptor: ItemDescriptor) -> ItemDescriptor {
        if descriptor.is_null() || self.definition(descriptor.name()).is_some() { return descriptor; }
        ItemDescriptor::new("perfectlygenericitem", descriptor.count(), JsonValue::Object(JsonMap::new())).unwrap_or(descriptor)
    }
    pub fn default_max_stack(&self) -> u64 { self.default_max_stack }
    pub fn default_price(&self) -> u64 { self.default_price }
    pub fn default_time_to_live(&self) -> f32 { self.default_time_to_live }
    pub fn blueprint_price_factor(&self) -> f32 { self.blueprint_price_factor }
    pub fn missing_icon(&self) -> &JsonValue { &self.missing_icon }
    pub fn default_pickup_sounds(&self) -> &JsonValue { &self.default_pickup_sounds }
}

fn item_extensions() -> [(ItemType, &'static str); 23] {
    [
        (ItemType::Generic, "item"), (ItemType::LiquidItem, "liqitem"),
        (ItemType::MaterialItem, "matitem"), (ItemType::MiningTool, "miningtool"),
        (ItemType::Flashlight, "flashlight"), (ItemType::WireTool, "wiretool"),
        (ItemType::BeamMiningTool, "beamaxe"), (ItemType::TillingTool, "tillingtool"),
        (ItemType::PaintingBeamTool, "painttool"), (ItemType::HarvestingTool, "harvestingtool"),
        (ItemType::HeadArmor, "head"), (ItemType::ChestArmor, "chest"),
        (ItemType::LegsArmor, "legs"), (ItemType::BackArmor, "back"),
        (ItemType::CurrencyItem, "currency"), (ItemType::Consumable, "consumable"),
        (ItemType::Blueprint, "blueprint"), (ItemType::InspectionTool, "inspectiontool"),
        (ItemType::InstrumentItem, "instrument"), (ItemType::ThrownItem, "thrownitem"),
        (ItemType::UnlockItem, "unlock"), (ItemType::ActiveItem, "activeitem"),
        (ItemType::AugmentItem, "augment"),
    ]
}

fn insert_definition(definitions: &mut Vec<Arc<ItemDefinition>>, by_name: &mut BTreeMap<Arc<str>, u32>, definition: ItemDefinition) -> Result<()> {
    if by_name.contains_key(definition.name.as_ref()) { bail!("Duplicate item name '{}' found", definition.name); }
    let id = definition.id;
    let name = Arc::clone(&definition.name);
    definitions.push(Arc::new(definition));
    by_name.insert(name, id);
    Ok(())
}

fn compile_definition(id: u32, item_type: ItemType, path: &str, value: &JsonValue, source_kind: SourceKind) -> Result<ItemDefinition> {
    let name_key = if source_kind == SourceKind::Object { "objectName" } else { "itemName" };
    let name = value.get(name_key).and_then(JsonValue::as_str).with_context(|| format!("{path} is missing string {name_key}"))?;
    if name.is_empty() { bail!("{path}.{name_key} cannot be empty"); }
    if source_kind == SourceKind::Object && value.get("inventoryIcon").is_none() {
        tracing::warn!(item = name, asset = path, "Object item is missing inventoryIcon; using Vanilla default");
    }
    let directory = asset_directory(path)?;
    let tags = string_set(value.get("itemTags"), &format!("{path}.itemTags"))?;
    let aging_scripts = string_list(value.get("itemAgingScripts"), &format!("{path}.itemAgingScripts"))?
        .into_iter().map(|script| {
            if source_kind == SourceKind::Object { Ok(Arc::<str>::from(script)) }
            else { AssetReference::relative_to(&directory, &script).map(|reference| Arc::<str>::from(reference.join())).with_context(|| format!("resolve {path}.itemAgingScripts entry '{script}'")) }
        }).collect::<Result<Vec<_>>>()?;
    Ok(ItemDefinition {
        id, item_type, name: Arc::from(name),
        friendly_name: Arc::from(value.get("shortdescription").and_then(JsonValue::as_str).unwrap_or("")),
        tags: tags.into(), aging_scripts: aging_scripts.into(), assets_config: Some(Arc::from(path)),
        custom_config: Arc::new(JsonValue::Null), directory: Arc::from(directory), source_kind,
        has_builder: value.get("builder").and_then(JsonValue::as_str).is_some(),
        animator: Default::default(),
    })
}

fn generated_definition(id: u32, item_type: ItemType, name: &str, friendly_name: &str, directory: Arc<str>, custom_config: JsonValue) -> ItemDefinition {
    let has_builder = custom_config.get("builder").and_then(JsonValue::as_str).is_some();
    ItemDefinition {
        id, item_type, name: Arc::from(name), friendly_name: Arc::from(friendly_name),
        tags: Arc::<[Arc<str>]>::from([]), aging_scripts: Arc::<[Arc<str>]>::from([]), assets_config: None,
        custom_config: Arc::new(custom_config), directory, source_kind: SourceKind::Generated, has_builder,
        animator: Default::default(),
    }
}

fn asset_directory(path: &str) -> Result<String> {
    let reference = AssetReference::parse(path)?;
    let index = reference.base_path.rfind('/').unwrap_or(0);
    Ok(reference.base_path[..=index].to_owned())
}

fn string_set(value: Option<&JsonValue>, context: &str) -> Result<Vec<Arc<str>>> {
    let mut result = BTreeSet::new();
    // Json::opt: null counts as absent.
    if let Some(value) = value.filter(|value| !value.is_null()) {
        for entry in value.as_array().with_context(|| format!("{context} must be an array"))? {
            result.insert(Arc::<str>::from(entry.as_str().with_context(|| format!("{context} entries must be strings"))?));
        }
    }
    Ok(result.into_iter().collect())
}

fn string_list(value: Option<&JsonValue>, context: &str) -> Result<Vec<String>> {
    let Some(value) = value.filter(|value| !value.is_null()) else { return Ok(Vec::new()); };
    value.as_array().with_context(|| format!("{context} must be an array"))?.iter()
        .map(|entry| entry.as_str().map(str::to_owned).with_context(|| format!("{context} entries must be strings"))).collect()
}

fn required_u64(value: Option<&JsonValue>, context: &str) -> Result<u64> {
    value.and_then(|value| value.as_i64().and_then(|value| u64::try_from(value).ok()).or_else(|| value.as_u64()))
        .with_context(|| format!("{context} must be a non-negative integer"))
}

fn vanilla_integer_u64(value: Option<&JsonValue>, context: &str) -> Result<u64> {
    let value = value.with_context(|| format!("{context} must be numeric"))?;
    // Item calls Json::toInt(), which accepts both Json::Int and
    // Json::Float and truncates floating values toward zero. The signed result
    // is assigned to Item::m_price (uint64_t), so negative sentinels preserve
    // their native two's-complement bit pattern.
    value
        .star_i64()
        .map(|value| value as u64)
        .with_context(|| format!("{context} must use Vanilla Json::toInt semantics"))
}

fn required_f32(value: Option<&JsonValue>, context: &str) -> Result<f32> {
    let value = value.and_then(JsonValue::as_f64).with_context(|| format!("{context} must be numeric"))?;
    if !value.is_finite() || value < f32::MIN as f64 || value > f32::MAX as f64 { bail!("{context} must fit a finite f32"); }
    Ok(value as f32)
}

#[derive(Debug, Clone)]
pub struct ItemStack {
    definition: Arc<ItemDefinition>,
    parameters: Arc<JsonValue>,
    count: u64,
    max_stack: u64,
    config: Arc<JsonValue>,
}

impl ItemStack {
    fn from_resolved(resolved: ResolvedItemConfig, count: u64, database: &ItemDatabase) -> Result<Self> {
        let fallback = JsonValue::Number(serde_json::Number::from(database.default_max_stack));
        let configured_max_stack = required_u64(Some(resolved.instance_value("maxStack", &fallback)), "item maxStack")?;
        let max_stack = if resolved.definition.item_type() == ItemType::Blueprint { 1 } else { configured_max_stack };
        if max_stack == 0 { bail!("item '{}' has maxStack 0", resolved.definition.name()); }
        Ok(Self {
            definition: resolved.definition, parameters: resolved.parameters,
            count: count.min(max_stack), max_stack, config: resolved.config,
        })
    }

    pub fn definition(&self) -> &Arc<ItemDefinition> { &self.definition }
    pub fn name(&self) -> &str { self.definition.name() }
    pub fn count(&self) -> u64 { self.count }
    pub fn max_stack(&self) -> u64 { self.max_stack }
    pub fn parameters(&self) -> &JsonValue { &self.parameters }
    pub fn config(&self) -> &JsonValue { &self.config }
    pub fn item_type(&self) -> ItemType { self.definition.item_type() }
    pub fn tags(&self) -> &[Arc<str>] { self.definition.tags() }
    pub fn is_currency(&self) -> bool { self.item_type() == ItemType::CurrencyItem }
    pub fn currency_value(&self) -> Result<Option<(&str, u64)>> {
        if !self.is_currency() { return Ok(None); }
        let currency = self.raw_instance_value("currency").and_then(JsonValue::as_str)
            .with_context(|| format!("currency item '{}' has no string currency", self.name()))?;
        let value = required_u64(self.raw_instance_value("value"), "currency item value")?;
        Ok(Some((currency, value.checked_mul(self.count).context("currency total value overflow")?)))
    }
    pub fn friendly_name(&self) -> &str {
        self.raw_instance_value("shortdescription").and_then(JsonValue::as_str).unwrap_or("")
    }
    pub fn description(&self) -> &str {
        self.raw_instance_value("description").and_then(JsonValue::as_str).unwrap_or("")
    }
    pub fn rarity(&self) -> Result<&str> {
        self.raw_instance_value("rarity").and_then(JsonValue::as_str)
            .with_context(|| format!("item '{}' rarity must be a string", self.name()))
    }
    pub fn two_handed(&self) -> Result<bool> {
        match self.raw_instance_value("twoHanded") {
            None => Ok(false),
            Some(JsonValue::Bool(value)) => Ok(*value),
            Some(_) => bail!("item '{}' twoHanded must be boolean", self.name()),
        }
    }
    pub fn unit_price(&self, database: &ItemDatabase) -> Result<u64> {
        let fallback = JsonValue::Number(serde_json::Number::from(database.default_price));
        let price = vanilla_integer_u64(Some(self.instance_value("price", &fallback)), "item price")?;
        if self.item_type() != ItemType::Blueprint { return Ok(price); }
        let scaled = (price as f64) * f64::from(database.blueprint_price_factor);
        Ok((scaled as i32) as u64)
    }
    pub fn price(&self, database: &ItemDatabase) -> Result<u64> {
        Ok(self.unit_price(database)?.wrapping_mul(self.count))
    }
    pub fn tooltip_kind(&self) -> &str {
        self.raw_instance_value("tooltipKind").and_then(JsonValue::as_str).unwrap_or("")
    }
    pub fn category(&self) -> &str {
        self.raw_instance_value("category").and_then(JsonValue::as_str).unwrap_or("")
    }
    pub fn time_to_live(&self, database: &ItemDatabase) -> Result<f32> {
        let fallback = serde_json::Number::from_f64(f64::from(database.default_time_to_live))
            .map(JsonValue::Number).context("default item timeToLive is non-finite")?;
        required_f32(Some(self.instance_value("timeToLive", &fallback)), "item timeToLive")
    }
    pub fn is_empty(&self) -> bool { self.count == 0 }
    pub fn descriptor(&self) -> ItemDescriptor {
        ItemDescriptor { name: Arc::clone(&self.definition.name), count: self.count, parameters: Arc::clone(&self.parameters) }
    }
    pub fn matches_descriptor(&self, descriptor: &ItemDescriptor, exact_match: bool) -> bool {
        descriptor.matches(&self.descriptor(), exact_match)
    }
    pub fn stackable_with(&self, other: &Self) -> bool {
        self.name() == other.name() && self.parameters.as_ref() == other.parameters.as_ref()
    }
    pub fn could_stack(&self, other: &Self) -> u64 {
        if self.stackable_with(other) && self.count < self.max_stack {
            (self.max_stack - self.count).min(other.count)
        } else { 0 }
    }
    pub fn stack_with(&mut self, other: &mut Self) -> bool {
        let count = self.could_stack(other);
        if count == 0 || !other.consume(count) { return false; }
        self.count += count;
        true
    }
    pub fn set_count(&mut self, count: u64, overfill: bool) -> u64 {
        self.count = if overfill { count } else { count.min(self.max_stack) };
        count.saturating_sub(self.count)
    }
    pub fn consume(&mut self, count: u64) -> bool {
        if self.count < count { return false; }
        self.count -= count;
        true
    }
    pub fn take(&mut self, maximum: u64) -> Option<Self> {
        let count = self.count.min(maximum);
        if count == 0 { return None; }
        self.count -= count;
        let mut result = self.clone();
        result.count = count;
        Some(result)
    }
    pub fn raw_instance_value(&self, key: &str) -> Option<&JsonValue> {
        self.parameters.get(key).or_else(|| self.config.get(key))
    }
    pub fn instance_value<'a>(&'a self, key: &str, fallback: &'a JsonValue) -> &'a JsonValue {
        self.raw_instance_value(key).unwrap_or(fallback)
    }
}

#[derive(Debug, Clone)]
pub struct ItemBag { slots: Vec<Option<ItemStack>> }

impl ItemBag {
    pub fn new(size: usize) -> Self { Self { slots: vec![None; size] } }
    pub fn size(&self) -> usize { self.slots.len() }
    pub fn resize(&mut self, size: usize) -> Vec<ItemStack> {
        let mut lost = Vec::new();
        while self.slots.len() > size {
            let item = self.slots.pop().flatten();
            if let Some(item) = item.and_then(|item| self.add_items(item)) {
                if !item.is_empty() { lost.push(item); }
            }
        }
        self.slots.resize(size, None);
        lost
    }
    pub fn clear_items(&mut self) {
        self.slots.iter_mut().for_each(|slot| *slot = None);
    }
    pub fn take_all(&mut self) -> Vec<ItemStack> {
        self.slots.iter_mut().filter_map(Option::take).filter(|item| !item.is_empty()).collect()
    }
    pub fn slots(&self) -> &[Option<ItemStack>] { &self.slots }
    pub fn slots_mut(&mut self) -> &mut [Option<ItemStack>] { &mut self.slots }
    /// `ItemDatabase::ageItem` over every slot; true when any item changed.
    pub fn age_items(&mut self, database: &ItemDatabase, aging: f64) -> Result<bool> {
        let mut changed = false;
        for slot in &mut self.slots { changed |= database.age_item(slot, aging)?; }
        Ok(changed)
    }
    pub fn iter(&self) -> std::slice::Iter<'_, Option<ItemStack>> { self.slots.iter() }
    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, Option<ItemStack>> { self.slots.iter_mut() }
    pub fn at(&self, index: usize) -> Result<Option<&ItemStack>> {
        self.slots.get(index).map(Option::as_ref).context("item bag slot out of bounds")
    }
    pub fn set_item(&mut self, index: usize, item: Option<ItemStack>) -> Result<()> {
        *self.slots.get_mut(index).context("item bag slot out of bounds")? = item.filter(|item| !item.is_empty());
        Ok(())
    }
    pub fn put_items(&mut self, index: usize, mut item: ItemStack) -> Result<Option<ItemStack>> {
        if item.is_empty() { return Ok(None); }
        let slot = self.slots.get_mut(index).context("item bag slot out of bounds")?;
        match slot {
            Some(stored) => { stored.stack_with(&mut item); Ok((!item.is_empty()).then_some(item)) }
            None => { *slot = Some(item); Ok(None) }
        }
    }
    pub fn take_items(&mut self, index: usize, count: u64) -> Result<Option<ItemStack>> {
        let slot = self.slots.get_mut(index).context("item bag slot out of bounds")?;
        let result = slot.as_mut().and_then(|item| item.take(count));
        if slot.as_ref().is_some_and(ItemStack::is_empty) { *slot = None; }
        Ok(result)
    }
    pub fn take_slot(&mut self, index: usize, count: u64) -> Result<Option<ItemStack>> {
        self.take_items(index, count)
    }
    pub fn swap_items(&mut self, index: usize, mut item: Option<ItemStack>, try_combine: bool) -> Result<Option<ItemStack>> {
        let slot = self.slots.get_mut(index).context("item bag slot out of bounds")?;
        item = item.filter(|item| !item.is_empty());
        if item.is_none() {
            return Ok(slot.take());
        }
        if slot.is_none() {
            *slot = item.take();
            return Ok(None);
        }
        if try_combine {
            let combined = {
                let stored = slot.as_mut().expect("slot checked as occupied");
                let incoming = item.as_mut().expect("incoming item checked as present");
                stored.stack_with(incoming)
            };
            if combined {
                return Ok(item.filter(|item| !item.is_empty()));
            }
        }
        std::mem::swap(slot, &mut item);
        Ok(item)
    }
    pub fn consume_slot(&mut self, index: usize, count: u64) -> Result<bool> {
        let slot = self.slots.get_mut(index).context("item bag slot out of bounds")?;
        let consumed = slot.as_mut().is_some_and(|item| item.consume(count));
        if slot.as_ref().is_some_and(ItemStack::is_empty) { *slot = None; }
        Ok(consumed)
    }
    pub fn consume_descriptor(&mut self, descriptor: &ItemDescriptor, exact_match: bool) -> bool {
        let mut left = descriptor.count();
        let mut locations = Vec::new();
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(item) = slot else { continue; };
            if item.matches_descriptor(descriptor, exact_match) {
                let count = item.count().min(left);
                locations.push((index, count));
                left -= count;
                if left == 0 { break; }
            }
        }
        if left != 0 { return false; }
        for (index, count) in locations {
            let consumed = self.consume_slot(index, count).expect("validated item bag slot");
            debug_assert!(consumed);
        }
        true
    }
    pub fn available(&self, descriptor: &ItemDescriptor, exact_match: bool) -> u64 {
        if descriptor.count() == 0 { return 0; }
        self.slots.iter().flatten().filter(|item| item.matches_descriptor(descriptor, exact_match))
            .map(ItemStack::count).sum::<u64>() / descriptor.count()
    }
    pub fn add_items(&mut self, mut item: ItemStack) -> Option<ItemStack> {
        if item.is_empty() { return None; }
        loop {
            let Some(index) = self.best_slot_available(&item, false) else { return Some(item); };
            match &mut self.slots[index] {
                Some(stored) => { stored.stack_with(&mut item); if item.is_empty() { return None; } }
                slot @ None => { *slot = Some(item); return None; }
            }
        }
    }
    pub fn stack_items(&mut self, mut item: ItemStack) -> Option<ItemStack> {
        if item.is_empty() { return None; }
        loop {
            let Some(index) = self.best_slot_available(&item, true) else { return Some(item); };
            self.slots[index].as_mut().expect("occupied stack slot").stack_with(&mut item);
            if item.is_empty() { return None; }
        }
    }
    pub fn items_can_fit(&self, item: &ItemStack) -> u64 {
        if item.is_empty() { return 0; }
        let stack_space = self.slots.iter().flatten()
            .map(|stored| stored.could_stack(item))
            .fold(0u64, u64::saturating_add);
        let empty_space = (self.slots.iter().filter(|slot| slot.is_none()).count() as u64)
            .saturating_mul(item.max_stack());
        item.count().min(stack_space.saturating_add(empty_space))
    }
    /// Vanilla `ItemBag::itemsFitWhere` (literal: the bag is not modified
    /// while searching, so a slot can repeat). Returns (leftover, slots).
    pub fn items_fit_where(&self, item: &ItemStack) -> (u64, Vec<usize>) {
        if item.is_empty() { return (0, Vec::new()); }
        let mut count = item.count();
        let mut slots = Vec::new();
        while count > 0 {
            let Some(slot) = self.best_slot_available(item, false) else { break };
            slots.push(slot);
            let available = match &self.slots[slot] { None => item.count(), Some(stored) => stored.could_stack(item) };
            if available == 0 { break; }
            count -= available.min(count);
        }
        (count, slots)
    }
    pub fn items_can_stack(&self, item: &ItemStack) -> u64 {
        if item.is_empty() { return 0; }
        item.count().min(self.slots.iter().flatten()
            .map(|stored| stored.could_stack(item))
            .fold(0u64, u64::saturating_add))
    }
    pub fn condense_stacks(&mut self) {
        if self.slots.len() < 2 { return; }
        for index in (1..self.slots.len()).rev() {
            let Some(mut later) = self.slots[index].take() else { continue; };
            for earlier_index in 0..index {
                let Some(mut earlier) = self.slots[earlier_index].take() else { continue; };
                later.stack_with(&mut earlier);
                if !earlier.is_empty() { self.slots[earlier_index] = Some(earlier); }
                if later.is_empty() { break; }
            }
            if !later.is_empty() { self.slots[index] = Some(later); }
        }
    }
    pub fn to_json(&self) -> JsonValue {
        JsonValue::Array(self.slots.iter().map(|slot| {
            slot.as_ref().map(ItemStack::descriptor).map(|descriptor| descriptor.to_json()).unwrap_or(JsonValue::Null)
        }).collect())
    }
    pub fn from_json(value: &JsonValue, database: &ItemDatabase) -> Result<Self> {
        let values = value.as_array().context("ItemBag JSON store must be an array")?;
        let mut bag = Self::new(values.len());
        for (index, value) in values.iter().enumerate() {
            let descriptor = ItemDescriptor::parse(value)
                .with_context(|| format!("parse ItemBag slot {index}"))?;
            if !descriptor.is_empty() { bag.slots[index] = Some(database.create(&descriptor)?); }
        }
        Ok(bag)
    }
    fn best_slot_available(&self, item: &ItemStack, stacks_only: bool) -> Option<usize> {
        self.slots.iter().position(|slot| slot.as_ref().is_some_and(|stored| stored.could_stack(item) != 0))
            .or_else(|| (!stacks_only).then(|| self.slots.iter().position(Option::is_none)).flatten())
    }
    pub fn write(&self, writer: &mut DataWriter) -> Result<()> {
        writer.write_vlq_u64(self.slots.len() as u64);
        let set_size = self.slots.iter().rposition(Option::is_some).map_or(0, |index| index + 1);
        writer.write_vlq_u64(set_size as u64);
        for slot in &self.slots[..set_size] {
            slot.as_ref().map(ItemStack::descriptor).unwrap_or_else(ItemDescriptor::empty).write(writer)?;
        }
        Ok(())
    }
    pub fn read(reader: &mut DataReader<'_>, database: &ItemDatabase) -> Result<Self> {
        const MAX_SLOTS: usize = 1_000_000;
        let size = usize::try_from(reader.read_vlq_u64()?).context("item bag size does not fit usize")?;
        if size > MAX_SLOTS { bail!("item bag exceeds safety limit: {size}"); }
        let set_size = usize::try_from(reader.read_vlq_u64()?).context("item bag set size does not fit usize")?;
        if set_size > size { bail!("item bag set size {set_size} exceeds bag size {size}"); }
        let mut bag = Self::new(size);
        for index in 0..set_size {
            let descriptor = ItemDescriptor::read(reader)?;
            if !descriptor.is_empty() { bag.slots[index] = Some(database.create(&descriptor)?); }
        }
        Ok(bag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn stack(name: &str, count: u64, max_stack: u64) -> ItemStack {
        ItemStack {
            definition: Arc::new(ItemDefinition {
                id: 0, item_type: ItemType::Generic, name: Arc::from(name), friendly_name: Arc::from(name),
                tags: Arc::<[Arc<str>]>::from([]), aging_scripts: Arc::<[Arc<str>]>::from([]),
                assets_config: Some(Arc::from("/test.item")), custom_config: Arc::new(JsonValue::Null),
                directory: Arc::from("/"), source_kind: SourceKind::Item, has_builder: false, animator: Default::default(),
            }),
            parameters: Arc::new(JsonValue::Object(JsonMap::new())), count, max_stack,
            config: Arc::new(JsonValue::Object(JsonMap::new())),
        }
    }
    fn descriptor(name: &str, count: u64) -> ItemDescriptor {
        ItemDescriptor::new(name, count, JsonValue::Object(JsonMap::new())).unwrap()
    }
    #[test]
    fn vanilla_signed_item_price_wraps_into_unsigned_storage() {
        assert_eq!(
            vanilla_integer_u64(Some(&serde_json::json!(-1)), "item price").unwrap(),
            u64::MAX,
        );
    }

    #[test]
    fn vanilla_float_item_price_uses_json_to_int_truncation() {
        assert_eq!(
            vanilla_integer_u64(Some(&serde_json::json!(-1.0)), "item price").unwrap(),
            u64::MAX,
        );
        assert_eq!(
            vanilla_integer_u64(Some(&serde_json::json!(125.9)), "item price").unwrap(),
            125,
        );
    }

    #[test]
    fn descriptor_datastream_round_trips() {
        let descriptor = ItemDescriptor::new(
            "dirtmaterial",
            42,
            serde_json::json!({"colorIndex": 3}),
        ).unwrap();
        let mut writer = DataWriter::new();
        descriptor.write(&mut writer).unwrap();
        let bytes = writer.into_inner();
        let mut reader = DataReader::new(&bytes);
        assert_eq!(ItemDescriptor::read(&mut reader).unwrap(), descriptor);
        reader.finish().unwrap();
    }

    #[test]
    fn descriptor_null_parameters_become_an_empty_object() {
        let descriptor = ItemDescriptor::new("coal", 1, JsonValue::Null).unwrap();
        assert_eq!(descriptor.parameters().as_object().map(JsonMap::len), Some(0));
    }

    /// EpochTimer counts World time across unloads and never backwards;
    /// items without aging scripts do not age.
    #[test]
    fn epoch_timer_counts_time_spent_unloaded() {
        let mut timer = EpochTimer::default();
        timer.update(100.0);
        assert_eq!(timer.elapsed_time, 0.0);
        timer.update(100.5);
        // Saved, World unloaded for an hour, loaded again.
        let mut timer: EpochTimer = serde_json::from_value(serde_json::to_value(timer).unwrap()).unwrap();
        timer.update(3700.5);
        assert_eq!(timer.elapsed_time, 3600.5);
        timer.update(50.0);
        assert_eq!(timer.elapsed_time, 3600.5);
        assert_eq!(serde_json::to_value(EpochTimer::default()).unwrap(), serde_json::json!({"lastEpochTime": null, "elapsedTime": 0.0}));
    }
    #[test]
    fn bag_consumption_is_transactional() {
        let mut bag = ItemBag::new(3);
        bag.set_item(0, Some(stack("coal", 2, 1000))).unwrap();
        bag.set_item(1, Some(stack("coal", 3, 1000))).unwrap();
        assert!(!bag.consume_descriptor(&descriptor("coal", 6), true));
        assert_eq!(bag.available(&descriptor("coal", 1), true), 5);
        assert!(bag.consume_descriptor(&descriptor("coal", 5), true));
        assert_eq!(bag.slots.iter().flatten().count(), 0);
    }
    #[test]
    fn bag_stacks_before_empty_slot() {
        let mut bag = ItemBag::new(2);
        bag.set_item(0, Some(stack("dirtmaterial", 900, 1000))).unwrap();
        assert!(bag.add_items(stack("dirtmaterial", 200, 1000)).is_none());
        assert_eq!(bag.slots[0].as_ref().unwrap().count(), 1000);
        assert_eq!(bag.slots[1].as_ref().unwrap().count(), 100);
    }

    #[test]
    fn bag_condense_matches_vanilla_late_stack_direction() {
        let mut bag = ItemBag::new(3);
        bag.set_item(0, Some(stack("coal", 250, 1000))).unwrap();
        bag.set_item(2, Some(stack("coal", 800, 1000))).unwrap();
        bag.condense_stacks();
        assert_eq!(bag.slots[0].as_ref().unwrap().count(), 50);
        assert_eq!(bag.slots[2].as_ref().unwrap().count(), 1000);
    }
}

pub(crate) mod player_directory;
