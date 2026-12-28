//! Asset-driven Starbound codex database and generated codex-item inputs.

use crate::assets::{AssetDatabase, AssetReference};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexDefinition {
    id: Arc<str>,
    species: Arc<str>,
    title: Arc<str>,
    description: Arc<str>,
    icon: Arc<str>,
    pages: Arc<[Arc<str>]>,
    item_config: Arc<JsonValue>,
    directory: Arc<str>,
    source: Arc<str>,
}

impl CodexDefinition {
    pub fn id(&self) -> &str { &self.id }
    pub fn species(&self) -> &str { &self.species }
    pub fn title(&self) -> &str { &self.title }
    pub fn description(&self) -> &str { &self.description }
    pub fn icon(&self) -> &str { &self.icon }
    pub fn pages(&self) -> &[Arc<str>] { &self.pages }
    pub fn item_config(&self) -> &JsonValue { &self.item_config }
    pub fn directory(&self) -> &str { &self.directory }
    pub fn source(&self) -> &str { &self.source }

    pub fn to_json(&self) -> JsonValue {
        serde_json::json!({
            "id": self.id.as_ref(),
            "species": self.species.as_ref(),
            "title": self.title.as_ref(),
            "description": self.description.as_ref(),
            "icon": self.icon.as_ref(),
            "contentPages": self.pages.iter().map(|page| page.as_ref()).collect::<Vec<&str>>(),
            "itemConfig": self.item_config.as_ref()
        })
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexDatabaseReport {
    pub files: usize,
    pub codexes: usize,
}

#[derive(Clone, Default)]
pub struct CodexDatabase {
    definitions: Arc<BTreeMap<Arc<str>, Arc<CodexDefinition>>>,
    default_item_config: Arc<JsonValue>,
    report: CodexDatabaseReport,
}

impl CodexDatabase {
    pub fn compile(assets: &AssetDatabase) -> Result<Self> {
        let codex_config = assets.read_json("/codex.config")
            .context("resolve /codex.config")?;
        let default_icon = codex_config.get("defaultIcon").and_then(JsonValue::as_str)
            .context("/codex.config.defaultIcon must be a string")?;
        let default_item_config = codex_config.get("defaultItemConfig").cloned()
            .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
        if !default_item_config.is_object() {
            bail!("/codex.config.defaultItemConfig must be an object");
        }

        let files = assets.scan_suffix(".codex");
        let mut definitions = BTreeMap::<Arc<str>, Arc<CodexDefinition>>::new();
        for path in &files {
            let value = assets.read_json(path)
                .with_context(|| format!("Error reading codex config {path}"))?;
            let object = value.as_object()
                .with_context(|| format!("codex {path} must be an object"))?;
            let directory = asset_directory(path)?;
            let id = required_string(object.get("id"), &format!("{path}.id"))?;
            if definitions.contains_key(id.as_str()) {
                bail!("Duplicate codex named '{id}', config file '{path}'");
            }
            let species = optional_string(object.get("species"), "other", &format!("{path}.species"))?;
            let title = required_string(object.get("title"), &format!("{path}.title"))?;
            let description = optional_string(object.get("description"), "", &format!("{path}.description"))?;
            let icon_raw = optional_string(object.get("icon"), default_icon, &format!("{path}.icon"))?;
            let icon = AssetReference::relative_to(&directory, &icon_raw)
                .with_context(|| format!("resolve {path}.icon '{icon_raw}'"))?
                .join();
            let pages = match object.get("contentPages") {
                Some(JsonValue::Array(values)) => values.iter().enumerate().map(|(index, value)| {
                    value.as_str().map(Arc::<str>::from)
                        .with_context(|| format!("{path}.contentPages[{index}] must be a string"))
                }).collect::<Result<Vec<_>>>()?,
                Some(_) => bail!("{path}.contentPages must be an array"),
                None => bail!("{path} is missing contentPages"),
            };
            let item_config = object.get("itemConfig").cloned().unwrap_or(JsonValue::Null);
            if !item_config.is_null() && !item_config.is_object() {
                bail!("{path}.itemConfig must be an object or null");
            }
            let definition = Arc::new(CodexDefinition {
                id: Arc::from(id.as_str()),
                species: Arc::from(species.as_str()),
                title: Arc::from(title.as_str()),
                description: Arc::from(description.as_str()),
                icon: Arc::from(icon),
                pages: pages.into(),
                item_config: Arc::new(item_config),
                directory: Arc::from(directory),
                source: Arc::from(path.as_str()),
            });
            definitions.insert(Arc::clone(&definition.id), definition);
        }
        let report = CodexDatabaseReport { files: files.len(), codexes: definitions.len() };
        Ok(Self { definitions: Arc::new(definitions), default_item_config: Arc::new(default_item_config), report })
    }

    pub fn get(&self, id: &str) -> Option<&Arc<CodexDefinition>> { self.definitions.get(id) }
    pub fn all(&self) -> impl Iterator<Item = (&str, &Arc<CodexDefinition>)> {
        self.definitions.iter().map(|(id, value)| (id.as_ref(), value))
    }
    pub fn default_item_config(&self) -> &JsonValue { &self.default_item_config }
    pub fn report(&self) -> CodexDatabaseReport { self.report.clone() }
}

fn asset_directory(path: &str) -> Result<String> {
    let reference = AssetReference::parse(path)?;
    let index = reference.base_path.rfind('/').unwrap_or(0);
    Ok(reference.base_path[..=index].to_owned())
}

fn required_string(value: Option<&JsonValue>, context: &str) -> Result<String> {
    value.and_then(JsonValue::as_str).map(str::to_owned)
        .with_context(|| format!("{context} must be a string"))
}

fn optional_string(value: Option<&JsonValue>, default: &str, context: &str) -> Result<String> {
    match value {
        None => Ok(default.to_owned()),
        Some(JsonValue::String(value)) => Ok(value.clone()),
        Some(_) => bail!("{context} must be a string"),
    }
}
