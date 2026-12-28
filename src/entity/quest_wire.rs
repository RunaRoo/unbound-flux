//! Vanilla `QuestDescriptor`: `QuestArcDescriptor::fromJson` and the
//! DataStream form used by the `offeredQuests` NetElements of NPCs and
//! Objects (`List<QuestArcDescriptor>`).
//!
//! The list is encoded once when a script calls `setOfferedQuests`, so
//! descriptors without a seed get one random seed (Vanilla
//! `Random::randu64()` at fromJson) instead of a new one per tick.

use crate::network::protocol::data_stream::DataWriter;
use crate::root::ItemDescriptor;
use anyhow::{Context, Result, bail};
use serde_json::Value as JsonValue;

fn maybe_string(w: &mut DataWriter, v: Option<&str>) {
    match v { Some(s) => { w.write_bool(true); w.write_string(s); } None => w.write_bool(false) }
}

fn json_object(w: &mut DataWriter, v: Option<&JsonValue>) -> Result<()> {
    let empty = serde_json::Map::new();
    let o = v.and_then(JsonValue::as_object).unwrap_or(&empty);
    w.write_vlq_u64(o.len() as u64);
    for (k, value) in o { w.write_string(k); w.write_json(value)?; }
    Ok(())
}

fn random_seed() -> u64 { crate::worldgen::random::process_u64() }

/// `CelestialCoordinate(Json)` -> (location, planet, satellite).
fn celestial(v: &JsonValue) -> Result<([i32; 3], i32, i32)> {
    match v {
        JsonValue::String(id) if !id.is_empty() && !id.eq_ignore_ascii_case("null") => {
            let parts: Vec<i32> = id.split([' ', '_', ':']).filter(|p| !p.is_empty())
                .map(|p| p.parse::<i32>().with_context(|| format!("CelestialCoordinate '{id}'"))).collect::<Result<_>>()?;
            if parts.len() < 3 { bail!("Error parsing CelestialCoordinate from '{id}'"); }
            Ok(([parts[0], parts[1], parts[2]], parts.get(3).copied().unwrap_or(0), parts.get(4).copied().unwrap_or(0)))
        }
        JsonValue::Object(o) => {
            let l = o.get("location").and_then(JsonValue::as_array).context("CelestialCoordinate location")?;
            let n = |i: usize| l.get(i).and_then(JsonValue::as_i64).unwrap_or(0) as i32;
            let int = |k: &str| o.get(k).and_then(JsonValue::as_i64).unwrap_or(0) as i32;
            Ok(([n(0), n(1), n(2)], int("planet"), int("satellite")))
        }
        _ => Ok(([0, 0, 0], 0, 0)),
    }
}

/// `questParamDetailFromJson` written as `MVariant` (type index 0 = none).
fn write_detail(w: &mut DataWriter, json: &JsonValue) -> Result<()> {
    let s = |k: &str| json.get(k).and_then(JsonValue::as_str);
    match json.get("type").and_then(JsonValue::as_str).context("QuestParam requires 'type'")? {
        "item" => {
            let item = ItemDescriptor::parse(json.get("item").unwrap_or(&JsonValue::Null))?;
            w.write_u8(1);
            w.write_string(item.name());
            w.write_json(item.parameters())?;
        }
        "itemTag" => { w.write_u8(2); w.write_string(s("tag").context("itemTag requires 'tag'")?); }
        "itemList" => {
            w.write_u8(3);
            let items = json.get("items").and_then(JsonValue::as_array).cloned().unwrap_or_default();
            w.write_vlq_u64(items.len() as u64);
            for item in &items { ItemDescriptor::parse(item)?.write(w)?; }
        }
        "entity" => {
            w.write_u8(4);
            maybe_string(w, s("uniqueId"));
            maybe_string(w, s("species"));
            match s("gender") {
                Some(g) => { w.write_bool(true); w.write_u8(if g.eq_ignore_ascii_case("female") { 1 } else { 0 }); }
                None => w.write_bool(false),
            }
        }
        "location" => {
            w.write_u8(5);
            maybe_string(w, s("uniqueId"));
            let r = json.get("region").and_then(JsonValue::as_array).context("location requires 'region'")?;
            for i in 0..4 { w.write_f32(r.get(i).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32); }
        }
        "monsterType" => {
            w.write_u8(6);
            w.write_string(s("typeName").context("monsterType requires 'typeName'")?);
            json_object(w, json.get("parameters"))?;
        }
        "npcType" => {
            w.write_u8(7);
            w.write_string(s("species").context("npcType requires 'species'")?);
            w.write_string(s("typeName").context("npcType requires 'typeName'")?);
            json_object(w, json.get("parameters"))?;
            match json.get("seed").and_then(JsonValue::as_u64) {
                Some(seed) => { w.write_bool(true); w.write_u64(seed); }
                None => w.write_bool(false),
            }
        }
        "coordinate" => {
            w.write_u8(8);
            let (l, planet, satellite) = celestial(json.get("coordinate").unwrap_or(&JsonValue::Null))?;
            for v in l { w.write_i32(v); }
            w.write_i32(planet);
            w.write_i32(satellite);
        }
        "json" => { w.write_u8(9); w.write_json(json)?; }
        "noDetail" => w.write_u8(0),
        other => bail!("Invalid QuestParam type {other}"),
    }
    Ok(())
}

/// `QuestDescriptor::fromJson` + DataStream.
fn write_quest(w: &mut DataWriter, json: &JsonValue) -> Result<()> {
    if let Some(id) = json.as_str() {
        w.write_string(id);
        w.write_string(id);
        w.write_vlq_u64(0);
        w.write_u64(random_seed());
        return Ok(());
    }
    w.write_string(json.get("questId").and_then(JsonValue::as_str).context("quest requires questId")?);
    w.write_string(json.get("templateId").and_then(JsonValue::as_str).context("quest requires templateId")?);
    let empty = serde_json::Map::new();
    let parameters = json.get("parameters").and_then(JsonValue::as_object).unwrap_or(&empty);
    w.write_vlq_u64(parameters.len() as u64);
    for (name, param) in parameters {
        w.write_string(name);
        write_detail(w, param)?;
        maybe_string(w, param.get("name").and_then(JsonValue::as_str));
        match param.get("portrait").filter(|p| !p.is_null()) {
            Some(p) => { w.write_bool(true); w.write_json(p)?; }
            None => w.write_bool(false),
        }
        maybe_string(w, param.get("indicator").and_then(JsonValue::as_str));
    }
    w.write_u64(json.get("seed").and_then(JsonValue::as_u64).unwrap_or_else(random_seed));
    Ok(())
}

/// `List<QuestArcDescriptor>` from the Lua `setOfferedQuests` argument
/// (nil = empty). Each entry is an arc `{quests, stagehandUniqueId}` or a
/// single quest descriptor.
pub fn encode_offered_quests(list: Option<&JsonValue>) -> Result<Vec<u8>> {
    let entries = match list {
        None | Some(JsonValue::Null) => Vec::new(),
        Some(JsonValue::Object(o)) if o.is_empty() => Vec::new(),
        Some(JsonValue::Array(a)) => a.clone(),
        Some(_) => bail!("setOfferedQuests requires a list"),
    };
    let mut w = DataWriter::new();
    w.write_vlq_u64(entries.len() as u64);
    for arc in &entries {
        if let Some(quests) = arc.get("quests").filter(|_| arc.is_object()) {
            let quests = quests.as_array().context("quest arc 'quests' must be a list")?;
            w.write_vlq_u64(quests.len() as u64);
            for quest in quests { write_quest(&mut w, quest)?; }
            maybe_string(&mut w, arc.get("stagehandUniqueId").and_then(JsonValue::as_str));
        } else {
            w.write_vlq_u64(1);
            write_quest(&mut w, arc)?;
            w.write_bool(false);
        }
    }
    Ok(w.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn quest_arc_layout() {
        let bytes = encode_offered_quests(Some(&json!([{"questId": "q", "templateId": "t", "seed": 7,
            "parameters": {"giver": {"type": "entity", "uniqueId": "u", "name": "Bob"}}}]))).unwrap();
        // 1 arc, 1 quest, "q", "t", 1 param "giver", Entity(4) Some("u") None None, name Some("Bob"),
        // no portrait, no indicator, seed 7, no stagehand.
        let expected: Vec<u8> = [vec![1, 1, 1, b'q', 1, b't', 1, 5], b"giver".to_vec(), vec![4, 1, 1, b'u', 0, 0, 1, 3],
            b"Bob".to_vec(), vec![0, 0], 7u64.to_be_bytes().to_vec(), vec![0]].concat();
        assert_eq!(bytes, expected);
        assert_eq!(encode_offered_quests(None).unwrap(), vec![0]);
    }
}
