//! Vanilla `CollectionDatabase`: what `root.collection` and
//! `root.collectables` tell about a `*.collection` file.

use super::{ItemDescriptor, RustRoot};
use crate::{assets::AssetReference, entity::creature::{monster_variant_parameters, VariantSources}};
use anyhow::{Context, Result};
use serde_json::{json, Value};

/// `Collection`.
pub fn collection(config: &Value) -> Value {
    let name = text(config, "name");
    let title = config.get("title").and_then(Value::as_str).unwrap_or(name);
    json!({"name": name, "title": title, "type": kind(config)})
}

/// Every `Collectable` of the collection.
pub fn collectables(root: &RustRoot, config: &Value) -> Result<Value> {
    let entries = config.get("collectables").and_then(Value::as_object).context("collection has no collectables")?;
    entries.iter()
        .map(|(name, entry)| collectable(root, kind(config), name, entry).with_context(|| format!("collectable '{name}'")))
        .collect::<Result<Vec<_>>>()
        .map(Value::Array)
}

fn text<'a>(config: &'a Value, key: &str) -> &'a str { config.get(key).and_then(Value::as_str).unwrap_or("") }

fn kind(config: &Value) -> &str { config.get("type").and_then(Value::as_str).unwrap_or("generic") }

fn collectable(root: &RustRoot, kind: &str, name: &str, entry: &Value) -> Result<Value> {
    let (mut title, mut description, mut icon) =
        (text(entry, "title").to_owned(), text(entry, "description").to_owned(), text(entry, "icon").to_owned());
    match kind {
        "monster" => {
            let monster = root.entities().monster(text(entry, "monsterType")).context("unknown monsterType")?;
            let sources = VariantSources { entities: root.entities(), assets: root.assets() };
            let variant = monster_variant_parameters(&sources, &monster.name, 0)?;
            title = variant.get("shortdescription").and_then(Value::as_str).unwrap_or(&monster.short_description).to_owned();
            description = monster.description.as_deref().unwrap_or("").to_owned();
        }
        "item" => {
            let item = root.items().create(&ItemDescriptor::parse(entry.get("item").context("no item")?)?)?;
            title = item.friendly_name().to_owned();
            description = item.description().to_owned();
            if entry.get("icon").is_none() {
                if let Some(path) = item.raw_instance_value("inventoryIcon").and_then(Value::as_str) {
                    icon = AssetReference::relative_to(item.definition().directory(), path)?.join();
                }
            }
        }
        _ => {}
    }
    let order = entry.get("order").and_then(Value::as_f64).unwrap_or(0.0) as i64;
    Ok(json!({"name": name, "order": order, "title": title, "description": description, "icon": icon}))
}
