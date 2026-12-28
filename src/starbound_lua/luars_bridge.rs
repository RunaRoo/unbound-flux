//! Direct Lua <-> Starbound JSON value conversion for the RustLua (`luars`) VM.
//!
//! Replaces the previous text round-trip (Lua-side JSON encoder/decoder plus
//! `serde_json` string parsing on every host call) with a direct walk over Lua
//! values. The container rules are a port of Vanilla
//! `LuaDetail::tableToJsonContainer` / `LuaDetail::jsonContainerToTable`:
//!
//!
//! * a container metatable carries `__typehint` (1 = array, 2 = object),
//!   `__nils` (keys explicitly holding JSON null) and a `__newindex` that keeps
//!   `__nils` in sync;
//! * a table is a list when it has no string keys and either hints "array" or
//!   (without an "object" hint) its integer keys are exactly `1..=n`;
//! * otherwise integer keys become object keys via `toString`.
//!
//! Lua integers stay JSON integers and Lua floats stay JSON floats.

use ::luars::{LuaResult, LuaState, LuaValue};
use serde_json::{Map as JsonMap, Number, Value as JsonValue};
use std::collections::BTreeMap;

/// Lua global holding the shared container `__newindex` function. Defined by
/// the Starbound RustLua prelude.
pub(crate) const CONTAINER_NEWINDEX_GLOBAL: &str = "__sb_container_newindex";

/// Nesting guard. Vanilla recurses without a limit; a self-referencing table
/// would overflow its C stack. Fail cleanly instead.
const MAX_DEPTH: usize = 256;

const TYPEHINT_ARRAY: i64 = 1;
const TYPEHINT_OBJECT: i64 = 2;

/// Interned metatable key strings, created once per conversion.
pub(crate) struct ContainerKeys {
    typehint: LuaValue,
    nils: LuaValue,
    newindex: LuaValue,
}

impl ContainerKeys {
    pub(crate) fn new(state: &mut LuaState) -> LuaResult<Self> {
        Ok(Self {
            typehint: state.create_string("__typehint")?,
            nils: state.create_string("__nils")?,
            newindex: state.create_string("__newindex")?,
        })
    }
}

/// `LuaConverter<Json>::to`. Functions, threads and userdata are not JSON.
pub(crate) fn lua_to_json(value: &LuaValue, keys: &ContainerKeys) -> Result<JsonValue, String> {
    lua_to_json_at(value, keys, 0)
}

fn lua_to_json_at(value: &LuaValue, keys: &ContainerKeys, depth: usize) -> Result<JsonValue, String> {
    if value.is_nil() {
        return Ok(JsonValue::Null);
    }
    if value.is_boolean() {
        return Ok(JsonValue::Bool(value.as_bool().unwrap_or(false)));
    }
    if value.is_integer() {
        return Ok(JsonValue::from(value.as_integer().unwrap_or(0)));
    }
    if value.is_float() {
        let number = value.as_number().unwrap_or(f64::NAN);
        return Number::from_f64(crate::assets::star_json::non_finite_to_json(number))
            .map(JsonValue::Number)
            .ok_or_else(|| format!("cannot convert non-finite Lua number {number} to Starbound JSON"));
    }
    if value.is_string() {
        return Ok(JsonValue::String(lua_string(value)));
    }
    if value.is_table() {
        if depth >= MAX_DEPTH {
            return Err("Lua table nesting too deep (cyclic table?) for Starbound JSON".to_owned());
        }
        return table_to_json(value, keys, depth);
    }
    Err(format!("cannot convert Lua {} to Starbound JSON", value.type_name()))
}

fn lua_string(value: &LuaValue) -> String {
    match value.as_str() {
        Some(text) => text.to_owned(),
        None => value
            .as_bytes()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .unwrap_or_default(),
    }
}

enum EntryKey {
    Int(i64),
    Str(String),
}

fn entry_key(key: &LuaValue) -> Result<EntryKey, String> {
    // Vanilla asInteger(): integers and integral floats are integer keys.
    if key.is_integer() {
        return Ok(EntryKey::Int(key.as_integer().unwrap_or(0)));
    }
    if key.is_float() {
        let number = key.as_number().unwrap_or(f64::NAN);
        if number.is_finite() && number.fract() == 0.0 && number.abs() < 9.0e15 {
            return Ok(EntryKey::Int(number as i64));
        }
        return Ok(EntryKey::Str(crate::starbound_lua::convert::float_text(number)));
    }
    if key.is_string() {
        let text = lua_string(key);
        return Ok(match text.parse() { Ok(index) => EntryKey::Int(index), Err(_) => EntryKey::Str(text) });
    }
    Err(format!("Starbound JSON object key cannot be a Lua {}", key.type_name()))
}

fn table_to_json(value: &LuaValue, keys: &ContainerKeys, depth: usize) -> Result<JsonValue, String> {
    let table = value.as_table().ok_or("Lua table disappeared during JSON conversion")?;
    let mut type_hint = 0i64;
    let mut int_entries: BTreeMap<i64, JsonValue> = BTreeMap::new();
    let mut string_entries: BTreeMap<String, JsonValue> = BTreeMap::new();

    if let Some(metatable) = table.get_metatable() {
        if let Some(metatable) = metatable.as_table() {
            if let Some(hint) = metatable.raw_get(&keys.typehint) {
                if let Some(hint) = hint.as_integer() { type_hint = hint; }
            }
            if let Some(nils) = metatable.raw_get(&keys.nils) {
                if let Some(nils) = nils.as_table() {
                    for (key, _) in nils.iter_all() {
                        match entry_key(&key)? {
                            EntryKey::Int(index) => { int_entries.insert(index, JsonValue::Null); }
                            EntryKey::Str(name) => { string_entries.insert(name, JsonValue::Null); }
                        }
                    }
                }
            }
        }
    }

    for (key, entry) in table.iter_all() {
        if entry.is_nil() { continue; }
        let converted = lua_to_json_at(&entry, keys, depth + 1)?;
        match entry_key(&key)? {
            EntryKey::Int(index) => { int_entries.insert(index, converted); }
            EntryKey::Str(name) => { string_entries.insert(name, converted); }
        }
    }

    let highest = int_entries.keys().next_back().copied();
    let as_list = string_entries.is_empty()
        && (type_hint == TYPEHINT_ARRAY
            || (type_hint != TYPEHINT_OBJECT
                && highest.is_some_and(|highest| highest == int_entries.len() as i64)));
    if as_list {
        let mut list: Vec<JsonValue> = Vec::with_capacity(int_entries.len());
        for (index, entry) in int_entries {
            // JsonArray::set(index - 1): pads with null. Non-positive keys
            // cannot be represented in a list.
            if index < 1 { continue; }
            let slot = (index - 1) as usize;
            if slot > list.len().saturating_add(1 << 20) {
                return Err(format!("Starbound JSON array index {index} is too sparse"));
            }
            if list.len() <= slot { list.resize(slot + 1, JsonValue::Null); }
            list[slot] = entry;
        }
        return Ok(JsonValue::Array(list));
    }
    for (index, entry) in int_entries {
        string_entries.insert(index.to_string(), entry);
    }
    let mut object = JsonMap::with_capacity(string_entries.len());
    for (name, entry) in string_entries { object.insert(name, entry); }
    Ok(JsonValue::Object(object))
}

/// `LuaConverter<Json>::from`. Containers receive the Starbound container
/// metatable so later re-conversion preserves array/object and null entries.
pub(crate) fn json_to_lua(state: &mut LuaState, value: &JsonValue, keys: &ContainerKeys) -> LuaResult<LuaValue> {
    let newindex = state.get_global_value(CONTAINER_NEWINDEX_GLOBAL)?
        .filter(|value| !value.is_nil())
        .ok_or_else(|| state.error(format!("{CONTAINER_NEWINDEX_GLOBAL} is not installed")))?;
    json_to_lua_with(state, value, keys, newindex)
}

fn json_to_lua_with(state: &mut LuaState, value: &JsonValue, keys: &ContainerKeys, newindex: LuaValue) -> LuaResult<LuaValue> {
    match value {
        JsonValue::Null => Ok(LuaValue::nil()),
        JsonValue::Bool(flag) => Ok(LuaValue::boolean(*flag)),
        JsonValue::Number(number) => Ok(if let Some(integer) = number.as_i64() {
            LuaValue::integer(integer)
        } else if let Some(unsigned) = number.as_u64() {
            // Vanilla Json stores signed 64-bit integers.
            LuaValue::integer(unsigned as i64)
        } else {
            LuaValue::float(crate::assets::star_json::non_finite_from_json(number.as_f64().unwrap_or(f64::NAN)))
        }),
        JsonValue::String(text) => state.create_string(text),
        JsonValue::Array(entries) => {
            let table = state.create_table(entries.len(), 0)?;
            let nils = state.create_table(0, 0)?;
            for (index, entry) in entries.iter().enumerate() {
                let position = index as i64 + 1;
                if entry.is_null() {
                    state.raw_seti(&nils, position, LuaValue::integer(0));
                } else {
                    let converted = json_to_lua_with(state, entry, keys, newindex)?;
                    state.raw_seti(&table, position, converted);
                }
            }
            attach_container_metatable(state, table, nils, TYPEHINT_ARRAY, keys, newindex)
        }
        JsonValue::Object(entries) => {
            let table = state.create_table(0, entries.len())?;
            let nils = state.create_table(0, 0)?;
            for (name, entry) in entries {
                let key = state.create_string(name)?;
                if entry.is_null() {
                    state.raw_set(&nils, key, LuaValue::integer(0));
                } else {
                    let converted = json_to_lua_with(state, entry, keys, newindex)?;
                    state.raw_set(&table, key, converted);
                }
            }
            attach_container_metatable(state, table, nils, TYPEHINT_OBJECT, keys, newindex)
        }
    }
}

fn attach_container_metatable(
    state: &mut LuaState,
    table: LuaValue,
    nils: LuaValue,
    type_hint: i64,
    keys: &ContainerKeys,
    newindex: LuaValue,
) -> LuaResult<LuaValue> {
    let metatable = state.create_table(0, 3)?;
    state.raw_set(&metatable, keys.nils, nils);
    state.raw_set(&metatable, keys.newindex, newindex);
    state.raw_set(&metatable, keys.typehint, LuaValue::integer(type_hint));
    let table_ref = state.to_table_ref(table)
        .ok_or_else(|| state.error("Starbound JSON container is not a table".to_owned()))?;
    let metatable_ref = state.to_table_ref(metatable)
        .ok_or_else(|| state.error("Starbound JSON container metatable is not a table".to_owned()))?;
    table_ref.set_metatable(Some(&metatable_ref))?;
    Ok(table)
}

/// Collect Lua call arguments `first..=arg_count` as JSON (nil -> null).
pub(crate) fn arguments_to_json(state: &mut LuaState, first: usize, keys: &ContainerKeys) -> Result<Vec<JsonValue>, String> {
    let count = state.arg_count();
    let mut arguments = Vec::with_capacity(count.saturating_sub(first - 1));
    for index in first..=count {
        let value = state.get_arg(index).unwrap_or_else(LuaValue::nil);
        arguments.push(lua_to_json(&value, keys).map_err(|error| format!("argument {}: {error}", index + 1 - first))?);
    }
    Ok(arguments)
}

/// Register native `__sb_native_json_encode` / `__sb_native_json_decode`.
/// The prelude prefers them over its Lua fallbacks.
pub(crate) fn install_native_json(lua: &mut ::luars::Lua) -> LuaResult<()> {
    let global = lua.global_state_mut();
    global.register_function("__sb_native_json_encode", |state: &mut LuaState| {
        let value = state.get_arg(1).unwrap_or_else(LuaValue::nil);
        let keys = ContainerKeys::new(state)?;
        let json = lua_to_json(&value, &keys).map_err(|error| state.error(error))?;
        let text = serde_json::to_string(&json).map_err(|error| state.error(format!("JSON encode: {error}")))?;
        let text = state.create_string(&text)?;
        state.push_value(text)?;
        Ok(1)
    })?;
    global.register_function("__sb_native_json_decode", |state: &mut LuaState| {
        let source = state.get_arg(1).unwrap_or_else(LuaValue::nil);
        if !source.is_string() {
            return Err(state.error(format!("JSON decode expects a string, got {}", source.type_name())));
        }
        let parsed: JsonValue = match source.as_str() {
            Some(text) => serde_json::from_str(text),
            None => serde_json::from_slice(source.as_bytes().unwrap_or_default()),
        }
        .map_err(|error| state.error(format!("invalid JSON: {error}")))?;
        let keys = ContainerKeys::new(state)?;
        let value = json_to_lua(state, &parsed, &keys)?;
        state.push_value(value)?;
        Ok(1)
    })?;
    Ok(())
}

/// `__sb_native_asset_json(path)`: true and the value of `root.assetJson`,
/// or false when it cannot be read.
pub(crate) fn install_asset_json(lua: &mut ::luars::Lua, assets: std::sync::Arc<crate::assets::AssetDatabase>) -> LuaResult<()> {
    lua.global_state_mut().register_function("__sb_native_asset_json", move |state: &mut LuaState| {
        let path = state.get_arg(1).and_then(|value| value.as_str().map(str::to_owned));
        let read = path.and_then(|path| crate::starbound_lua::guard::callback("root.assetJson", || assets.read_json(&path)).ok());
        let Some(json) = read else {
            state.push_value(LuaValue::boolean(false))?;
            return Ok(1);
        };
        let keys = ContainerKeys::new(state)?;
        let value = json_to_lua(state, &json, &keys)?;
        state.push_value(LuaValue::boolean(true))?;
        state.push_value(value)?;
        Ok(2)
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::install_native_json;
    use crate::starbound_lua::convert::float_text;
    use ::luars::{Lua, LuaApi, SafeOption, Stdlib};

    fn vm() -> Lua {
        let mut lua = Lua::new(SafeOption::default());
        lua.open_stdlib(Stdlib::All).unwrap();
        install_native_json(&mut lua).unwrap();
        lua.register_function("__sb_root_names", |_arg: String| {
            Ok::<String, ::luars::LuaError>(r#"{"ok":true,"value":[]}"#.to_owned())
        })
        .unwrap();
        lua.load(crate::starbound_lua::luars::STARBOUND_LUARS_PRELUDE).exec().unwrap();
        lua
    }

    #[test]
    fn string_library_coerces_numbers_like_lua53() {
        // /stagehands/messenger.lua: string.find(table.concat(ids, ","), id)
        let mut lua = vm();
        let ok: bool = lua.load(r#"
            assert(string.find("12,345", 345) == 4)
            assert(not string.find("12,34", 345))
            assert(string.match(1234, 23) == "23")
            assert(string.sub(12345, 2, 3) == "23" and string.len(100) == 3)
            assert(string.rep(7, 3) == "777" and string.rep("a", 2, 0) == "a0a")
            local n = 0
            for d in string.gmatch(101, 1) do n = n + 1 end
            assert(n == 2)
            return true
        "#).eval().unwrap();
        assert!(ok);
    }

    #[test]
    fn native_json_round_trips_vanilla_containers() {
        let mut lua = vm();
        let encoded: String = lua.load(r#"
            local v = __sb_native_json_decode('{"a":[1,null,3],"b":{},"c":[],"d":2.5,"e":7,"f":null}')
            assert(v.a[2] == nil and v.a[3] == 3 and jsize(v.a) == 3)
            assert(math.type(v.e) == 'integer' and math.type(v.d) == 'float')
            v.g = jarray()
            return __sb_native_json_encode(v)
        "#).eval().unwrap();
        assert_eq!(encoded, r#"{"a":[1,null,3],"b":{},"c":[],"d":2.5,"e":7,"f":null,"g":[]}"#);
    }

    #[test]
    fn a_nil_written_into_a_container_is_a_json_null() {
        let mut lua = vm();
        let encoded: String = lua.load(r#"
            local a, b, key = jobject(), jobject(), 'x'
            a.x = nil
            b[key] = nil
            return __sb_native_json_encode({a, b})
        "#).eval().unwrap();
        assert_eq!(encoded, r#"[{"x":null},{"x":null}]"#);
    }

    #[test]
    fn native_json_infers_plain_tables_like_vanilla() {
        let mut lua = vm();
        let encoded: String = lua.load(r#"
            return __sb_native_json_encode({{1, 2, 3}, {[1] = 'x', [3] = 'y'}, {}, {k = true}, 1.0})
        "#).eval().unwrap();
        assert_eq!(encoded, r#"[[1,2,3],{"1":"x","3":"y"},{},{"k":true},1.0]"#);
        let failed: bool = lua.load("return not pcall(__sb_native_json_encode, {print})").eval().unwrap();
        assert!(failed, "functions are not JSON");
    }

    #[test]
    fn float_keys_follow_lua_tostring() {
        assert_eq!(float_text(0.5), "0.5");
        assert_eq!(float_text(-2.25), "-2.25");
        assert_eq!(float_text(1.0e20), "1e+20");
        assert_eq!(float_text(0.1), "0.1");
    }
}
