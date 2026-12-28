//! Asset-driven Starbound recipe database.
//!
//! The parser follows `StarItemDatabase::scanRecipes` / `parseRecipe`: one bad
//! recipe is reported and skipped, currency items are folded into the currency
//! input map, and recipe identity is defined by currency inputs, item inputs,
//! and output rather than UI-only metadata.

use crate::{assets::AssetDatabase, item::ItemType, root::ItemDescriptor};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value as JsonValue;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemRecipe {
    pub currency_inputs: BTreeMap<String, u64>,
    pub inputs: Vec<ItemDescriptor>,
    pub output: ItemDescriptor,
    pub duration: f32,
    pub groups: BTreeSet<String>,
    pub output_rarity: String,
    pub gui_filter_string: String,
    pub collectables: BTreeMap<String, String>,
    pub match_input_parameters: bool,
    pub source: String,
}

impl ItemRecipe {
    pub fn is_null(&self) -> bool {
        self.currency_inputs.is_empty() && self.inputs.is_empty() && self.output.is_null()
    }

    pub fn to_json(&self) -> JsonValue {
        serde_json::json!({
            "currencyInputs": self.currency_inputs,
            "input": self.inputs.iter().map(ItemDescriptor::to_json).collect::<Vec<_>>(),
            "output": self.output.to_json(),
            "duration": self.duration,
            "groups": self.groups.iter().collect::<Vec<_>>(),
            "collectables": self.collectables,
            "matchInputParameters": self.match_input_parameters
        })
    }

    pub fn identity_key(&self) -> String {
        // Vanilla equality/hash use only currencyInputs, inputs and output.
        serde_json::to_string(&serde_json::json!({
            "currencyInputs": self.currency_inputs,
            "inputs": self.inputs.iter().map(ItemDescriptor::to_json).collect::<Vec<_>>(),
            "output": self.output.to_json()
        }))
        .expect("recipe identity contains serializable values")
    }

    pub fn accepts_group(&self, allowed: &BTreeSet<String>) -> bool {
        allowed.is_empty() || self.groups.is_empty() || self.groups.iter().any(|group| allowed.contains(group))
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecipeDatabaseReport {
    pub files: usize,
    pub loaded: usize,
    pub rejected: usize,
    pub generated_blueprints: usize,
}

#[derive(Clone, Default)]
pub struct RecipeDatabase {
    recipes: Arc<[Arc<ItemRecipe>]>,
    by_output: Arc<BTreeMap<Arc<str>, Arc<[u32]>>>,
    report: RecipeDatabaseReport,
}

impl RecipeDatabase {
    pub(crate) fn from_recipes(recipes: Vec<ItemRecipe>, mut report: RecipeDatabaseReport) -> Self {
        let mut unique = BTreeMap::<String, ItemRecipe>::new();
        for recipe in recipes {
            unique.entry(recipe.identity_key()).or_insert(recipe);
        }
        let recipes = unique.into_values().map(Arc::new).collect::<Vec<_>>();
        let mut by_output = BTreeMap::<Arc<str>, Vec<u32>>::new();
        for (index, recipe) in recipes.iter().enumerate() {
            by_output
                .entry(Arc::clone(&recipe.output.name))
                .or_default()
                .push(u32::try_from(index).expect("recipe count fits u32"));
        }
        report.loaded = recipes.len();
        Self {
            recipes: recipes.into(),
            by_output: Arc::new(
                by_output
                    .into_iter()
                    .map(|(name, values)| (name, Arc::<[u32]>::from(values)))
                    .collect(),
            ),
            report,
        }
    }

    pub fn empty() -> Self { Self::default() }
    pub fn report(&self) -> RecipeDatabaseReport { self.report.clone() }
    pub fn len(&self) -> usize { self.recipes.len() }
    pub fn is_empty(&self) -> bool { self.recipes.is_empty() }
    pub fn all(&self) -> &[Arc<ItemRecipe>] { &self.recipes }

    pub fn recipes_for_output(&self, item_name: &str) -> Vec<Arc<ItemRecipe>> {
        self.by_output
            .get(item_name)
            .map(|indices| {
                indices
                    .iter()
                    .filter_map(|index| self.recipes.get(*index as usize).cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn has_recipe_to_make(&self, descriptor: &ItemDescriptor, allowed: Option<&BTreeSet<String>>) -> bool {
        self.recipes_for_output(descriptor.name()).into_iter().any(|recipe| {
            recipe.output.singular() == descriptor.singular()
                && allowed.map_or(true, |groups| recipe.accepts_group(groups))
        })
    }

    pub fn craftable<'a>(
        &'a self,
        available_items: &BTreeMap<String, Vec<(ItemDescriptor, u64)>>,
        currencies: &BTreeMap<String, u64>,
        allowed_groups: Option<&BTreeSet<String>>,
    ) -> Vec<Arc<ItemRecipe>> {
        self.recipes
            .iter()
            .filter(|recipe| allowed_groups.map_or(true, |groups| recipe.accepts_group(groups)))
            .filter(|recipe| can_make(recipe, available_items, currencies))
            .cloned()
            .collect()
    }

    pub fn max_craftable(
        &self,
        recipe: &ItemRecipe,
        available_items: &BTreeMap<String, Vec<(ItemDescriptor, u64)>>,
        currencies: &BTreeMap<String, u64>,
    ) -> u64 {
        let mut result = u64::MAX;
        for (currency, required) in &recipe.currency_inputs {
            if *required == 0 { continue; }
            result = result.min(currencies.get(currency).copied().unwrap_or(0) / required);
        }
        for input in &recipe.inputs {
            if input.count() == 0 { continue; }
            let available = available_count(available_items, input, recipe.match_input_parameters);
            result = result.min(available / input.count());
        }
        result
    }
}

pub(crate) fn parse_recipe<FType, FCurrency, FMeta>(
    path: &str,
    config: &JsonValue,
    default_duration: f32,
    item_type: FType,
    currency_value: FCurrency,
    output_metadata: FMeta,
) -> Result<ItemRecipe>
where
    FType: Fn(&str) -> Result<ItemType>,
    FCurrency: Fn(&ItemDescriptor) -> Result<(String, u64)>,
    FMeta: Fn(&ItemDescriptor) -> Result<(String, String)>,
{
    let object = config.as_object().with_context(|| format!("recipe {path} must be an object"))?;
    let mut currency_inputs = parse_currency_map(object.get("currencyInputs"), path)?;
    let inputs_value = object.get("input").context("recipe missing required ingredient: input")?;
    let inputs_array = inputs_value.as_array().context("recipe input must be an array")?;
    let mut inputs = Vec::new();
    for (index, value) in inputs_array.iter().enumerate() {
        let descriptor = ItemDescriptor::parse(value)
            .with_context(|| format!("parse recipe {path} input {index}"))?;
        if descriptor.is_null() { bail!("recipe {path} input {index} is null"); }
        if item_type(descriptor.name())? == ItemType::CurrencyItem {
            let (currency, value) = currency_value(&descriptor)?;
            let entry = currency_inputs.entry(currency).or_default();
            *entry = entry.saturating_add(value);
        } else {
            inputs.push(descriptor);
        }
    }
    let output = ItemDescriptor::parse(object.get("output").context("recipe missing required ingredient: output")?)
        .with_context(|| format!("parse recipe {path} output"))?;
    if output.is_null() { bail!("recipe {path} output is null"); }
    let duration = object.get("duration").map(parse_f32).transpose()?.unwrap_or(default_duration);
    let groups = parse_string_set(object.get("groups"), &format!("{path}.groups"))?;
    let collectables = parse_string_map(object.get("collectables"), &format!("{path}.collectables"))?;
    let match_input_parameters = match object.get("matchInputParameters") {
        None => false,
        Some(JsonValue::Bool(value)) => *value,
        Some(_) => bail!("{path}.matchInputParameters must be boolean"),
    };
    let (output_rarity, gui_filter_string) = output_metadata(&output)?;
    Ok(ItemRecipe {
        currency_inputs,
        inputs,
        output,
        duration,
        groups,
        output_rarity,
        gui_filter_string,
        collectables,
        match_input_parameters,
        source: path.to_owned(),
    })
}

pub(crate) fn scan_recipe_files<FType, FCurrency, FMeta>(
    assets: &AssetDatabase,
    default_duration: f32,
    item_type: FType,
    currency_value: FCurrency,
    output_metadata: FMeta,
) -> (Vec<ItemRecipe>, RecipeDatabaseReport)
where
    FType: Fn(&str) -> Result<ItemType> + Copy,
    FCurrency: Fn(&ItemDescriptor) -> Result<(String, u64)> + Copy,
    FMeta: Fn(&ItemDescriptor) -> Result<(String, String)> + Copy,
{
    let files = assets.scan_suffix(".recipe");
    let mut recipes = Vec::new();
    let mut report = RecipeDatabaseReport { files: files.len(), ..RecipeDatabaseReport::default() };
    for path in files {
        let result = assets
            .read_json(&path)
            .with_context(|| format!("load recipe {path}"))
            .and_then(|config| parse_recipe(&path, config.as_ref(), default_duration, item_type, currency_value, output_metadata));
        match result {
            Ok(recipe) => recipes.push(recipe),
            Err(error) => {
                report.rejected += 1;
                tracing::error!(asset = %path, error = %format!("{error:#}"), "Could not load recipe");
            }
        }
    }
    (recipes, report)
}

fn can_make(
    recipe: &ItemRecipe,
    available_items: &BTreeMap<String, Vec<(ItemDescriptor, u64)>>,
    currencies: &BTreeMap<String, u64>,
) -> bool {
    recipe.currency_inputs.iter().all(|(name, required)| currencies.get(name).copied().unwrap_or(0) >= *required)
        && recipe.inputs.iter().all(|input| {
            available_count(available_items, input, recipe.match_input_parameters) >= input.count()
        })
}

fn available_count(
    available_items: &BTreeMap<String, Vec<(ItemDescriptor, u64)>>,
    descriptor: &ItemDescriptor,
    exact: bool,
) -> u64 {
    available_items
        .get(descriptor.name())
        .into_iter()
        .flatten()
        .filter(|(candidate, _)| descriptor.matches(candidate, exact))
        .map(|(_, count)| *count)
        .fold(0u64, u64::saturating_add)
}

fn parse_currency_map(value: Option<&JsonValue>, path: &str) -> Result<BTreeMap<String, u64>> {
    let Some(value) = value else { return Ok(BTreeMap::new()); };
    let object = value.as_object().with_context(|| format!("{path}.currencyInputs must be an object"))?;
    object.iter().map(|(name, value)| {
        let count = value.as_u64().or_else(|| value.as_i64().and_then(|value| u64::try_from(value).ok()))
            .with_context(|| format!("{path}.currencyInputs.{name} must be a non-negative integer"))?;
        Ok((name.clone(), count))
    }).collect()
}

fn parse_string_set(value: Option<&JsonValue>, context: &str) -> Result<BTreeSet<String>> {
    let Some(value) = value else { return Ok(BTreeSet::new()); };
    value.as_array().with_context(|| format!("{context} must be an array"))?.iter()
        .map(|entry| entry.as_str().map(str::to_owned).with_context(|| format!("{context} entries must be strings")))
        .collect()
}

fn parse_string_map(value: Option<&JsonValue>, context: &str) -> Result<BTreeMap<String, String>> {
    let Some(value) = value else { return Ok(BTreeMap::new()); };
    value.as_object().with_context(|| format!("{context} must be an object"))?.iter()
        .map(|(key, value)| Ok((key.clone(), value.as_str().with_context(|| format!("{context}.{key} must be a string"))?.to_owned())))
        .collect()
}

fn parse_f32(value: &JsonValue) -> Result<f32> {
    let value = value.as_f64().context("recipe duration must be numeric")?;
    if !value.is_finite() || value < 0.0 || value > f32::MAX as f64 {
        bail!("recipe duration must be finite, non-negative, and fit f32");
    }
    Ok(value as f32)
}
