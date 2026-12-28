//! Vanilla JSON <-> Lua conversion and `j*` container helpers.
//!
//! Starbound does not use a normal serde table conversion.  JSON null becomes
//! Lua nil, while JSON arrays/objects carry hidden `__nils` and `__typehint`
//! metadata so explicit null entries and empty container types can round-trip.

use mlua::{Lua, Table, Value as LuaValue};
use serde_json::{Map as JsonMap, Number as JsonNumber, Value as JsonValue};
use std::collections::BTreeMap;

const TYPE_HINT_ARRAY: i64 = 1;
const TYPE_HINT_OBJECT: i64 = 2;

pub fn install_json_helpers(lua: &Lua) -> mlua::Result<()> {
    let globals = lua.globals();
    globals.set("jarray", lua.create_function(|lua, ()| {
        json_to_lua(lua, &JsonValue::Array(Vec::new()))
    })?)?;
    globals.set("jobject", lua.create_function(|lua, ()| {
        json_to_lua(lua, &JsonValue::Object(JsonMap::new()))
    })?)?;
    globals.set("jremove", lua.create_function(|_, (table, key): (Table, LuaValue)| {
        if let Some(meta) = table.metatable() {
            if let Ok(nils) = meta.raw_get::<Table>("__nils") {
                nils.raw_set(key.clone(), LuaValue::Nil)?;
            }
        }
        table.raw_set(key, LuaValue::Nil)
    })?)?;
    globals.set("jsize", lua.create_function(|_, table: Table| {
        json_container_size(&table)
    })?)?;
    globals.set("jresize", lua.create_function(|_, (table, target): (Table, usize)| {
        resize_json_container(&table, target)
    })?)?;
    Ok(())
}

pub fn json_to_lua(lua: &Lua, value: &JsonValue) -> mlua::Result<LuaValue> {
    json_to_lua_inner(lua, value)
}

fn json_to_lua_inner(lua: &Lua, value: &JsonValue) -> mlua::Result<LuaValue> {
    match value {
        JsonValue::Null => Ok(LuaValue::Nil),
        JsonValue::Bool(value) => Ok(LuaValue::Boolean(*value)),
        JsonValue::Number(value) => number_to_lua(value.clone()),
        JsonValue::String(value) => Ok(LuaValue::String(lua.create_string(value)?)),
        JsonValue::Array(values) => {
            let table = create_json_container(lua, TYPE_HINT_ARRAY)?;
            let meta = table.metatable().expect("JSON container metatable");
            let nils: Table = meta.raw_get("__nils")?;
            for (index, value) in values.iter().enumerate() {
                let key = (index + 1) as i64;
                if value.is_null() {
                    nils.raw_set(key, 0)?;
                } else {
                    table.raw_set(key, json_to_lua_inner(lua, value)?)?;
                }
            }
            Ok(LuaValue::Table(table))
        }
        JsonValue::Object(values) => {
            let table = create_json_container(lua, TYPE_HINT_OBJECT)?;
            let meta = table.metatable().expect("JSON container metatable");
            let nils: Table = meta.raw_get("__nils")?;
            for (key, value) in values {
                if value.is_null() {
                    nils.raw_set(key.as_str(), 0)?;
                } else {
                    table.raw_set(key.as_str(), json_to_lua_inner(lua, value)?)?;
                }
            }
            Ok(LuaValue::Table(table))
        }
    }
}

fn number_to_lua(value: JsonNumber) -> mlua::Result<LuaValue> {
    if let Some(value) = value.as_i64() {
        Ok(LuaValue::Integer(value))
    } else if let Some(value) = value.as_f64().map(crate::assets::star_json::non_finite_from_json) {
        Ok(LuaValue::Number(value))
    } else {
        Err(mlua::Error::external("JSON number cannot be represented by Vanilla Lua"))
    }
}

fn create_json_container(lua: &Lua, type_hint: i64) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    let meta = lua.create_table()?;
    let nils = lua.create_table()?;
    meta.raw_set("__nils", nils)?;
    meta.raw_set("__typehint", type_hint)?;
    meta.raw_set(
        "__newindex",
        lua.create_function(|_, (table, key, value): (Table, LuaValue, LuaValue)| {
            if let Some(meta) = table.metatable() {
                if let Ok(nils) = meta.raw_get::<Table>("__nils") {
                    if matches!(value, LuaValue::Nil) {
                        nils.raw_set(key.clone(), 0)?;
                    } else {
                        nils.raw_set(key.clone(), LuaValue::Nil)?;
                    }
                }
            }
            table.raw_set(key, value)
        })?,
    )?;
    table.set_metatable(Some(meta))?;
    Ok(table)
}

pub fn lua_to_json(value: LuaValue) -> mlua::Result<JsonValue> {
    lua_to_json_inner(value)
}

fn lua_to_json_inner(value: LuaValue) -> mlua::Result<JsonValue> {
    match value {
        LuaValue::Nil => Ok(JsonValue::Null),
        LuaValue::Boolean(value) => Ok(JsonValue::Bool(value)),
        LuaValue::Integer(value) => Ok(JsonValue::Number(value.into())),
        LuaValue::Number(value) => JsonNumber::from_f64(crate::assets::star_json::non_finite_to_json(value))
            .map(JsonValue::Number)
            .ok_or_else(|| mlua::Error::external("non-finite Lua number cannot be converted to JSON")),
        LuaValue::String(value) => Ok(JsonValue::String(value.to_str()?.to_string())),
        LuaValue::Table(table) => table_to_json_container(&table),
        other => Err(mlua::Error::external(format!(
            "Lua value {other:?} cannot be converted to Vanilla JSON"
        ))),
    }
}

fn table_to_json_container(table: &Table) -> mlua::Result<JsonValue> {
    let mut string_entries = JsonMap::new();
    let mut integer_entries = BTreeMap::<i64, JsonValue>::new();
    let mut type_hint = 0i64;

    if let Some(meta) = table.metatable() {
        type_hint = meta.raw_get::<Option<i64>>("__typehint")?.unwrap_or(0);
        if let Ok(nils) = meta.raw_get::<Table>("__nils") {
            for pair in nils.pairs::<LuaValue, LuaValue>() {
                let (key, _) = pair?;
                insert_json_entry(&mut string_entries, &mut integer_entries, key, JsonValue::Null)?;
            }
        }
    }

    for pair in table.clone().pairs::<LuaValue, LuaValue>() {
        let (key, value) = pair?;
        let value = lua_to_json_inner(value)?;
        insert_json_entry(&mut string_entries, &mut integer_entries, key, value)?;
    }

    let contiguous_positive = !integer_entries.is_empty()
        && integer_entries.keys().all(|index| *index > 0)
        && integer_entries.keys().next_back().copied() == Some(integer_entries.len() as i64);
    let interpret_as_array = string_entries.is_empty()
        && (type_hint == TYPE_HINT_ARRAY || (type_hint != TYPE_HINT_OBJECT && contiguous_positive));

    if interpret_as_array {
        let highest = integer_entries.keys().next_back().copied().unwrap_or(0).max(0) as usize;
        let mut output = vec![JsonValue::Null; highest];
        for (index, value) in integer_entries {
            if index <= 0 {
                return Err(mlua::Error::external("Vanilla JSON array contains a non-positive integer key"));
            }
            let slot = usize::try_from(index - 1).map_err(mlua::Error::external)?;
            if slot >= output.len() {
                output.resize(slot + 1, JsonValue::Null);
            }
            output[slot] = value;
        }
        Ok(JsonValue::Array(output))
    } else {
        for (index, value) in integer_entries {
            string_entries.insert(index.to_string(), value);
        }
        Ok(JsonValue::Object(string_entries))
    }
}

fn insert_json_entry(
    strings: &mut JsonMap<String, JsonValue>,
    integers: &mut BTreeMap<i64, JsonValue>,
    key: LuaValue,
    value: JsonValue,
) -> mlua::Result<()> {
    if let Some(index) = as_integer(&key) {
        integers.insert(index, value);
        return Ok(());
    }
    match key {
        LuaValue::String(key) => {
            strings.insert(key.to_str()?.to_string(), value);
            Ok(())
        }
        other => Err(mlua::Error::external(format!(
            "Lua table key {other:?} cannot be converted to a JSON key"
        ))),
    }
}

fn as_integer(value: &LuaValue) -> Option<i64> {
    match value {
        LuaValue::Integer(value) => Some(*value),
        LuaValue::Number(value)
            if value.is_finite()
                && value.fract() == 0.0
                && *value >= i64::MIN as f64
                && *value <= i64::MAX as f64 => Some(*value as i64),
        LuaValue::String(value) => value.to_str().ok()?.parse::<i64>().ok(),
        _ => None,
    }
}

fn json_container_size(table: &Table) -> mlua::Result<usize> {
    let mut element_count = 0usize;
    let mut highest_index = 0usize;
    let mut hint_list = false;

    if let Some(meta) = table.metatable() {
        hint_list = meta.raw_get::<Option<i64>>("__typehint")? == Some(TYPE_HINT_ARRAY);
        if let Ok(nils) = meta.raw_get::<Table>("__nils") {
            for pair in nils.pairs::<LuaValue, LuaValue>() {
                let (key, _) = pair?;
                match as_integer(&key) {
                    Some(index) if index >= 0 => highest_index = highest_index.max(index as usize),
                    _ => hint_list = false,
                }
                element_count = element_count.saturating_add(1);
            }
        }
    }

    for pair in table.clone().pairs::<LuaValue, LuaValue>() {
        let (key, _) = pair?;
        match as_integer(&key) {
            Some(index) if index >= 0 => highest_index = highest_index.max(index as usize),
            _ => hint_list = false,
        }
        element_count = element_count.saturating_add(1);
    }

    Ok(if hint_list { highest_index } else { element_count })
}

fn resize_json_container(table: &Table, target: usize) -> mlua::Result<()> {
    if let Some(meta) = table.metatable() {
        if let Ok(nils) = meta.raw_get::<Table>("__nils") {
            let mut remove = Vec::new();
            for pair in nils.clone().pairs::<LuaValue, LuaValue>() {
                let (key, _) = pair?;
                if as_integer(&key).is_some_and(|index| index > 0 && index as usize > target) {
                    remove.push(key);
                }
            }
            for key in remove {
                nils.raw_set(key, LuaValue::Nil)?;
            }
        }
    }

    let mut remove = Vec::new();
    for pair in table.clone().pairs::<LuaValue, LuaValue>() {
        let (key, _) = pair?;
        if as_integer(&key).is_some_and(|index| index > 0 && index as usize > target) {
            remove.push(key);
        }
    }
    for key in remove {
        table.raw_set(key, LuaValue::Nil)?;
    }

    // Vanilla calls `table.set(size, table.get(size))`; on a JSON container an
    // absent target key therefore passes nil through __newindex and records a
    // hidden null marker, padding the logical array to the requested size.
    let target_key = target as i64;
    let value = table.get::<LuaValue>(target_key)?;
    table.set(target_key, value)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn null_array_entries_and_empty_container_types_round_trip() {
        let lua = Lua::new();
        install_json_helpers(&lua).unwrap();
        for value in [json!([]), json!({}), json!([1, null, 3]), json!({"a": null})] {
            let lua_value = json_to_lua(&lua, &value).unwrap();
            assert_eq!(lua_to_json(lua_value).unwrap(), value);
        }
    }

    #[test]
    fn json_null_is_lua_nil() {
        let lua = Lua::new();
        assert!(matches!(json_to_lua(&lua, &JsonValue::Null).unwrap(), LuaValue::Nil));
    }

    #[test]
    fn jresize_pads_array_with_hidden_nulls() {
        let lua = Lua::new();
        install_json_helpers(&lua).unwrap();
        lua.load("local a=jarray(); jresize(a,3); return a").eval::<LuaValue>()
            .map(|value| assert_eq!(lua_to_json(value).unwrap(), json!([null,null,null])))
            .unwrap();
    }
}
