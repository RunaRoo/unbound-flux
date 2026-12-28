//! Persistent semantic mirror of the stock Player inventory.
//!
//! Vanilla's `Player` entity is client-mastered: the server accepts validated
//! Player NetElement state and uses `GiveItem` for server-originated grants.
//! Flux follows that ownership model instead of treating ordinary crafting,
//! placement, pickup, and inventory movement as unauthorized item creation.
//! The decoded mirror is persisted for observability and server APIs, while
//! slot types, item descriptors, currency limits, and equipment compatibility
//! remain strictly validated.

use crate::{
    assets::AssetDatabase,
    item::{
        player_wire::{
            PlayerInventorySlot, PlayerInventoryWireLayout, PlayerInventoryWireState,
            SelectedActionBarLocation, EQUIPMENT_SLOT_NAMES, ESSENTIAL_SLOT_NAMES, ESSENTIAL_WIRE_NAMES,
        },
        ItemBag, ItemDatabase, ItemStack, ItemType,
    },
    root::ItemDescriptor,
};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const EQUIPMENT_SLOTS: &[&str] = &[
    "headSlot", "chestSlot", "legsSlot", "backSlot",
    "headCosmeticSlot", "chestCosmeticSlot", "legsCosmeticSlot", "backCosmeticSlot",
];
const ESSENTIAL_SLOTS: &[&str] = &["beamAxe", "wireTool", "paintTool", "inspectionTool"];
const MAX_COMPLETED_TRANSACTIONS: usize = 4_096;

#[derive(Debug, Clone, Default)]
struct InventoryFilter {
    type_whitelist: BTreeSet<Arc<str>>,
    type_blacklist: BTreeSet<Arc<str>>,
    tag_whitelist: BTreeSet<Arc<str>>,
    tag_blacklist: BTreeSet<Arc<str>>,
    category_whitelist: BTreeSet<Arc<str>>,
    category_blacklist: BTreeSet<Arc<str>>,
}

impl InventoryFilter {
    fn compile(value: &JsonValue, context: &str) -> Result<Self> {
        let object = value.as_object().with_context(|| format!("{context} must be an object"))?;
        Ok(Self {
            type_whitelist: string_set(object.get("typeWhitelist"), &format!("{context}.typeWhitelist"))?,
            type_blacklist: string_set(object.get("typeBlacklist"), &format!("{context}.typeBlacklist"))?,
            tag_whitelist: string_set(object.get("tagWhitelist"), &format!("{context}.tagWhitelist"))?,
            tag_blacklist: string_set(object.get("tagBlacklist"), &format!("{context}.tagBlacklist"))?,
            category_whitelist: string_set(object.get("categoryWhitelist"), &format!("{context}.categoryWhitelist"))?,
            category_blacklist: string_set(object.get("categoryBlacklist"), &format!("{context}.categoryBlacklist"))?,
        })
    }

    fn allows(&self, item: &ItemStack) -> bool {
        let item_type = item.item_type().name();
        if !self.type_whitelist.is_empty() && !self.type_whitelist.contains(item_type) { return false; }
        if self.type_blacklist.contains(item_type) { return false; }
        if !self.tag_whitelist.is_empty()
            && !item.tags().iter().any(|tag| self.tag_whitelist.contains(tag.as_ref()))
        {
            return false;
        }
        if item.tags().iter().any(|tag| self.tag_blacklist.contains(tag.as_ref())) { return false; }
        let category = item.category();
        if !self.category_whitelist.is_empty() && !self.category_whitelist.contains(category) { return false; }
        if self.category_blacklist.contains(category) { return false; }
        true
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryBagDefinition {
    pub name: Arc<str>,
    pub size: usize,
}

impl InventoryBagDefinition {
    /// `/player.config:inventory.itemBags` in the order of Vanilla's
    /// `Map<String, ItemBagPtr>`: by name. That is the order on the wire and
    /// the order in which items look for room; `priority` has no effect there.
    pub fn compile(item_bags: &JsonValue) -> Result<Vec<Self>> {
        let object = item_bags.as_object().context("inventory.itemBags must be an object")?;
        let mut bags = Vec::with_capacity(object.len());
        for (name, value) in object {
            let size = value.get("size").with_context(|| format!("inventory bag '{name}' is missing size"))?;
            let size = usize::try_from(parse_u64(size, &format!("inventory.itemBags.{name}.size"))?)
                .context("inventory bag size does not fit usize")?;
            if size > 1_000_000 { bail!("inventory bag '{name}' exceeds the one-million-slot safety limit"); }
            bags.push(Self { name: Arc::from(name.as_str()), size });
        }
        if bags.is_empty() { bail!("/player.config:inventory defines no item bags"); }
        bags.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(bags)
    }
}

#[derive(Debug, Clone, Default)]
struct SpeciesDefaults {
    items: Arc<[ItemDescriptor]>,
    blueprint_tiers: Arc<BTreeMap<Arc<str>, Arc<[ItemDescriptor]>>>,
}

#[derive(Debug, Clone, Default)]
struct InventoryDefaults {
    items: Arc<[ItemDescriptor]>,
    blueprint_tiers: Arc<BTreeMap<Arc<str>, Arc<[ItemDescriptor]>>>,
    default_codexes: Arc<BTreeMap<Arc<str>, Arc<[Arc<str>]>>>,
    species: Arc<BTreeMap<Arc<str>, SpeciesDefaults>>,
}

#[derive(Debug, Clone)]
pub struct PlayerInventory {
    species: Arc<str>,
    bags: BTreeMap<Arc<str>, ItemBag>,
    bag_order: Arc<[Arc<str>]>,
    bag_filters: Arc<BTreeMap<Arc<str>, InventoryFilter>>,
    equipment: BTreeMap<Arc<str>, Option<ItemStack>>,
    essential: BTreeMap<Arc<str>, Option<ItemStack>>,
    swap_slot: Option<ItemStack>,
    trash_slot: Option<ItemStack>,
    currencies: BTreeMap<Arc<str>, u64>,
    currency_limits: Arc<BTreeMap<Arc<str>, u64>>,
    custom_bar_group: u64,
    custom_bar: JsonValue,
    selected_action_bar: JsonValue,
    known_blueprints: BTreeMap<String, ItemDescriptor>,
    new_blueprints: BTreeSet<String>,
    known_codexes: BTreeMap<Arc<str>, bool>,
    completed_transactions: BTreeSet<Arc<str>>,
    revision: u64,
    /// True after a stock Player NetElement state has been reconciled with
    /// this persistent ledger at least once. Old v0.31 stores migrate lazily.
    wire_synchronized: bool,
}

impl PlayerInventory {
    fn new(
        bags: &[InventoryBagDefinition],
        bag_filters: BTreeMap<Arc<str>, InventoryFilter>,
        currency_limits: BTreeMap<Arc<str>, u64>,
        custom_bar_groups: usize,
        custom_bar_indexes: usize,
    ) -> Self {
        let bag_order = bags.iter().map(|bag| Arc::clone(&bag.name)).collect::<Vec<_>>();
        let bags = bags.iter().map(|bag| (Arc::clone(&bag.name), ItemBag::new(bag.size))).collect();
        let equipment = EQUIPMENT_SLOTS.iter().map(|name| (Arc::<str>::from(*name), None)).collect();
        let essential = ESSENTIAL_SLOTS.iter().map(|name| (Arc::<str>::from(*name), None)).collect();
        let currencies = currency_limits.keys().map(|name| (Arc::clone(name), 0)).collect();
        let custom_bar = JsonValue::Array((0..custom_bar_groups).map(|_| {
            JsonValue::Array((0..custom_bar_indexes)
                .map(|_| JsonValue::Array(vec![JsonValue::Null, JsonValue::Null]))
                .collect())
        }).collect());
        Self {
            species: Arc::from(""),
            bags,
            bag_order: bag_order.into(),
            bag_filters: Arc::new(bag_filters),
            equipment,
            essential,
            swap_slot: None,
            trash_slot: None,
            currencies,
            currency_limits: Arc::new(currency_limits),
            custom_bar_group: 0,
            custom_bar,
            selected_action_bar: JsonValue::Null,
            known_blueprints: BTreeMap::new(),
            new_blueprints: BTreeSet::new(),
            known_codexes: BTreeMap::new(),
            completed_transactions: BTreeSet::new(),
            revision: 0,
            wire_synchronized: false,
        }
    }

    pub fn species(&self) -> &str { &self.species }
    pub fn revision(&self) -> u64 { self.revision }
    pub fn wire_synchronized(&self) -> bool { self.wire_synchronized }
    pub fn bag(&self, name: &str) -> Option<&ItemBag> { self.bags.get(name) }
    pub fn bag_mut(&mut self, name: &str) -> Option<&mut ItemBag> { self.bags.get_mut(name) }
    pub fn bag_order(&self) -> &[Arc<str>] { &self.bag_order }
    pub fn currencies(&self) -> &BTreeMap<Arc<str>, u64> { &self.currencies }
    pub fn currency(&self, name: &str) -> u64 { self.currencies.get(name).copied().unwrap_or(0) }
    pub fn known_blueprints(&self) -> impl Iterator<Item = &ItemDescriptor> { self.known_blueprints.values() }
    pub fn known_codexes(&self) -> &BTreeMap<Arc<str>, bool> { &self.known_codexes }
    pub fn transaction_completed(&self, transaction_id: &str) -> bool {
        self.completed_transactions.contains(transaction_id)
    }

    pub fn blueprint_known(&self, descriptor: &ItemDescriptor) -> bool {
        self.known_blueprints.contains_key(&descriptor_key(&descriptor.singular()))
    }

    pub fn codex_known(&self, codex_id: &str) -> bool { self.known_codexes.contains_key(codex_id) }

    pub fn all_descriptors(&self) -> Vec<ItemDescriptor> {
        let mut result = Vec::new();
        for bag_name in self.bag_order.iter() {
            if let Some(bag) = self.bags.get(bag_name.as_ref()) {
                result.extend(bag.iter().flatten().map(ItemStack::descriptor));
            }
        }
        result.extend(self.equipment.values().flatten().map(ItemStack::descriptor));
        result.extend(self.swap_slot.iter().map(ItemStack::descriptor));
        result.extend(self.trash_slot.iter().map(ItemStack::descriptor));
        result
    }

    pub fn available_items(&self) -> BTreeMap<String, Vec<(ItemDescriptor, u64)>> {
        let mut result = BTreeMap::<String, Vec<(ItemDescriptor, u64)>>::new();
        for descriptor in self.all_descriptors() {
            let count = descriptor.count();
            result.entry(descriptor.name().to_owned()).or_default().push((descriptor.singular(), count));
        }
        result
    }

    pub fn available_currencies(&self) -> BTreeMap<String, u64> {
        self.currencies.iter().map(|(name, value)| (name.to_string(), *value)).collect()
    }

    pub fn add_stack(&mut self, mut item: ItemStack) -> Result<Option<ItemStack>> {
        if item.is_empty() { return Ok(None); }
        if let Some((currency, total)) = item.currency_value()? {
            self.add_currency(currency, total)?;
            return Ok(None);
        }
        if let Some(slot) = automatic_equipment_slot(item.item_type()) {
            if self.equipment.get(slot).is_some_and(Option::is_none) {
                self.equipment.insert(Arc::from(slot), item.take(1));
                if item.is_empty() { return Ok(None); }
            }
        }
        for bag_name in self.bag_order.iter() {
            if !self.item_allowed_in_bag(&item, bag_name.as_ref()) { continue; }
            let Some(bag) = self.bags.get_mut(bag_name.as_ref()) else { continue; };
            item = match bag.stack_items(item) { Some(item) => item, None => return Ok(None) };
        }
        for bag_name in self.bag_order.iter() {
            if !self.item_allowed_in_bag(&item, bag_name.as_ref()) { continue; }
            let Some(bag) = self.bags.get_mut(bag_name.as_ref()) else { continue; };
            item = match bag.add_items(item) { Some(item) => item, None => return Ok(None) };
        }
        Ok(Some(item))
    }

    pub fn can_add_stack(&self, item: &ItemStack) -> bool {
        if item.is_empty() || item.is_currency() { return true; }
        let mut required = item.count();
        if let Some(slot) = automatic_equipment_slot(item.item_type()) {
            if self.equipment.get(slot).is_some_and(Option::is_none) {
                required = required.saturating_sub(1);
            }
        }
        if required == 0 { return true; }
        let capacity = self.bag_order.iter()
            .filter(|name| self.item_allowed_in_bag(item, name.as_ref()))
            .filter_map(|name| self.bags.get(name.as_ref()))
            .map(|bag| bag.items_can_fit(item))
            .fold(0u64, u64::saturating_add);
        capacity >= required
    }

    pub fn available(&self, descriptor: &ItemDescriptor, exact_match: bool) -> u64 {
        if descriptor.count() == 0 { return 0; }
        let singular = descriptor.singular();
        let mut raw = self.bag_order.iter().filter_map(|name| self.bags.get(name.as_ref()))
            .map(|bag| bag.available(&singular, exact_match))
            .fold(0u64, u64::saturating_add);
        for item in self.equipment.values().flatten().chain(self.swap_slot.iter()).chain(self.trash_slot.iter()) {
            if item.matches_descriptor(&singular, exact_match) { raw = raw.saturating_add(item.count()); }
        }
        raw / descriptor.count()
    }

    pub fn consume_descriptor(&mut self, descriptor: &ItemDescriptor, exact_match: bool) -> bool {
        if descriptor.count() == 0 { return true; }
        if self.available(descriptor, exact_match) == 0 { return false; }
        let singular = descriptor.singular();
        let mut remaining = descriptor.count();
        for bag_name in self.bag_order.iter() {
            let Some(bag) = self.bags.get_mut(bag_name.as_ref()) else { continue; };
            let count = bag.available(&singular, exact_match).min(remaining);
            if count == 0 { continue; }
            let consumed = bag.consume_descriptor(&descriptor.with_count(count), exact_match);
            debug_assert!(consumed);
            remaining -= count;
            if remaining == 0 { return true; }
        }
        for item in self.equipment.values_mut() {
            consume_optional(item, &singular, exact_match, &mut remaining);
            if remaining == 0 { return true; }
        }
        consume_optional(&mut self.swap_slot, &singular, exact_match, &mut remaining);
        if remaining == 0 { return true; }
        consume_optional(&mut self.trash_slot, &singular, exact_match, &mut remaining);
        remaining == 0
    }

    pub fn add_currency(&mut self, name: &str, amount: u64) -> Result<u64> {
        let value = self.currencies.get_mut(name).with_context(|| format!("unknown currency '{name}'"))?;
        let maximum = self.currency_limits.get(name).copied().unwrap_or(u64::MAX);
        *value = value.saturating_add(amount).min(maximum);
        Ok(*value)
    }

    pub fn consume_currency(&mut self, name: &str, amount: u64) -> bool {
        let Some(value) = self.currencies.get_mut(name) else { return false; };
        if *value < amount { return false; }
        *value -= amount;
        true
    }

    pub fn learn_blueprint(&mut self, descriptor: &ItemDescriptor) -> bool {
        let descriptor = descriptor.singular();
        let key = descriptor_key(&descriptor);
        if self.known_blueprints.contains_key(&key) { return false; }
        self.known_blueprints.insert(key.clone(), descriptor);
        self.new_blueprints.insert(key);
        true
    }

    pub fn mark_blueprint_read(&mut self, descriptor: &ItemDescriptor) -> bool {
        self.new_blueprints.remove(&descriptor_key(&descriptor.singular()))
    }

    pub fn learn_codex(&mut self, codex_id: &str, mark_read: bool) -> bool {
        if self.known_codexes.contains_key(codex_id) { return false; }
        self.known_codexes.insert(Arc::from(codex_id), mark_read);
        true
    }

    pub fn mark_codex_read(&mut self, codex_id: &str, read: bool) -> bool {
        let Some(current) = self.known_codexes.get_mut(codex_id) else { return false; };
        if *current == read { return false; }
        *current = read;
        true
    }

    pub(crate) fn set_species(&mut self, species: &str) { self.species = Arc::from(species.to_ascii_lowercase()); }
    pub(crate) fn mark_transaction_completed(&mut self, transaction_id: &str) -> Result<()> {
        let transaction_id = transaction_id.trim();
        if transaction_id.is_empty() { bail!("inventory transaction id cannot be empty"); }
        if transaction_id.len() > 512 { bail!("inventory transaction id exceeds 512 bytes"); }
        self.completed_transactions.insert(Arc::from(transaction_id));
        while self.completed_transactions.len() > MAX_COMPLETED_TRANSACTIONS {
            let Some(pruned_key) = self.completed_transactions.iter().next().cloned() else { break; };
            self.completed_transactions.remove(&pruned_key);
        }
        Ok(())
    }
    pub(crate) fn bump_revision(&mut self) { self.revision = self.revision.wrapping_add(1); }

    pub fn to_json(&self) -> JsonValue {
        let item_bags = self.bags.iter().map(|(name, bag)| (name.to_string(), bag.to_json())).collect::<JsonMap<_, _>>();
        let mut object = JsonMap::new();
        object.insert("species".to_owned(), JsonValue::String(self.species.to_string()));
        for (slot, item) in &self.equipment { object.insert(slot.to_string(), optional_item_json(item)); }
        for (slot, item) in &self.essential { object.insert(slot.to_string(), optional_item_json(item)); }
        object.insert("itemBags".to_owned(), JsonValue::Object(item_bags));
        object.insert("swapSlot".to_owned(), optional_item_json(&self.swap_slot));
        object.insert("trashSlot".to_owned(), optional_item_json(&self.trash_slot));
        object.insert("currencies".to_owned(), serde_json::to_value(&self.currencies).expect("currencies serialize"));
        object.insert("customBarGroup".to_owned(), JsonValue::Number(self.custom_bar_group.into()));
        object.insert("customBar".to_owned(), self.custom_bar.clone());
        object.insert("selectedActionBar".to_owned(), self.selected_action_bar.clone());
        object.insert("knownBlueprints".to_owned(), JsonValue::Array(self.known_blueprints.values().map(ItemDescriptor::to_json).collect()));
        object.insert("newBlueprints".to_owned(), JsonValue::Array(self.new_blueprints.iter().filter_map(|key| self.known_blueprints.get(key)).map(ItemDescriptor::to_json).collect()));
        object.insert("knownCodexes".to_owned(), JsonValue::Object(self.known_codexes.iter().map(|(id, read)| (id.to_string(), JsonValue::Bool(*read))).collect()));
        object.insert("completedTransactions".to_owned(), JsonValue::Array(self.completed_transactions.iter().map(|id| JsonValue::String(id.to_string())).collect()));
        object.insert("revision".to_owned(), JsonValue::Number(self.revision.into()));
        object.insert("wireSynchronized".to_owned(), JsonValue::Bool(self.wire_synchronized));
        JsonValue::Object(object)
    }

    pub fn from_json(value: &JsonValue, template: &Self, database: &ItemDatabase) -> Result<Self> {
        let object = value.as_object().context("PlayerInventory store must be an object")?;
        let mut inventory = template.clone();
        if let Some(species) = object.get("species").and_then(JsonValue::as_str) { inventory.set_species(species); }
        if let Some(item_bags) = object.get("itemBags") {
            let item_bags = item_bags.as_object().context("PlayerInventory.itemBags must be an object")?;
            for (name, bag) in item_bags {
                if inventory.bags.contains_key(name.as_str()) {
                    inventory.bags.insert(Arc::from(name.as_str()), ItemBag::from_json(bag, database)
                        .with_context(|| format!("load PlayerInventory bag '{name}'"))?);
                }
            }
        }
        for slot in inventory.equipment.keys().cloned().collect::<Vec<_>>() {
            if let Some(value) = object.get(slot.as_ref()) { inventory.equipment.insert(slot, load_optional_item(value, database)?); }
        }
        for slot in inventory.essential.keys().cloned().collect::<Vec<_>>() {
            if let Some(value) = object.get(slot.as_ref()) { inventory.essential.insert(slot, load_optional_item(value, database)?); }
        }
        if let Some(value) = object.get("swapSlot") { inventory.swap_slot = load_optional_item(value, database)?; }
        if let Some(value) = object.get("trashSlot") { inventory.trash_slot = load_optional_item(value, database)?; }
        if let Some(currencies) = object.get("currencies") {
            let currencies = currencies.as_object().context("PlayerInventory.currencies must be an object")?;
            for (name, value) in currencies {
                if let Some(target) = inventory.currencies.get_mut(name.as_str()) {
                    let maximum = inventory.currency_limits.get(name.as_str()).copied().unwrap_or(u64::MAX);
                    *target = parse_u64(value, &format!("PlayerInventory.currencies.{name}"))?.min(maximum);
                }
            }
        }
        inventory.custom_bar_group = object.get("customBarGroup").map(|value| parse_u64(value, "PlayerInventory.customBarGroup")).transpose()?.unwrap_or(0);
        if let Some(value) = object.get("customBar") { inventory.custom_bar = value.clone(); }
        if let Some(value) = object.get("selectedActionBar") { inventory.selected_action_bar = value.clone(); }
        inventory.known_blueprints = parse_blueprints(object.get("knownBlueprints"))?;
        inventory.new_blueprints = parse_blueprint_keys(object.get("newBlueprints"))?;
        // v0.29 development stores used string blueprint names. Preserve them
        // as empty-parameter descriptors during the one-way schema migration.
        if inventory.known_blueprints.is_empty() {
            for name in migration_string_set(object.get("knownBlueprints"), "PlayerInventory.knownBlueprints")? {
                let descriptor = ItemDescriptor::new(name.as_ref(), 1, JsonValue::Object(JsonMap::new()))?;
                inventory.known_blueprints.insert(descriptor_key(&descriptor), descriptor);
            }
        }
        inventory.known_codexes = parse_codexes(object.get("knownCodexes"))?;
        inventory.completed_transactions = parse_completed_transactions(object.get("completedTransactions"))?;
        inventory.revision = object.get("revision").map(|value| parse_u64(value, "PlayerInventory.revision")).transpose()?.unwrap_or(0);
        inventory.wire_synchronized = object.get("wireSynchronized").and_then(JsonValue::as_bool).unwrap_or(false);
        Ok(inventory)
    }

    fn item_allowed_in_bag(&self, item: &ItemStack, bag_name: &str) -> bool {
        self.bag_filters.get(bag_name).map_or(true, |filter| filter.allows(item))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerInventorySnapshot {
    pub player_uuid: String,
    pub species: String,
    pub revision: u64,
    pub bags: BTreeMap<String, JsonValue>,
    pub currencies: BTreeMap<String, u64>,
    pub known_blueprints: Vec<ItemDescriptor>,
    pub new_blueprints: Vec<ItemDescriptor>,
    pub known_codexes: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerInventoryReconcileReport {
    pub revision: u64,
    pub bootstrapped: bool,
    pub ledger_changed: bool,
    pub wire_changed: bool,
    /// Stock GiveItem descriptors required to bring a reconnecting local
    /// Player up to the already-committed authoritative ledger.
    pub client_grants: Vec<ItemDescriptor>,
    pub primary_held_slot: Option<PlayerInventorySlot>,
    pub secondary_held_slot: Option<PlayerInventorySlot>,
    pub primary_held_item: Option<ItemDescriptor>,
    pub secondary_held_item: Option<ItemDescriptor>,
}

#[derive(Clone)]
pub struct PlayerInventoryService {
    writeback: Arc<std::sync::OnceLock<Arc<crate::world::writeback::WriteBackStore>>>,
    database: Arc<ItemDatabase>,
    template: Arc<PlayerInventory>,
    wire_layout: Arc<PlayerInventoryWireLayout>,
    defaults: Arc<InventoryDefaults>,
    directory: Arc<PathBuf>,
    locations: Arc<super::player_directory::PlayerDirectories>,
    loaded: Arc<Mutex<BTreeMap<String, PlayerInventory>>>,
}

impl PlayerInventoryService {
    pub fn live_inventories(&self) -> &super::LivePlayerInventories { self.database.live_player_inventories() }

    pub fn set_writeback(&self, storage: Arc<crate::world::writeback::WriteBackStore>) -> Result<()> {
        self.writeback.set(storage).map_err(|_| anyhow::anyhow!("storage already configured"))
    }

    pub fn compile(assets: &AssetDatabase, database: Arc<ItemDatabase>, directory: impl Into<PathBuf>) -> Result<Self> {
        let player_config = assets.read_json("/player.config").context("resolve /player.config")?;
        let config = player_config.get("inventory").context("/player.config.inventory is required")?;
        let bags = InventoryBagDefinition::compile(config.get("itemBags").context("/player.config:inventory.itemBags is required")?)?;
        let custom_bar_groups = usize::try_from(config.get("customBarGroups").map(|value| parse_u64(value, "inventory.customBarGroups")).transpose()?.unwrap_or(0))?;
        let custom_bar_indexes = usize::try_from(config.get("customBarIndexes").map(|value| parse_u64(value, "inventory.customBarIndexes")).transpose()?.unwrap_or(0))?;
        if custom_bar_groups.saturating_mul(custom_bar_indexes) > 65_536 {
            bail!("Player custom bar exceeds the 65,536-link safety limit");
        }

        let filters_value = assets.read_json("/player.config:inventoryFilters").context("resolve /player.config:inventoryFilters")?;
        let filters_object = filters_value.as_object().context("/player.config:inventoryFilters must be an object")?;
        let mut filters = BTreeMap::new();
        for (name, value) in filters_object {
            filters.insert(Arc::from(name.as_str()), InventoryFilter::compile(value, &format!("inventoryFilters.{name}"))?);
        }

        let currencies = assets.read_json("/currencies.config").context("resolve /currencies.config")?;
        let currencies = currencies.as_object().context("/currencies.config must be an object")?;
        let mut currency_limits = BTreeMap::new();
        for (name, value) in currencies {
            let object = value.as_object().with_context(|| format!("currency '{name}' must be an object"))?;
            let maximum = object.get("playerMax").map(|value| parse_u64(value, &format!("currencies.{name}.playerMax"))).transpose()?.unwrap_or(u64::MAX);
            currency_limits.insert(Arc::from(name.as_str()), maximum);
        }

        let defaults = compile_defaults(assets, player_config.as_ref())?;
        let wire_layout = Arc::new(PlayerInventoryWireLayout::new(&bags, custom_bar_groups, custom_bar_indexes)?);
        let template = Arc::new(PlayerInventory::new(&bags, filters, currency_limits, custom_bar_groups, custom_bar_indexes));
        let directory = Arc::new(directory.into());
        fs::create_dir_all(directory.as_ref()).with_context(|| format!("create player inventory directory {}", directory.display()))?;
        Ok(Self { writeback: Arc::new(std::sync::OnceLock::new()), database, template, wire_layout, defaults: Arc::new(defaults), locations:Arc::new(super::player_directory::PlayerDirectories::new(directory.as_ref().clone())), directory, loaded: Arc::new(Mutex::new(BTreeMap::new())) })
    }

    pub fn load_or_create(&self, player_uuid: &str) -> Result<PlayerInventorySnapshot> {
        self.load_or_create_for_species(player_uuid, "")
    }

    pub fn load_or_create_for_species(&self, player_uuid: &str, species: &str) -> Result<PlayerInventorySnapshot> {
        let key = normalize_uuid(player_uuid)?;
        if let Some(snapshot) = self.loaded.lock().map_err(|_| anyhow::anyhow!("Player inventory registry poisoned"))?
            .get(&key).map(|inventory| snapshot(&key, inventory))
        {
            return snapshot;
        }
        let path = self.path_for(&key)?;
        let created = !path.exists() && !self.writeback.get().is_some_and(|store| store.contains(&path));
        let mut inventory = if created {
            self.template.as_ref().clone()
        } else {
            let bytes: Arc<[u8]> = if let Some(storage) = self.writeback.get() { storage.read(&path)? } else { fs::read(&path).with_context(|| format!("read Player inventory {}", path.display()))?.into() };
            let value: JsonValue = serde_json::from_slice(&bytes).with_context(|| format!("parse Player inventory {}", path.display()))?;
            PlayerInventory::from_json(&value, self.template.as_ref(), self.database.as_ref())?
        };
        let effective_species = if species.trim().is_empty() { inventory.species().to_owned() } else { species.trim().to_ascii_lowercase() };
        inventory.set_species(&effective_species);
        let changed = self.apply_defaults(&mut inventory, &effective_species, created)?;
        if created || changed { self.persist(&key, &inventory)?; }
        let result = snapshot(&key, &inventory)?;
        self.loaded.lock().map_err(|_| anyhow::anyhow!("Player inventory registry poisoned"))?.entry(key).or_insert(inventory);
        Ok(result)
    }

    pub fn snapshot(&self, player_uuid: &str) -> Result<PlayerInventorySnapshot> {
        let key = normalize_uuid(player_uuid)?;
        self.load_or_create(&key)?;
        let loaded = self.loaded.lock().map_err(|_| anyhow::anyhow!("Player inventory registry poisoned"))?;
        snapshot(&key, loaded.get(&key).expect("inventory loaded above"))
    }

    pub fn with_inventory<T>(&self, player_uuid: &str, operation: impl FnOnce(&PlayerInventory) -> Result<T>) -> Result<T> {
        let key = normalize_uuid(player_uuid)?;
        self.load_or_create(&key)?;
        let loaded = self.loaded.lock().map_err(|_| anyhow::anyhow!("Player inventory registry poisoned"))?;
        operation(loaded.get(&key).expect("inventory loaded above"))
    }

    pub fn with_transaction<T>(&self, player_uuid: &str, operation: impl FnOnce(&mut PlayerInventory) -> Result<T>) -> Result<T> {
        let key = normalize_uuid(player_uuid)?;
        self.load_or_create(&key)?;
        let mut loaded = self.loaded.lock().map_err(|_| anyhow::anyhow!("Player inventory registry poisoned"))?;
        let current = loaded.get(&key).expect("inventory loaded above");
        let mut staged = current.clone();
        let result = operation(&mut staged)?;
        staged.bump_revision();
        self.persist(&key, &staged)?;
        loaded.insert(key, staged);
        Ok(result)
    }

    /// Persist retained ActiveItem script storage into the exact authoritative
    /// slot, but only while that slot still contains the descriptor that
    /// created the runtime.  This prevents a late `uninit` from overwriting a
    /// newly selected or moved item.
    pub fn retain_active_item_storage(
        &self,
        player_uuid: &str,
        slot: &PlayerInventorySlot,
        expected: &ItemDescriptor,
        storage: JsonValue,
    ) -> Result<Option<ItemDescriptor>> {
        if !storage.is_object() {
            bail!("retained ActiveItem script storage must be an object");
        }
        let key = normalize_uuid(player_uuid)?;
        self.load_or_create(&key)?;
        let mut loaded = self.loaded.lock().map_err(|_| anyhow::anyhow!("Player inventory registry poisoned"))?;
        let current = loaded.get(&key).expect("inventory loaded above");
        let mut staged = current.clone();
        let slot_ref = inventory_descriptor_mut(&mut staged, slot)?;
        let Some(current_item) = slot_ref.as_ref() else { return Ok(None); };
        let current_descriptor = current_item.descriptor();
        if !descriptors_equal_except_script_storage(&current_descriptor, expected) {
            return Ok(None);
        }
        let mut parameters = current_descriptor.parameters().as_ref().clone();
        parameters.as_object_mut().expect("ItemDescriptor parameters are validated objects")
            .insert("scriptStorage".to_owned(), storage);
        let replacement = ItemDescriptor::new(
            current_descriptor.name(),
            current_descriptor.count(),
            parameters,
        )?;
        if replacement == current_descriptor { return Ok(Some(replacement)); }
        *slot_ref = Some(self.database.create(&replacement)?);
        staged.bump_revision();
        self.persist(&key, &staged)?;
        loaded.insert(key, staged);
        Ok(Some(replacement))
    }

    /// Execute a persistent inventory mutation at most once. The receipt is
    /// committed in the same atomic Player inventory file as the mutation, so
    /// World-side services can safely replay an interrupted transfer after a
    /// process crash without duplicating items.
    pub fn with_idempotent_transaction<T>(
        &self,
        player_uuid: &str,
        transaction_id: &str,
        operation: impl FnOnce(&mut PlayerInventory) -> Result<T>,
    ) -> Result<Option<T>> {
        let key = normalize_uuid(player_uuid)?;
        self.load_or_create(&key)?;
        let mut loaded = self.loaded.lock().map_err(|_| anyhow::anyhow!("Player inventory registry poisoned"))?;
        let current = loaded.get(&key).expect("inventory loaded above");
        if current.transaction_completed(transaction_id) { return Ok(None); }
        let mut staged = current.clone();
        let result = operation(&mut staged)?;
        staged.mark_transaction_completed(transaction_id)?;
        staged.bump_revision();
        self.persist(&key, &staged)?;
        loaded.insert(key, staged);
        Ok(Some(result))
    }

    pub fn give(&self, player_uuid: &str, descriptor: &ItemDescriptor) -> Result<Option<ItemDescriptor>> {
        let stacks = self.database.create_stacks(descriptor)?;
        self.with_transaction(player_uuid, |inventory| {
            let mut overflow = 0u64;
            for stack in stacks {
                if let Some(item) = inventory.add_stack(stack)? {
                    overflow = overflow.checked_add(item.count()).context("Player inventory overflow count overflow")?;
                }
            }
            Ok((overflow > 0).then(|| descriptor.with_count(overflow)))
        })
    }

    pub fn consume(&self, player_uuid: &str, descriptor: &ItemDescriptor, exact_match: bool) -> Result<bool> {
        self.with_transaction(player_uuid, |inventory| Ok(inventory.consume_descriptor(descriptor, exact_match)))
    }

    pub fn unlock_blueprint_tier(&self, player_uuid: &str, tier: &str) -> Result<usize> {
        self.with_transaction(player_uuid, |inventory| self.apply_blueprint_tier(inventory, tier))
    }

    pub(crate) fn apply_blueprint_tier(&self, inventory: &mut PlayerInventory, tier: &str) -> Result<usize> {
        let tier = tier.trim();
        if tier.is_empty() { bail!("blueprint tier cannot be empty"); }
        let global = self.defaults.blueprint_tiers.get(tier)
            .cloned().unwrap_or_else(|| Arc::<[ItemDescriptor]>::from([]));
        let species = inventory.species().to_ascii_lowercase();
        let species_values = self.defaults.species.get(species.as_str())
            .and_then(|value| value.blueprint_tiers.get(tier))
            .cloned().unwrap_or_else(|| Arc::<[ItemDescriptor]>::from([]));
        let mut learned = 0usize;
        for descriptor in global.iter().chain(species_values.iter()) {
            learned += usize::from(inventory.learn_blueprint(descriptor));
        }
        Ok(learned)
    }

    pub fn flush(&self, player_uuid: &str) -> Result<()> {
        let key = normalize_uuid(player_uuid)?;
        let loaded = self.loaded.lock().map_err(|_| anyhow::anyhow!("Player inventory registry poisoned"))?;
        if let Some(inventory) = loaded.get(&key) { self.persist(&key, inventory)?; }
        Ok(())
    }

    pub fn flush_all(&self) -> Result<usize> {
        let loaded = self.loaded.lock().map_err(|_| anyhow::anyhow!("Player inventory registry poisoned"))?;
        for (key, inventory) in loaded.iter() { self.persist(key, inventory)?; }
        Ok(loaded.len())
    }

    pub fn unload(&self, player_uuid: &str) -> Result<()> {
        let key = normalize_uuid(player_uuid)?;
        let inventory = self.loaded.lock().map_err(|_| anyhow::anyhow!("Player inventory registry poisoned"))?.remove(&key);
        if let Some(inventory) = inventory { self.persist(&key, &inventory)?; }
        self.locations.unload(&key);
        Ok(())
    }

    pub fn loaded_count(&self) -> usize { self.loaded.lock().map(|values| values.len()).unwrap_or(0) }
    pub fn database(&self) -> &Arc<ItemDatabase> { &self.database }
    pub fn wire_layout(&self) -> &Arc<PlayerInventoryWireLayout> { &self.wire_layout }

    /// Mirror the complete stock Player inventory NetElement state received
    /// during `EntityCreate`. Vanilla owns this state on the client side; Flux
    /// validates every descriptor and slot shape, then persists the result.
    pub(crate) fn validate_wire_initial(&self, wire: &PlayerInventoryWireState) -> Result<()> {
        let mut staged=self.template.as_ref().clone();
        replace_inventory_from_wire(&mut staged,wire,self.database.as_ref())?;Ok(())
    }
    pub fn reconcile_wire_initial(
        &self,
        player_uuid: &str,
        species: &str,
        wire: &PlayerInventoryWireState,
        _administrator: bool,
    ) -> Result<PlayerInventoryReconcileReport> {
        let key = normalize_uuid(player_uuid)?;
        self.load_or_create_for_species(&key, species)?;
        let mut loaded = self.loaded.lock().map_err(|_| anyhow::anyhow!("Player inventory registry poisoned"))?;
        let current = loaded.get(&key).expect("inventory loaded above");
        let bootstrapped = !current.wire_synchronized;
        let mut staged = current.clone();
        let ledger_changed = replace_inventory_from_wire(&mut staged, wire, self.database.as_ref())?;
        let wire_changed = !current.wire_synchronized || ledger_changed;
        if wire_changed {
            staged.bump_revision();
            self.persist(&key, &staged)?;
            loaded.insert(key, staged.clone());
        }
        held_report(
            &staged, wire, self.database.as_ref(), bootstrapped, ledger_changed, wire_changed, Vec::new(),
        )
    }

    /// Mirror a sparse stock Player inventory update after the NetElement
    /// decoder has reconstructed its complete semantic state. In Vanilla,
    /// crafting and item use are ordinary client-owned Player transitions; the
    /// server validates and accepts the resulting state rather than attempting
    /// to infer a second server-side transaction from aggregate item counts.
    pub fn reconcile_wire_update(
        &self,
        player_uuid: &str,
        _previous: &PlayerInventoryWireState,
        wire: &PlayerInventoryWireState,
        _administrator: bool,
    ) -> Result<PlayerInventoryReconcileReport> {
        let key = normalize_uuid(player_uuid)?;
        self.load_or_create(&key)?;
        let mut loaded = self.loaded.lock().map_err(|_| anyhow::anyhow!("Player inventory registry poisoned"))?;
        let current = loaded.get(&key).expect("inventory loaded above");
        if !current.wire_synchronized {
            bail!("Player inventory delta arrived before initial wire reconciliation");
        }
        let mut staged = current.clone();
        let ledger_changed = replace_inventory_from_wire(&mut staged, wire, self.database.as_ref())?;
        if ledger_changed {
            staged.bump_revision();
            self.persist(&key, &staged)?;
            loaded.insert(key, staged.clone());
        }
        held_report(
            &staged, wire, self.database.as_ref(), false, ledger_changed, ledger_changed, Vec::new(),
        )
    }

    fn apply_defaults(&self, inventory: &mut PlayerInventory, species: &str, include_items: bool) -> Result<bool> {
        let mut changed = false;
        if include_items {
            for descriptor in self.defaults.items.iter() {
                for item in self.database.create_stacks(descriptor)? {
                    if let Some(overflow) = inventory.add_stack(item)? {
                        tracing::warn!(item = overflow.name(), count = overflow.count(), "default Player item did not fit authoritative inventory");
                    }
                }
            }
            if let Some(defaults) = self.defaults.species.get(species) {
                for descriptor in defaults.items.iter() {
                    for item in self.database.create_stacks(descriptor)? {
                        if let Some(overflow) = inventory.add_stack(item)? {
                            tracing::warn!(item = overflow.name(), count = overflow.count(), species, "species default item did not fit authoritative inventory");
                        }
                    }
                }
            }
            changed = true;
        }
        if let Some(descriptors) = self.defaults.blueprint_tiers.get("tier1") {
            for descriptor in descriptors.iter() {
                changed |= inventory.learn_blueprint(descriptor);
            }
        }
        if let Some(defaults) = self.defaults.species.get(species) {
            if let Some(descriptors) = defaults.blueprint_tiers.get("tier1") {
                for descriptor in descriptors.iter() {
                    changed |= inventory.learn_blueprint(descriptor);
                }
            }
        }
        if let Some(codexes) = self.defaults.default_codexes.get(species) {
            for codex in codexes.iter() {
                changed |= inventory.learn_codex(codex, true);
            }
        }
        Ok(changed)
    }

    fn persist(&self, key: &str, inventory: &PlayerInventory) -> Result<()> {
        if let Some(storage) = self.writeback.get() { return storage.write_with_priority(&self.path_for(key)?, serde_json::to_vec(&inventory.to_json())?, 0); }
        atomic_json_write(&self.path_for(key)?, &inventory.to_json())
    }

    pub(crate) fn combat_path(&self, uuid: &str) -> Result<PathBuf> {
        let key = normalize_uuid(uuid)?;
        let inventory = self.path_for(&key)?;
        Ok(if inventory.file_name().is_some_and(|n| n == "inventory.json") {
            inventory.with_file_name("combat.json")
        } else { inventory.with_file_name(format!("{key}.combat.json")) })
    }
    fn path_for(&self,key:&str)->Result<PathBuf> {self.locations.inventory_path(key)}
    pub fn bind_player_name(&self,player_uuid:&str,nickname:&str)->Result<()> {
        let key=normalize_uuid(player_uuid)?;
        self.flush(&key)?;
        let old=self.path_for(&key)?;
        let bytes=if let Some(storage)=self.writeback.get() {
            if old.exists()||storage.contains(&old){Some(storage.read(&old)?)}else{None}
        } else {match fs::read(&old){Ok(b)=>Some(Arc::<[u8]>::from(b)),Err(e) if e.kind()==std::io::ErrorKind::NotFound=>None,Err(e)=>return Err(e.into())}};
        let legacy=bytes.map(|b|serde_json::from_slice::<JsonValue>(&b)).transpose()?;
        self.locations.bind(&key,nickname,legacy.as_ref())?; Ok(())
    }
}


fn descriptors_equal_except_script_storage(left: &ItemDescriptor, right: &ItemDescriptor) -> bool {
    if left.name() != right.name() || left.count() != right.count() { return false; }
    let mut left_parameters = left.parameters().as_ref().clone();
    let mut right_parameters = right.parameters().as_ref().clone();
    if let Some(object) = left_parameters.as_object_mut() { object.remove("scriptStorage"); }
    if let Some(object) = right_parameters.as_object_mut() { object.remove("scriptStorage"); }
    left_parameters == right_parameters
}

fn inventory_descriptor<'a>(
    inventory: &'a PlayerInventory,
    slot: &PlayerInventorySlot,
) -> Result<Option<&'a ItemStack>> {
    match slot {
        PlayerInventorySlot::Equipment { index } => {
            let name = EQUIPMENT_SLOTS.get(usize::from(*index))
                .with_context(|| format!("equipment slot index {index} is out of bounds"))?;
            Ok(inventory.equipment.get(*name)
                .with_context(|| format!("authoritative equipment slot '{name}' is absent"))?
                .as_ref())
        }
        PlayerInventorySlot::Bag { name, index } => {
            let bag = inventory.bags.get(name.as_ref())
                .with_context(|| format!("unknown Player inventory bag '{name}'"))?;
            bag.at(usize::from(*index))
                .with_context(|| format!("bag '{name}' slot index {index} is out of bounds"))
        }
        PlayerInventorySlot::Swap => Ok(inventory.swap_slot.as_ref()),
        PlayerInventorySlot::Trash => Ok(inventory.trash_slot.as_ref()),
    }
}

fn inventory_descriptor_mut<'a>(
    inventory: &'a mut PlayerInventory,
    slot: &PlayerInventorySlot,
) -> Result<&'a mut Option<ItemStack>> {
    match slot {
        PlayerInventorySlot::Equipment { index } => {
            let name = EQUIPMENT_SLOTS.get(usize::from(*index))
                .with_context(|| format!("equipment slot index {index} is out of bounds"))?;
            inventory.equipment.get_mut(*name)
                .with_context(|| format!("authoritative equipment slot '{name}' is absent"))
        }
        PlayerInventorySlot::Bag { name, index } => {
            let bag = inventory.bags.get_mut(name.as_ref())
                .with_context(|| format!("unknown Player inventory bag '{name}'"))?;
            bag.iter_mut().nth(usize::from(*index))
                .with_context(|| format!("bag '{name}' slot index {index} is out of bounds"))
        }
        PlayerInventorySlot::Swap => Ok(&mut inventory.swap_slot),
        PlayerInventorySlot::Trash => Ok(&mut inventory.trash_slot),
    }
}

fn held_report(
    inventory: &PlayerInventory,
    wire: &PlayerInventoryWireState,
    database: &ItemDatabase,
    bootstrapped: bool,
    ledger_changed: bool,
    wire_changed: bool,
    client_grants: Vec<ItemDescriptor>,
) -> Result<PlayerInventoryReconcileReport> {
    let primary_slot = wire.primary_held_slot();
    let secondary_slot = wire.secondary_held_slot();
    // Action-bar links identify slots in the validated semantic mirror.
    // Essential tools are not represented by a PlayerInventorySlot, so their
    // descriptors remain sourced directly from the decoded wire state.
    let primary = match primary_slot.as_ref() {
        Some(slot) => inventory_descriptor(inventory, slot)?.map(ItemStack::descriptor),
        None => wire.primary_held_descriptor().cloned(),
    };
    let mut secondary = match secondary_slot.as_ref() {
        Some(slot) => inventory_descriptor(inventory, slot)?.map(ItemStack::descriptor),
        None => wire.secondary_held_descriptor().cloned(),
    };
    if let Some(primary) = primary.as_ref().filter(|descriptor| !descriptor.is_empty()) {
        if database.contains(primary.name()) && database.create(primary)?.two_handed()? {
            secondary = None;
        }
    }
    Ok(PlayerInventoryReconcileReport {
        revision: inventory.revision,
        bootstrapped,
        ledger_changed,
        wire_changed,
        client_grants,
        primary_held_slot: primary_slot,
        secondary_held_slot: secondary_slot,
        primary_held_item: primary.filter(|descriptor| !descriptor.is_empty()),
        secondary_held_item: secondary.filter(|descriptor| !descriptor.is_empty()),
    })
}

fn replace_inventory_from_wire(
    inventory: &mut PlayerInventory,
    wire: &PlayerInventoryWireState,
    database: &ItemDatabase,
) -> Result<bool> {
    let before = inventory.to_json();
    validate_wire_items(wire, database)?;

    for (index, slot_name) in EQUIPMENT_SLOT_NAMES.iter().enumerate() {
        let descriptor = wire.equipment.get(index)
            .with_context(|| format!("wire Player inventory omitted equipment slot {slot_name}"))?;
        let item = create_wire_item(database, descriptor, &format!("equipment slot {slot_name}"))?;
        // PlayerInventory::load keeps any item here (such as the placeholder
        // of a missing mod); one that is not armor is simply not worn.
        inventory.equipment.insert(Arc::from(*slot_name), item);
    }

    let bag_order = inventory.bag_order.clone();
    for bag_name in bag_order.iter() {
        let descriptors = wire.bags.get(bag_name.as_ref())
            .with_context(|| format!("wire Player inventory omitted bag '{bag_name}'"))?;
        let bag = inventory.bags.get_mut(bag_name.as_ref()).expect("compiled bag exists");
        if descriptors.len() != bag.size() {
            bail!(
                "wire Player inventory bag '{bag_name}' has {} slots, expected {}",
                descriptors.len(),
                bag.size()
            );
        }
        for (index, descriptor) in descriptors.iter().enumerate() {
            let item = create_wire_item(database, descriptor, &format!("bag {bag_name}[{index}]"))?;
            bag.set_item(index, item)?;
        }
    }

    inventory.swap_slot = create_wire_item(database, &wire.swap, "swap slot")?;
    inventory.trash_slot = create_wire_item(database, &wire.trash, "trash slot")?;
    for (index, slot_name) in ESSENTIAL_SLOT_NAMES.iter().enumerate() {
        let descriptor = wire.essential.get(index)
            .with_context(|| format!("wire Player inventory omitted essential slot {slot_name}"))?;
        inventory.essential.insert(
            Arc::from(*slot_name),
            create_wire_item(database, descriptor, &format!("essential slot {slot_name}"))?,
        );
    }

    // A currency of a missing mod stays with the client; nothing here uses it.
    for (name, value) in inventory.currencies.iter_mut() {
        let incoming = wire.currencies.get(name.as_ref()).copied().unwrap_or(0);
        let maximum = inventory.currency_limits.get(name.as_ref()).copied().unwrap_or(u64::MAX);
        if incoming > maximum {
            bail!("wire Player currency '{name}' exceeds configured playerMax {maximum}");
        }
        *value = incoming;
    }

    inventory.custom_bar_group = wire.custom_bar_group;
    inventory.custom_bar = custom_bar_to_json(wire, database)?;
    inventory.selected_action_bar = selected_action_bar_to_json(wire.selected_action_bar)?;
    inventory.wire_synchronized = true;
    Ok(inventory.to_json() != before)
}

fn validate_wire_items(
    wire: &PlayerInventoryWireState,
    database: &ItemDatabase,
) -> Result<()> {
    for (index, descriptor) in wire.equipment.iter().enumerate() {
        let _ = create_wire_item(database, descriptor, &format!("equipment[{index}]"))?;
    }
    for (name, descriptors) in &wire.bags {
        for (index, descriptor) in descriptors.iter().enumerate() {
            let _ = create_wire_item(database, descriptor, &format!("bag {name}[{index}]"))?;
        }
    }
    let _ = create_wire_item(database, &wire.swap, "swap slot")?;
    let _ = create_wire_item(database, &wire.trash, "trash slot")?;
    for (index, descriptor) in wire.essential.iter().enumerate() {
        let _ = create_wire_item(database, descriptor, &format!("essential[{index}]"))?;
    }
    Ok(())
}

fn create_wire_item(
    database: &ItemDatabase,
    descriptor: &ItemDescriptor,
    context: &str,
) -> Result<Option<ItemStack>> {
    if descriptor.is_empty() {
        return Ok(None);
    }
    if descriptor.count() == 0 || descriptor.name().is_empty() {
        bail!("{context} contains a malformed empty item descriptor");
    }
    if !database.contains(descriptor.name()) {
        bail!("{context} references unknown item '{}'", descriptor.name());
    }
    let item = database.create(descriptor).with_context(|| format!("instantiate {context}"))?;
    if item.count() != descriptor.count() {
        bail!(
            "{context} count {} exceeds item '{}' maxStack {}",
            descriptor.count(),
            descriptor.name(),
            item.max_stack()
        );
    }
    Ok(Some(item))
}

fn custom_bar_to_json(wire: &PlayerInventoryWireState, database: &ItemDatabase) -> Result<JsonValue> {
    let mut groups = Vec::with_capacity(wire.custom_bar.len());
    for group in &wire.custom_bar {
        let mut links = Vec::with_capacity(group.len());
        for link in group {
            let primary_item = link.primary.as_ref().and_then(|slot| wire.descriptor_at(slot));
            let secondary_item = link.secondary.as_ref().and_then(|slot| wire.descriptor_at(slot));
            let primary = if primary_item.is_some() {
                link.primary.as_ref().map(inventory_slot_to_json).transpose()?
            } else {
                None
            };
            let primary_two_handed = primary_item
                .map(|descriptor| database.create(descriptor).and_then(|item| item.two_handed()))
                .transpose()?.unwrap_or(false);
            let secondary_two_handed = secondary_item
                .map(|descriptor| database.create(descriptor).and_then(|item| item.two_handed()))
                .transpose()?.unwrap_or(false);
            let secondary = if secondary_item.is_some() && !primary_two_handed && !secondary_two_handed {
                link.secondary.as_ref().map(inventory_slot_to_json).transpose()?
            } else {
                None
            };
            links.push(JsonValue::Array(vec![
                primary.unwrap_or(JsonValue::Null),
                secondary.unwrap_or(JsonValue::Null),
            ]));
        }
        groups.push(JsonValue::Array(links));
    }
    Ok(JsonValue::Array(groups))
}

fn inventory_slot_to_json(slot: &PlayerInventorySlot) -> Result<JsonValue> {
    let mut object = JsonMap::new();
    match slot {
        PlayerInventorySlot::Equipment { index } => {
            let name = EQUIPMENT_SLOT_NAMES.get(usize::from(*index))
                .with_context(|| format!("invalid equipment slot index {index}"))?;
            object.insert("type".to_owned(), JsonValue::String("equipment".to_owned()));
            object.insert("location".to_owned(), JsonValue::String(name.trim_end_matches("Slot").to_owned()));
        }
        PlayerInventorySlot::Bag { name, index } => {
            object.insert("type".to_owned(), JsonValue::String(name.to_string()));
            object.insert("location".to_owned(), JsonValue::Number(u64::from(*index).into()));
        }
        PlayerInventorySlot::Swap => {
            object.insert("type".to_owned(), JsonValue::String("swap".to_owned()));
        }
        PlayerInventorySlot::Trash => {
            object.insert("type".to_owned(), JsonValue::String("trash".to_owned()));
        }
    }
    Ok(JsonValue::Object(object))
}

fn selected_action_bar_to_json(value: SelectedActionBarLocation) -> Result<JsonValue> {
    match value {
        SelectedActionBarLocation::None => Ok(JsonValue::Null),
        SelectedActionBarLocation::Custom(index) => Ok(JsonValue::Number(u64::from(index).into())),
        SelectedActionBarLocation::Essential(index) => {
            let name = ESSENTIAL_WIRE_NAMES.get(usize::from(index))
                .with_context(|| format!("invalid essential action bar index {index}"))?;
            Ok(JsonValue::String((*name).to_owned()))
        }
    }
}

fn compile_defaults(assets: &AssetDatabase, player_config: &JsonValue) -> Result<InventoryDefaults> {
    let items = parse_descriptor_array(player_config.get("defaultItems"), "/player.config.defaultItems")?;
    let blueprint_tiers = parse_blueprint_tiers(player_config.get("defaultBlueprints"), "/player.config.defaultBlueprints")?;
    let mut default_codexes = BTreeMap::new();
    if let Some(value) = player_config.get("defaultCodexes") {
        let object = value.as_object().context("/player.config.defaultCodexes must be an object")?;
        for (species, values) in object {
            let values = values.as_array().with_context(|| format!("/player.config.defaultCodexes.{species} must be an array"))?;
            let codexes = values.iter().enumerate().map(|(index, value)| {
                value.as_str().map(Arc::<str>::from)
                    .with_context(|| format!("/player.config.defaultCodexes.{species}[{index}] must be a string"))
            }).collect::<Result<Vec<_>>>()?;
            default_codexes.insert(Arc::from(species.to_ascii_lowercase()), Arc::from(codexes));
        }
    }
    let mut species_defaults = BTreeMap::new();
    for path in assets.scan_suffix(".species") {
        let value = assets.read_json(&path).with_context(|| format!("load species inventory defaults {path}"))?;
        let kind = value.get("kind").and_then(JsonValue::as_str)
            .with_context(|| format!("{path}.kind must be a string"))?.to_ascii_lowercase();
        let defaults = SpeciesDefaults {
            items: Arc::from(parse_descriptor_array(value.get("defaultItems"), &format!("{path}.defaultItems"))?),
            blueprint_tiers: Arc::new(parse_blueprint_tiers(value.get("defaultBlueprints"), &format!("{path}.defaultBlueprints"))?),
        };
        if species_defaults.insert(Arc::from(kind.as_str()), defaults).is_some() {
            bail!("duplicate species inventory defaults for '{kind}'");
        }
    }
    Ok(InventoryDefaults {
        items: Arc::from(items),
        blueprint_tiers: Arc::new(blueprint_tiers),
        default_codexes: Arc::new(default_codexes),
        species: Arc::new(species_defaults),
    })
}

fn parse_descriptor_array(value: Option<&JsonValue>, context: &str) -> Result<Vec<ItemDescriptor>> {
    let Some(value) = value else { return Ok(Vec::new()); };
    value.as_array().with_context(|| format!("{context} must be an array"))?.iter().enumerate()
        .map(|(index, value)| ItemDescriptor::parse(value).with_context(|| format!("parse {context}[{index}]")))
        .collect()
}

fn parse_blueprint_tiers(value: Option<&JsonValue>, context: &str) -> Result<BTreeMap<Arc<str>, Arc<[ItemDescriptor]>>> {
    let Some(value) = value else { return Ok(BTreeMap::new()); };
    let object = value.as_object().with_context(|| format!("{context} must be an object"))?;
    object.iter().map(|(tier, values)| {
        let values = parse_descriptor_array(Some(values), &format!("{context}.{tier}"))?;
        Ok((Arc::from(tier.as_str()), Arc::from(values)))
    }).collect()
}

fn automatic_equipment_slot(item_type: ItemType) -> Option<&'static str> {
    match item_type {
        ItemType::HeadArmor => Some("headSlot"),
        ItemType::ChestArmor => Some("chestSlot"),
        ItemType::LegsArmor => Some("legsSlot"),
        ItemType::BackArmor => Some("backSlot"),
        _ => None,
    }
}

fn consume_optional(slot: &mut Option<ItemStack>, descriptor: &ItemDescriptor, exact_match: bool, remaining: &mut u64) {
    let Some(item) = slot.as_mut() else { return; };
    if !item.matches_descriptor(descriptor, exact_match) { return; }
    let count = item.count().min(*remaining);
    let consumed = item.consume(count);
    debug_assert!(consumed);
    *remaining -= count;
    if item.is_empty() { *slot = None; }
}

fn optional_item_json(item: &Option<ItemStack>) -> JsonValue {
    item.as_ref().map(ItemStack::descriptor).map(|value| value.to_json()).unwrap_or(JsonValue::Null)
}

fn snapshot(key: &str, inventory: &PlayerInventory) -> Result<PlayerInventorySnapshot> {
    Ok(PlayerInventorySnapshot {
        player_uuid: key.to_owned(),
        species: inventory.species.to_string(),
        revision: inventory.revision,
        bags: inventory.bags.iter().map(|(name, bag)| (name.to_string(), bag.to_json())).collect(),
        currencies: inventory.available_currencies(),
        known_blueprints: inventory.known_blueprints.values().cloned().collect(),
        new_blueprints: inventory.new_blueprints.iter().filter_map(|key| inventory.known_blueprints.get(key).cloned()).collect(),
        known_codexes: inventory.known_codexes.iter().map(|(id, read)| (id.to_string(), *read)).collect(),
    })
}

fn load_optional_item(value: &JsonValue, database: &ItemDatabase) -> Result<Option<ItemStack>> {
    let descriptor = ItemDescriptor::parse(value)?;
    if descriptor.is_empty() { Ok(None) } else { database.create(&descriptor).map(Some) }
}

fn parse_blueprints(value: Option<&JsonValue>) -> Result<BTreeMap<String, ItemDescriptor>> {
    let Some(value) = value else { return Ok(BTreeMap::new()); };
    let Some(values) = value.as_array() else { return Ok(BTreeMap::new()); };
    let mut output = BTreeMap::new();
    for (index, value) in values.iter().enumerate() {
        // Old development stores used strings; those are migrated below so
        // this path only accepts complete descriptor representations.
        if value.is_string() { continue; }
        let descriptor = ItemDescriptor::parse(value).with_context(|| format!("parse PlayerInventory.knownBlueprints[{index}]"))?.singular();
        output.insert(descriptor_key(&descriptor), descriptor);
    }
    Ok(output)
}

fn parse_blueprint_keys(value: Option<&JsonValue>) -> Result<BTreeSet<String>> {
    let Some(value) = value else { return Ok(BTreeSet::new()); };
    let Some(values) = value.as_array() else { return Ok(BTreeSet::new()); };
    values.iter().enumerate().filter(|(_, value)| !value.is_string()).map(|(index, value)| {
        let descriptor = ItemDescriptor::parse(value).with_context(|| format!("parse PlayerInventory.newBlueprints[{index}]"))?;
        Ok(descriptor_key(&descriptor.singular()))
    }).collect()
}


fn parse_completed_transactions(value: Option<&JsonValue>) -> Result<BTreeSet<Arc<str>>> {
    let Some(value) = value else { return Ok(BTreeSet::new()); };
    let values = value.as_array().context("PlayerInventory.completedTransactions must be an array")?;
    let mut result = BTreeSet::new();
    for (index, value) in values.iter().enumerate() {
        let id = value.as_str().with_context(|| format!("PlayerInventory.completedTransactions[{index}] must be a string"))?;
        if id.is_empty() || id.len() > 512 {
            bail!("PlayerInventory.completedTransactions[{index}] has an invalid length");
        }
        result.insert(Arc::from(id));
    }
    while result.len() > MAX_COMPLETED_TRANSACTIONS {
        let Some(key) = result.iter().next().cloned() else { break; };
        result.remove(&key);
    }
    Ok(result)
}

fn parse_codexes(value: Option<&JsonValue>) -> Result<BTreeMap<Arc<str>, bool>> {
    let Some(value) = value else { return Ok(BTreeMap::new()); };
    if let Some(object) = value.as_object() {
        return object.iter().map(|(id, read)| {
            Ok((Arc::from(id.as_str()), read.as_bool().with_context(|| format!("PlayerInventory.knownCodexes.{id} must be boolean"))?))
        }).collect();
    }
    // v0.29 development stores used a string array and did not track read state.
    let values = value.as_array().context("PlayerInventory.knownCodexes must be an object or array")?;
    values.iter().enumerate().map(|(index, value)| {
        Ok((Arc::from(value.as_str().with_context(|| format!("PlayerInventory.knownCodexes[{index}] must be a string"))?), true))
    }).collect()
}

fn descriptor_key(descriptor: &ItemDescriptor) -> String {
    serde_json::to_string(&descriptor.singular().to_json()).expect("item descriptor serializes")
}

fn string_set(value: Option<&JsonValue>, context: &str) -> Result<BTreeSet<Arc<str>>> {
    let Some(value) = value else { return Ok(BTreeSet::new()); };
    value.as_array().with_context(|| format!("{context} must be an array"))?.iter().enumerate()
        .map(|(index, value)| value.as_str().map(Arc::<str>::from).with_context(|| format!("{context}[{index}] must be a string")))
        .collect()
}

fn migration_string_set(value: Option<&JsonValue>, context: &str) -> Result<BTreeSet<Arc<str>>> {
    let Some(value) = value else { return Ok(BTreeSet::new()); };
    let values = value.as_array().with_context(|| format!("{context} must be an array"))?;
    values.iter().enumerate().filter(|(_, value)| value.is_string()).map(|(index, value)| {
        value.as_str().map(Arc::<str>::from).with_context(|| format!("{context}[{index}] must be a string"))
    }).collect()
}

fn parse_u64(value: &JsonValue, context: &str) -> Result<u64> {
    value.as_u64().or_else(|| value.as_i64().and_then(|value| u64::try_from(value).ok()))
        .with_context(|| format!("{context} must be a non-negative integer"))
}

fn normalize_uuid(value: &str) -> Result<String> {
    let value = value.trim().to_ascii_lowercase();
    if value.is_empty() || value.len() > 128 || !value.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-') {
        bail!("invalid Player UUID '{value}'");
    }
    Ok(value)
}

fn atomic_json_write(path: &Path, value: &JsonValue) -> Result<()> {
    if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
    let temporary = path.with_extension("tmp");
    let backup = path.with_extension("bak");
    let bytes = serde_json::to_vec_pretty(value)?;
    {
        let mut file = fs::OpenOptions::new().create(true).truncate(true).write(true).open(&temporary)
            .with_context(|| format!("open temporary inventory store {}", temporary.display()))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    let _ = fs::remove_file(&backup);
    if path.exists() { fs::rename(path, &backup).with_context(|| format!("rotate inventory store {}", path.display()))?; }
    if let Err(error) = fs::rename(&temporary, path) {
        if backup.exists() && !path.exists() { let _ = fs::rename(&backup, path); }
        return Err(error).with_context(|| format!("publish inventory store {}", path.display()));
    }
    let _ = fs::remove_file(&backup);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_storage_key_is_bounded() {
        assert_eq!(normalize_uuid("ABC-123").unwrap(), "abc-123");
        assert!(normalize_uuid("../../player").is_err());
    }

    #[test]
    fn completed_transaction_parser_is_bounded_and_deduplicated() {
        let value = serde_json::json!(["itemdrop:a:1", "itemdrop:a:1", "itemdrop:a:2"]);
        let receipts = parse_completed_transactions(Some(&value)).unwrap();
        assert_eq!(receipts.len(), 2);
        assert!(receipts.contains("itemdrop:a:1"));
    }

    #[test]
    fn blueprint_identity_preserves_parameters() {
        let first = ItemDescriptor::new("generatedgun", 2, serde_json::json!({"level": 2})).unwrap();
        let second = ItemDescriptor::new("generatedgun", 1, serde_json::json!({"level": 3})).unwrap();
        assert_ne!(descriptor_key(&first), descriptor_key(&second));
    }
}
