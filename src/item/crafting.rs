//! Transactional recipe, blueprint, codex and unlock-item services.
//!
//! These services own Flux-originated inventory mutations. The stock Player
//! entity remains client-mastered until its nested inventory NetElements are
//! represented semantically, so this module never infers arbitrary client slot
//! edits from opaque Player state.

use crate::{
    item::{inventory::PlayerInventoryService, ItemDatabase, ItemType},
    root::ItemDescriptor,
};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value as JsonValue;
use std::{collections::BTreeSet, sync::Arc};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CraftResult {
    pub player_uuid: String,
    pub recipe_source: String,
    pub output: ItemDescriptor,
    pub crafts: u64,
    pub duration: f32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemUseResult {
    pub player_uuid: String,
    pub item: ItemDescriptor,
    pub item_type: String,
    pub consumed: bool,
    pub learned_blueprint: Option<ItemDescriptor>,
    pub learned_codex: Option<String>,
    pub learned_tier_recipes: usize,
    pub ship_upgrade: Option<JsonValue>,
    pub unlock_message: Option<String>,
}

#[derive(Clone)]
pub struct CraftingService {
    items: Arc<ItemDatabase>,
    inventories: Arc<PlayerInventoryService>,
}

impl CraftingService {
    pub fn new(items: Arc<ItemDatabase>, inventories: Arc<PlayerInventoryService>) -> Self {
        Self { items, inventories }
    }

    pub fn craft_output(
        &self,
        player_uuid: &str,
        output: &ItemDescriptor,
        crafts: u64,
        allowed_groups: Option<&BTreeSet<String>>,
        require_blueprint: bool,
    ) -> Result<CraftResult> {
        if crafts == 0 { bail!("craft count must be greater than zero"); }
        let recipe = self.items.recipes().recipes_for_output(output.name()).into_iter()
            .find(|recipe| recipe.output.singular() == output.singular()
                && allowed_groups.map_or(true, |groups| recipe.accepts_group(groups)))
            .with_context(|| format!("no recipe produces {}", output.name()))?;
        let recipe_source = recipe.source.clone();
        let duration = recipe.duration * crafts as f32;
        if !duration.is_finite() { bail!("crafted duration is not finite"); }
        let output_count = recipe.output.count().checked_mul(crafts)
            .context("crafted output count overflow")?;
        let crafted = recipe.output.with_count(output_count);
        let output_stacks = self.items.create_stacks(&crafted)?;

        self.inventories.with_transaction(player_uuid, |inventory| {
            if require_blueprint && !inventory.blueprint_known(&recipe.output) {
                bail!("recipe for '{}' is not known by this Player", recipe.output.name());
            }
            for (currency, amount) in &recipe.currency_inputs {
                let required = amount.checked_mul(crafts).context("craft currency requirement overflow")?;
                if inventory.currency(currency) < required {
                    bail!("insufficient currency '{currency}': need {required}, have {}", inventory.currency(currency));
                }
            }
            for input in &recipe.inputs {
                let required = input.count().checked_mul(crafts).context("craft ingredient requirement overflow")?;
                let descriptor = input.with_count(required);
                if inventory.available(&descriptor, recipe.match_input_parameters) == 0 {
                    bail!("insufficient ingredient '{}': need {required}", input.name());
                }
            }

            for (currency, amount) in &recipe.currency_inputs {
                let required = amount.checked_mul(crafts).context("craft currency requirement overflow")?;
                if !inventory.consume_currency(currency, required) {
                    bail!("currency changed during crafting transaction");
                }
            }
            for input in &recipe.inputs {
                let required = input.count().checked_mul(crafts).context("craft ingredient requirement overflow")?;
                if !inventory.consume_descriptor(&input.with_count(required), recipe.match_input_parameters) {
                    bail!("ingredient changed during crafting transaction");
                }
            }
            for stack in output_stacks.iter().cloned() {
                if let Some(overflow) = inventory.add_stack(stack)? {
                    bail!("crafted output does not fit inventory ({} '{}' items overflow)", overflow.count(), overflow.name());
                }
            }
            Ok(())
        })?;

        Ok(CraftResult {
            player_uuid: player_uuid.to_owned(), recipe_source,
            output: crafted, crafts, duration,
        })
    }

    pub fn learn_blueprint(&self, player_uuid: &str, descriptor: &ItemDescriptor) -> Result<bool> {
        self.inventories.with_transaction(player_uuid, |inventory| Ok(inventory.learn_blueprint(descriptor)))
    }

    pub fn learn_codex(&self, player_uuid: &str, codex_id: &str) -> Result<bool> {
        if self.items.codexes().get(codex_id).is_none() { bail!("unknown codex '{codex_id}'"); }
        self.inventories.with_transaction(player_uuid, |inventory| Ok(inventory.learn_codex(codex_id, false)))
    }

    pub fn use_item(&self, player_uuid: &str, descriptor: &ItemDescriptor) -> Result<ItemUseResult> {
        if descriptor.is_empty() { bail!("cannot use an empty item descriptor"); }
        let one = descriptor.with_count(1);
        let item = self.items.create(&one)?;
        let item_type = item.item_type();
        let mut learned_blueprint = None;
        let mut learned_codex = None;
        let mut learned_tier_recipes = 0usize;
        let mut ship_upgrade = None;
        let mut unlock_message = None;
        let mut consumed = false;

        self.inventories.with_transaction(player_uuid, |inventory| {
            if inventory.available(&one, true) == 0 {
                bail!("Player does not own '{}' with the requested instance parameters", descriptor.name());
            }
            match item_type {
                ItemType::Blueprint => {
                    let recipe = item.raw_instance_value("recipe")
                        .context("blueprint item is missing recipe descriptor")?;
                    let recipe = ItemDescriptor::parse(recipe).context("parse blueprint recipe descriptor")?.singular();
                    if inventory.learn_blueprint(&recipe) {
                        if !inventory.consume_descriptor(&one, true) { bail!("blueprint disappeared during transaction"); }
                        learned_blueprint = Some(recipe);
                        consumed = true;
                    }
                }
                ItemType::Codex => {
                    let codex_id = item.raw_instance_value("codexId").and_then(JsonValue::as_str)
                        .context("codex item is missing string codexId")?;
                    if self.items.codexes().get(codex_id).is_none() { bail!("unknown codex '{codex_id}'"); }
                    if inventory.learn_codex(codex_id, false) { learned_codex = Some(codex_id.to_owned()); }
                }
                ItemType::UnlockItem => {
                    let consume = match item.raw_instance_value("consume") {
                        None => true,
                        Some(JsonValue::Bool(value)) => *value,
                        Some(_) => bail!("unlock item consume must be boolean"),
                    };
                    if let Some(tier) = item.raw_instance_value("tierRecipesUnlock") {
                        let tier = tier.as_str().context("unlock item tierRecipesUnlock must be a string")?;
                        learned_tier_recipes = self.inventories.apply_blueprint_tier(inventory, tier)?;
                    }
                    ship_upgrade = item.raw_instance_value("shipUpgrade").cloned();
                    unlock_message = item.raw_instance_value("unlockMessage")
                        .map(|value| value.as_str().context("unlock item unlockMessage must be a string").map(str::to_owned))
                        .transpose()?;
                    if consume {
                        if !inventory.consume_descriptor(&one, true) { bail!("unlock item disappeared during transaction"); }
                        consumed = true;
                    }
                }
                other => bail!("item '{}' has type '{}' and is not an activatable blueprint, codex or unlock item", item.name(), other.name()),
            }
            Ok(())
        })?;

        Ok(ItemUseResult {
            player_uuid: player_uuid.to_owned(), item: one,
            item_type: item_type.name().to_owned(), consumed,
            learned_blueprint, learned_codex, learned_tier_recipes,
            ship_upgrade, unlock_message,
        })
    }

    pub fn inventories(&self) -> &Arc<PlayerInventoryService> { &self.inventories }
}
