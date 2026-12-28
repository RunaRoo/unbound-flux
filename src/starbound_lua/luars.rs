//! Pure-Rust (`luars`) adapter for the canonical Starbound gameplay Lua API.
//!
//! The adapter intentionally owns no gameplay semantics.  It transports Lua
//! values through Starbound-compatible JSON containers into `StarboundBaseHost`
//! and keeps only VM-identity objects (RandomSource / PerlinSource) locally.

use crate::{
    item::ItemDatabase,
    starbound_lua::{
        host::{perlin_seed, vanilla_u64_from_json, StarboundBaseHost, StarboundRootHost},
        require::AssetLuaModuleCache,
    },
    worldgen::{
        perlin::Perlin,
        random::{process_u64, RandomSource},
    },
};
use anyhow::{bail, Context, Result};
use luars::{Lua, LuaApi, SafeOption, Stdlib};
use serde::Serialize;
use serde_json::{json, Value as JsonValue};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[cfg(test)]
mod aging_tests;

macro_rules! register_host {
    ($lua:expr, $name:expr, $callback:expr) => {{
        lua_call($lua, &format!("register Starbound Lua host function {}", $name), move |lua| {
            lua.register_function($name, $callback)
        })
    }};
}

#[derive(Default)]
struct VmObjects {
    next_id: u64,
    random: BTreeMap<u64, RandomSource>,
    perlin: BTreeMap<u64, Perlin>,
}

impl VmObjects {
    fn allocate(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }
}

/// Vanilla's ItemDatabase keeps one LuaRoot for item scripts and gives every
/// call its own context. Setting an engine up costs more than most item
/// scripts, so a thread keeps one as well.
struct ItemVm {
    lua: Lua,
    items: ItemDatabase,
    uses: u32,
}

/// Random and noise sources stay in the engine that made them: start anew
/// after this many items.
const ITEM_VM_USES: u32 = 256;

thread_local! {
    static ITEM_VM: RefCell<Option<ItemVm>> = const { RefCell::new(None) };
}

/// Run `call` in a new item context: fresh globals, modules and libraries.
fn with_item_context<R>(items: &ItemDatabase, call: impl FnOnce(&mut Lua) -> Result<R>) -> Result<R> {
    // Taken out for the call: an item script that creates another scripted
    // item gets an engine of its own.
    let kept = ITEM_VM.with(|slot| slot.borrow_mut().take())
        .filter(|vm| vm.uses < ITEM_VM_USES && vm.items.is_same_database(items));
    let mut vm = match kept {
        Some(vm) => vm,
        None => {
            let mut lua = Lua::new(SafeOption::default());
            lua_call(&mut lua, "open RustLua standard library", |lua| lua.open_stdlib(Stdlib::All))?;
            install_gameplay_base(&mut lua, StarboundRootHost::bootstrap(StarboundBaseHost::from_item_database(items)))?;
            ItemVm { lua, items: items.clone(), uses: 0 }
        }
    };
    lua_call(&mut vm.lua, "start an item script context", |lua| {
        lua.call_global1::<_, String>("__sb_new_item_context", String::new())
    })?;
    // An engine whose script failed is not used again.
    let result = call(&mut vm.lua)?;
    vm.uses += 1;
    ITEM_VM.with(|slot| *slot.borrow_mut() = Some(vm));
    Ok(result)
}

/// Free this thread's item script engine and the ItemDatabase it holds.
pub fn release_item_context() { ITEM_VM.with(|slot| slot.borrow_mut().take()); }

/// Execute one Vanilla-style item build script in a context of its own.
/// Immutable source bytes are shared by the ItemDatabase module cache.
#[allow(clippy::too_many_arguments)]
pub fn execute_item_builder(
    items: &ItemDatabase,
    builder_path: &str,
    script: &str,
    directory: &str,
    config: JsonValue,
    parameters: JsonValue,
    level: Option<f64>,
    seed: Option<u64>,
) -> Result<(JsonValue, JsonValue)> {
    let request = serde_json::to_string(&json!({
        "directory": directory,
        "config": config,
        "parameters": parameters,
        "level": level,
        // Vanilla carries uint64 through signed lua_Integer. Preserve the raw
        // 64-bit pattern instead of forcing large seeds through a JSON double.
        "seed": seed.map(|value| value as i64),
    }))
    .context("encode RustLua item builder request")?;

    let response: String = with_item_context(items, |lua| {
        lua_call(lua, &format!("execute item builder source {builder_path}"), |lua| run_item_script(lua, builder_path, script, false))?;
        lua_call(lua, &format!("call build() in {builder_path}"), |lua| lua.call_global1("__sb_execute_item_builder", request))
    })?;
    let response: JsonValue = serde_json::from_str(&response)
        .with_context(|| format!("decode build() result from {builder_path}"))?;
    let config = response
        .get("config")
        .cloned()
        .context("item builder result has no config")?;
    let parameters = response
        .get("parameters")
        .cloned()
        .context("item builder result has no parameters")?;
    if !config.is_object() {
        bail!("item builder build() return value 1 must be a JSON object");
    }
    if !parameters.is_object() {
        bail!("item builder build() return value 2 must be a JSON object");
    }
    Ok((config, parameters))
}

/// Run one script in the VM's sandboxed item context. `component`: a
/// `LuaBaseComponent`, which gives the script a `self` table.
fn run_item_script(lua: &mut Lua, path: &str, source: &str, component: bool) -> luars::LuaResult<()> {
    let request = json!({"path": path, "source": source, "component": component}).to_string();
    lua.call_global1::<_, String>("__sb_run_item_script", request).map(|_| ())
}

/// Vanilla `ItemDatabase::ageItem`: run the item's `itemAgingScripts` and
/// call `ageItem(descriptor, aging)`. `None`: the scripts define no result.
/// `ItemDatabase` constructs a fresh LuaBaseComponent on every call.
pub fn execute_item_aging(
    items: &ItemDatabase,
    scripts: &[(String, std::sync::Arc<str>)],
    descriptor: &JsonValue,
    aging: f64,
) -> Result<Option<JsonValue>> {
    let request = serde_json::to_string(&json!({"item": descriptor, "aging": aging})).context("encode item aging request")?;
    let response: String = with_item_context(items, |lua| {
        for (path, source) in scripts {
            lua_call(lua, &format!("execute item aging script {path}"), |lua| run_item_script(lua, path, source, true))?;
        }
        lua_call(lua, "call ageItem()", |lua| lua.call_global1("__sb_execute_item_aging", request))
    })?;
    let response: JsonValue = serde_json::from_str(&response).context("decode ageItem() result")?;
    if let Some(error) = response.get("uninitError").and_then(JsonValue::as_str) {
        // LuaBaseComponent::uninit logs shutdown errors without discarding an
        // already converted ageItem result.
        tracing::error!(%error, "item aging script uninit failed");
    }
    Ok(response.get("item").filter(|item| !item.is_null()).cloned())
}

pub(crate) fn install_gameplay_base(lua: &mut Lua, host: StarboundRootHost) -> Result<()> {
    install_host_callbacks(lua, host)?;
    lua_call(lua, "install Starbound RustLua compatibility prelude", |lua| {
        lua.load(STARBOUND_LUARS_PRELUDE).exec()
    })
}

fn install_host_callbacks(lua: &mut Lua, host: StarboundRootHost) -> Result<()> {
    crate::starbound_lua::luars_bridge::install_native_json(lua)
        .map_err(|error| anyhow::anyhow!("install native Starbound JSON conversion: {}", lua.get_error_message(error)))?;
    let root_names = host.callbacks().iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
    register_host!(lua, "__sb_root_names", move |_ignored: String| {
        envelope("root", || Ok(root_names.clone()))
    })?;

    crate::starbound_lua::luars_bridge::install_asset_json(lua, Arc::clone(host.assets()))
        .map_err(|error| anyhow::anyhow!("install root.assetJson: {}", lua.get_error_message(error)))?;
    let root_host = host.clone();
    register_host!(lua, "__sb_root_call", move |name: String, args_json: String| {
        envelope(&format!("root.{name}"), || {
            let arguments = decode_argument_array(&args_json)?;
            root_host.call_root(&name, &arguments)
        })
    })?;

    let utility_host = host.clone();
    register_host!(lua, "__sb_utility_call", move |name: String, args_json: String| {
        envelope(&format!("sb.{name}"), || {
            let arguments = decode_argument_array(&args_json)?;
            utility_host.call_utility(&name, &arguments)
        })
    })?;

    let modules: Arc<AssetLuaModuleCache> = Arc::clone(host.modules());
    register_host!(lua, "__sb_load_asset_module", move |module: String| {
        envelope("require", || {
            let module = module.trim();
            let source = modules.source(module)?;
            Ok(json!({"path": module, "source": source.as_ref()}))
        })
    })?;

    let objects = Arc::new(Mutex::new(VmObjects::default()));
    let random_objects = Arc::clone(&objects);
    register_host!(lua, "__sb_random_new", move |seed_json: String| {
        envelope("sb.makeRandomSource", || {
            let seed: JsonValue = serde_json::from_str(&seed_json)
                .context("decode sb.makeRandomSource seed")?;
            let seed = json_optional_u64(&seed, "sb.makeRandomSource seed")?
                .unwrap_or_else(process_u64);
            let mut objects = random_objects
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let id = objects.allocate();
            objects.random.insert(id, RandomSource::new(seed));
            Ok(id)
        })
    })?;

    let random_objects = Arc::clone(&objects);
    register_host!(lua, "__sb_random_call", move |id: u64, method: String, args_json: String| {
        envelope(&format!("RandomSource:{method}"), || {
            let arguments = decode_argument_array(&args_json)?;
            let mut objects = random_objects
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let random = objects
                .random
                .get_mut(&id)
                .with_context(|| format!("unknown RandomSource handle {id}"))?;
            call_random(random, &method, &arguments)
        })
    })?;

    let perlin_objects = Arc::clone(&objects);
    register_host!(lua, "__sb_perlin_new", move |config_json: String| {
        envelope("sb.makePerlinSource", || {
            let config: JsonValue = serde_json::from_str(&config_json)
                .context("decode sb.makePerlinSource config")?;
            let seed = perlin_seed(&config)?;
            let perlin = Perlin::from_json(&config, seed, "sb.makePerlinSource")?;
            let mut objects = perlin_objects
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let id = objects.allocate();
            objects.perlin.insert(id, perlin);
            Ok(id)
        })
    })?;

    let perlin_objects = Arc::clone(&objects);
    register_host!(lua, "__sb_perlin_get", move |id: u64, args_json: String| {
        envelope("PerlinSource:get", || {
            let arguments = decode_argument_array(&args_json)?;
            let objects = perlin_objects
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let perlin = objects
                .perlin
                .get(&id)
                .with_context(|| format!("unknown PerlinSource handle {id}"))?;
            let coordinates = arguments
                .iter()
                .map(|value| {
                    value
                        .as_f64()
                        .context("PerlinSource:get coordinates must be numeric")
                        .map(|value| value as f32)
                })
                .collect::<Result<Vec<_>>>()?;
            let output = match coordinates.as_slice() {
                [x] => perlin.get1(*x),
                [x, y] => perlin.get2(*x, *y),
                [x, y, z] => perlin.get3(*x, *y, *z),
                _ => bail!("PerlinSource:get requires one, two, or three coordinates"),
            };
            Ok(JsonValue::from(output as f64))
        })
    })?;

    Ok(())
}

fn call_random(random: &mut RandomSource, method: &str, arguments: &[JsonValue]) -> Result<JsonValue> {
    match method {
        "init" => {
            random.reseed(
                arguments
                    .first()
                    .map(|value| json_optional_u64(value, "RandomSource:init seed"))
                    .transpose()?
                    .flatten()
                    .unwrap_or_else(process_u64),
            );
            Ok(JsonValue::Null)
        }
        "addEntropy" => {
            random.add_entropy(
                arguments
                    .first()
                    .map(|value| json_optional_u64(value, "RandomSource:addEntropy seed"))
                    .transpose()?
                    .flatten()
                    .unwrap_or_else(process_u64),
            );
            Ok(JsonValue::Null)
        }
        "randu32" => Ok(JsonValue::from(random.u32() as u64)),
        // Vanilla exposes unsigned 64 through Lua's signed integer carrier.
        "randu64" => Ok(JsonValue::from(random.u64() as i64)),
        "randi32" => Ok(JsonValue::from(random.i32() as i64)),
        "randi64" => Ok(JsonValue::from(random.i64())),
        "randb" => Ok(JsonValue::Bool(random.bool())),
        "randf" => match arguments {
            [minimum, maximum] => {
                let minimum = json_number(minimum, "RandomSource:randf minimum")? as f32;
                let maximum = json_number(maximum, "RandomSource:randf maximum")? as f32;
                if maximum < minimum {
                    bail!("Maximum bound in randf must be >= minimum bound!");
                }
                Ok(JsonValue::from(random.f32_range(minimum, maximum) as f64))
            }
            _ => Ok(JsonValue::from(random.f32() as f64)),
        },
        "randd" => match arguments {
            [minimum, maximum] => {
                let minimum = json_number(minimum, "RandomSource:randd minimum")?;
                let maximum = json_number(maximum, "RandomSource:randd maximum")?;
                if maximum < minimum {
                    bail!("Maximum bound in randd must be >= minimum bound!");
                }
                Ok(JsonValue::from(random.f64_range(minimum, maximum)))
            }
            _ => Ok(JsonValue::from(random.f64())),
        },
        // Vanilla's bounds are unsigned: a negative single maximum wraps.
        "randInt" => match arguments {
            [maximum] => Ok(JsonValue::from(random.vanilla_uint(json_i64(maximum, "RandomSource:randInt maximum")? as u64)? as i64)),
            [minimum, maximum, ..] => {
                let minimum = json_i64(minimum, "RandomSource:randInt minimum")?;
                let maximum = json_i64(maximum, "RandomSource:randInt maximum")?;
                if maximum < minimum {
                    bail!("Maximum bound in randInt must be >= minimum bound!");
                }
                Ok(JsonValue::from((random.vanilla_uint(maximum.wrapping_sub(minimum) as u64)? as i64).wrapping_add(minimum)))
            }
            _ => bail!("randInt requires one or two integer bounds"),
        },
        "randUInt" => match arguments {
            [maximum] => Ok(JsonValue::from(random.vanilla_uint(json_u64(maximum, "RandomSource:randUInt maximum")?)? as i64)),
            [minimum, maximum, ..] => {
                let minimum = json_u64(minimum, "RandomSource:randUInt minimum")?;
                let maximum = json_u64(maximum, "RandomSource:randUInt maximum")?;
                if maximum < minimum {
                    bail!("Maximum bound in randUInt must be >= minimum bound!");
                }
                Ok(JsonValue::from(random.vanilla_uint(maximum - minimum)?.wrapping_add(minimum) as i64))
            }
            _ => bail!("randUInt requires one or two unsigned integer bounds"),
        },
        other => bail!("unknown RandomSource method '{other}'"),
    }
}

fn decode_argument_array(source: &str) -> Result<Vec<JsonValue>> {
    let value: JsonValue = serde_json::from_str(source).context("decode Lua host argument JSON")?;
    value
        .as_array()
        .cloned()
        .context("Lua host argument envelope must be a JSON array")
}

fn json_number(value: &JsonValue, label: &str) -> Result<f64> {
    crate::starbound_lua::convert::float(value).with_context(|| format!("{label} must be numeric"))
}

fn json_i64(value: &JsonValue, label: &str) -> Result<i64> {
    crate::starbound_lua::convert::integer(value).with_context(|| format!("{label} must be an integer"))
}

fn json_u64(value: &JsonValue, label: &str) -> Result<u64> {
    vanilla_u64_from_json(value, label)
}

fn json_optional_u64(value: &JsonValue, label: &str) -> Result<Option<u64>> {
    if value.is_null() {
        Ok(None)
    } else {
        json_u64(value, label).map(Some)
    }
}

fn envelope<T: Serialize>(name: &str, call: impl FnOnce() -> Result<T>) -> String {
    match crate::starbound_lua::guard::callback(name, call) {
        Ok(value) => serde_json::to_string(&json!({"ok": true, "value": value}))
            .unwrap_or_else(|error| format!(r#"{{"ok":false,"error":"host response serialization failed: {error}"}}"#)),
        Err(error) => serde_json::to_string(&json!({"ok": false, "error": format!("{error:#}")}))
            .unwrap_or_else(|_| r#"{"ok":false,"error":"host operation failed"}"#.to_owned()),
    }
}

fn lua_call<T>(
    lua: &mut Lua,
    operation: &str,
    call: impl FnOnce(&mut Lua) -> luars::LuaResult<T>,
) -> Result<T> {
    match call(lua) {
        Ok(value) => Ok(value),
        Err(error) => bail!("{operation}: {}", lua.get_error_message(error)),
    }
}

// This prelude mirrors the important StarLua JSON-container rules instead of
// using a truthy script-visible JSON-null sentinel. Null members are stored in
// hidden `__nils`; array/object identity lives in `__typehint`.
pub(crate) const STARBOUND_LUARS_PRELUDE: &str = r#"
-- luars currently tracks a newer Lua language. Starbound Vanilla embeds Lua
-- 5.3, whose C string library accepts numeric values anywhere a string is
-- checked (luaL_checklstring / lua_isstring coercion). Keep that observable
-- behavior for stock assets instead of leaking the backend language version.
do
  local native_gsub = string.gsub
  string.gsub = function(source, pattern, replacement, limit)
    if type(source) == 'number' then source = tostring(source) end
    if type(pattern) == 'number' then pattern = tostring(pattern) end
    if type(replacement) == 'number' then replacement = tostring(replacement) end
    if limit == nil then return native_gsub(source, pattern, replacement) end
    return native_gsub(source, pattern, replacement, limit)
  end
  -- Same coercion for the other luaL_checklstring arguments. The stock
  -- /stagehands/messenger.lua (every dungeon mission area, the Protectorate
  -- included) calls string.find(text, entityId) with a number pattern.
  local function coerce2(name)
    local native = string[name]
    string[name] = function(source, pattern, ...)
      if type(source) == 'number' then source = tostring(source) end
      if type(pattern) == 'number' then pattern = tostring(pattern) end
      return native(source, pattern, ...)
    end
  end
  coerce2('find'); coerce2('match'); coerce2('gmatch')
  local function coerce1(name)
    local native = string[name]
    string[name] = function(source, ...)
      if type(source) == 'number' then source = tostring(source) end
      return native(source, ...)
    end
  end
  coerce1('sub'); coerce1('len'); coerce1('lower'); coerce1('upper')
  coerce1('reverse'); coerce1('byte')
  local native_rep = string.rep
  string.rep = function(source, count, separator)
    if type(source) == 'number' then source = tostring(source) end
    if type(separator) == 'number' then separator = tostring(separator) end
    if separator == nil then return native_rep(source, count) end
    return native_rep(source, count, separator)
  end
end

-- The library tables are shared with every script, as in Vanilla (and `s:foo()`
-- looks in the same `string`), so a script can change them. Flux's own code
-- below and in later preludes works on private copies.
local libraries = {string = string, table = table, math = math, utf8 = utf8, coroutine = coroutine, os = os}
local private = {load = load}
for name, library in pairs(libraries) do
  local copy = {}
  for key, value in pairs(library) do copy[key] = value end
  private[name] = copy
end
__sb_private = private
local string, table, math, utf8, load = private.string, private.table, private.math, private.utf8, private.load

local json_null = {}
local TYPE_ARRAY = 1
local TYPE_OBJECT = 2

local function typehint(value)
  local mt = type(value) == 'table' and getmetatable(value) or nil
  return mt and rawget(mt, '__typehint') or nil
end
local function nils(value)
  local mt = type(value) == 'table' and getmetatable(value) or nil
  return mt and rawget(mt, '__nils') or nil
end
-- Shared container __newindex (Vanilla jsonContainerToTable): keep the
-- metatable's __nils set in sync. Native Rust conversion installs the same
-- function on every container it creates.
local function container_newindex(t, key, value)
  local n = rawget(getmetatable(t), '__nils')
  if value == nil then n[key] = 0 else n[key] = nil end
  rawset(t, key, value)
end
__sb_container_newindex = container_newindex
local function compatible_table(kind)
  return setmetatable({}, {__typehint = kind, __nils = {}, __newindex = container_newindex})
end
function jarray() return compatible_table(TYPE_ARRAY) end
function jobject() return compatible_table(TYPE_OBJECT) end

local function mark_null(t, key)
  local n = nils(t)
  if n then n[key] = true end
  rawset(t, key, nil)
end
local function clear_null(t, key)
  local n = nils(t)
  if n then n[key] = nil end
end

function jremove(value, key)
  if type(value) ~= 'table' then return nil end
  local old = rawget(value, key)
  if old == nil and nils(value) and nils(value)[key] then old = nil end
  clear_null(value, key)
  rawset(value, key, nil)
  return old
end
function jsize(value)
  if type(value) ~= 'table' then return 0 end
  if typehint(value) == TYPE_ARRAY then
    local maximum = 0
    for key, _ in pairs(value) do if type(key) == 'number' and key > maximum then maximum = key end end
    local n = nils(value)
    if n then for key, present in pairs(n) do if present and type(key) == 'number' and key > maximum then maximum = key end end end
    return maximum
  end
  local count, seen = 0, {}
  for key, _ in pairs(value) do seen[key] = true; count = count + 1 end
  local n = nils(value)
  if n then for key, present in pairs(n) do if present and not seen[key] then count = count + 1 end end end
  return count
end
function jresize(value, size)
  if type(value) ~= 'table' then error('jresize expects a table', 2) end
  size = math.max(0, math.floor(size))
  for key, _ in pairs(value) do if type(key) == 'number' and key > size then rawset(value, key, nil) end end
  local n = nils(value)
  if n then for key, _ in pairs(n) do if type(key) == 'number' and key > size then n[key] = nil end end end
  for index = 1, size do
    if rawget(value, index) == nil and not (n and n[index]) then mark_null(value, index) end
  end
  return value
end

local escape_map = {['"']='\\"', ['\\']='\\\\', ['\b']='\\b', ['\f']='\\f', ['\n']='\\n', ['\r']='\\r', ['\t']='\\t'}
local function quote(value)
  return '"' .. value:gsub('[%z\1-\31\\"]', function(character)
    return escape_map[character] or string.format('\\u%04x', string.byte(character))
  end) .. '"'
end
local function encode_value(value, null_member)
  local kind = type(value)
  if value == json_null or (value == nil and null_member) then return 'null' end
  if kind == 'nil' then return 'null' end
  if kind == 'boolean' or kind == 'number' then return tostring(value) end
  if kind == 'string' then return quote(value) end
  if kind ~= 'table' then error('cannot encode Lua type ' .. kind .. ' as Starbound JSON', 3) end
  local hint = typehint(value)
  if hint == nil then
    local count, highest, numeric = 0, 0, true
    for key, _ in pairs(value) do
      if type(key) ~= 'number' or key <= 0 or key ~= math.floor(key) then numeric = false; break end
      count = count + 1; if key > highest then highest = key end
    end
    if numeric and count > 0 and highest == count then hint = TYPE_ARRAY else hint = TYPE_OBJECT end
  end
  if hint == TYPE_ARRAY then
    local count = jsize(value)
    local output = {}
    local n = nils(value)
    for index = 1, count do
      output[#output + 1] = encode_value(rawget(value, index), n and n[index])
    end
    return '[' .. table.concat(output, ',') .. ']'
  end
  local keys, present = {}, {}
  for key, _ in pairs(value) do keys[#keys + 1] = key; present[key] = true end
  local n = nils(value)
  if n then for key, marked in pairs(n) do if marked and not present[key] then keys[#keys + 1] = key end end end
  table.sort(keys, function(a, b) return tostring(a) < tostring(b) end)
  local output = {}
  for _, key in ipairs(keys) do
    if type(key) ~= 'string' then error('JSON object key must be a string', 3) end
    output[#output + 1] = quote(key) .. ':' .. encode_value(rawget(value, key), n and n[key])
  end
  return '{' .. table.concat(output, ',') .. '}'
end
local function json_encode(value) return encode_value(value, false) end

local function json_decode(source)
  local position, length, parse_value = 1, #source, nil
  local function whitespace()
    while position <= length and source:sub(position, position):match('%s') do position = position + 1 end
  end
  local function parse_string()
    position = position + 1
    local output = {}
    while position <= length do
      local character = source:sub(position, position)
      if character == '"' then position = position + 1; return table.concat(output) end
      if character == '\\' then
        local escape = source:sub(position + 1, position + 1)
        local simple = {['"']='"', ['\\']='\\', ['/']='/', ['b']='\b', ['f']='\f', ['n']='\n', ['r']='\r', ['t']='\t'}
        if simple[escape] then output[#output + 1] = simple[escape]; position = position + 2
        elseif escape == 'u' then
          local hex = source:sub(position + 2, position + 5)
          output[#output + 1] = utf8.char(tonumber(hex, 16)); position = position + 6
        else error('invalid JSON escape') end
      else output[#output + 1] = character; position = position + 1 end
    end
    error('unterminated JSON string')
  end
  local function parse_array()
    position = position + 1; whitespace()
    local output = jarray(); local index = 1
    if source:sub(position, position) == ']' then position = position + 1; return output end
    while true do
      local value = parse_value()
      if value == json_null then mark_null(output, index) else output[index] = value end
      index = index + 1; whitespace()
      local character = source:sub(position, position); position = position + 1
      if character == ']' then return output end
      if character ~= ',' then error('expected comma or ] in JSON array') end
      whitespace()
    end
  end
  local function parse_object()
    position = position + 1; whitespace()
    local output = jobject()
    if source:sub(position, position) == '}' then position = position + 1; return output end
    while true do
      if source:sub(position, position) ~= '"' then error('expected JSON object key') end
      local key = parse_string(); whitespace()
      if source:sub(position, position) ~= ':' then error('expected colon after JSON object key') end
      position = position + 1; whitespace()
      local value = parse_value()
      if value == json_null then mark_null(output, key) else output[key] = value end
      whitespace()
      local character = source:sub(position, position); position = position + 1
      if character == '}' then return output end
      if character ~= ',' then error('expected comma or } in JSON object') end
      whitespace()
    end
  end
  parse_value = function()
    whitespace()
    local character = source:sub(position, position)
    if character == '"' then return parse_string() end
    if character == '[' then return parse_array() end
    if character == '{' then return parse_object() end
    if source:sub(position, position + 3) == 'true' then position = position + 4; return true end
    if source:sub(position, position + 4) == 'false' then position = position + 5; return false end
    if source:sub(position, position + 3) == 'null' then position = position + 4; return json_null end
    local start = position
    while position <= length and source:sub(position, position):match('[%d%+%-%e%E%.]') do position = position + 1 end
    local number = tonumber(source:sub(start, position - 1))
    if number == nil then error('invalid JSON value at byte ' .. tostring(start)) end
    return number
  end
  local value = parse_value(); whitespace()
  if position <= length then error('trailing data after JSON value') end
  return value
end

-- Prefer the native Rust converters (Vanilla tableToJsonContainer rules,
-- serde_json text) when the host installed them; the Lua versions above stay
-- as a fallback for hosts that do not.
if __sb_native_json_encode then json_encode = __sb_native_json_encode end
if __sb_native_json_decode then json_decode = __sb_native_json_decode end

local function host_value(payload, level)
  local result = json_decode(payload)
  if not result.ok then error(result.error or 'Starbound host operation failed', level or 3) end
  if result.value == json_null then return nil end
  return result.value
end
local function pack_arguments(...)
  local output = jarray()
  local count = select('#', ...)
  for index = 1, count do
    local value = select(index, ...)
    if value == nil then mark_null(output, index) else output[index] = value end
  end
  return output
end

-- Internal helpers used by the World-owned shared gameplay Lua runtime.  Keep
-- these names private to Flux rather than adding them to Starbound's public
-- script contract.
__sb_json_encode = json_encode
__sb_json_decode = json_decode
__sb_host_value = host_value
__sb_pack_arguments = pack_arguments

root = {}
-- Ask the host which Root capability phase this VM owns. Procedural ItemBuilder
-- contexts intentionally receive the bootstrap subset; normal gameplay contexts
-- may expose the richer post-RustRoot surface without hardcoding two Lua lists.
local root_names = host_value(__sb_root_names(''), 2)
for _, name in ipairs(root_names) do
  root[name] = function(...) return host_value(__sb_root_call(name, json_encode(pack_arguments(...))), 2) end
end
-- The usual call straight from the asset tree; the text path keeps the
-- conversions and errors of every other one.
if __sb_native_asset_json and root.assetJson then
  local native, general = __sb_native_asset_json, root.assetJson
  root.assetJson = function(path, ...)
    if type(path) == 'string' then
      local found, value = native(path)
      if found then return value end
    end
    return general(path, ...)
  end
end

sb = {}
local utility_names = {
  'nrand','makeUuid','printJson','interpolateSinEase',
  'replaceTags','jsonMerge','jsonQuery','staticRandomI32','staticRandomI32Range','staticRandomDouble','staticRandomDoubleRange'
}
for _, name in ipairs(utility_names) do
  sb[name] = function(...) return host_value(__sb_utility_call(name, json_encode(pack_arguments(...))), 2) end
end
-- Vanilla writes any Lua value, not only JSON, to the log and in sb.print.
local function display(value, depth)
  local kind = type(value)
  if math.type(value) == 'float' then return value ~= value and '-nan(ind)' or string.format('%g', value) end
  if kind == 'function' or kind == 'thread' or kind == 'userdata' then return '<' .. kind .. '>' end
  if kind ~= 'table' then return tostring(value) end
  if depth > 200 then return '{...}' end
  local parts = {}
  for key, entry in next, value do parts[#parts + 1] = display(key, depth + 1) .. ': ' .. display(entry, depth + 1) end
  return '{' .. table.concat(parts, ', ') .. '}'
end
local function text_argument(value, name)
  if type(value) ~= 'string' and type(value) ~= 'number' then error(name .. ' expects a string', 3) end
  return display(value, 0)
end
-- LuaBindings::formatLua: only %s and %%.
local function format_log(text, ...)
  local arguments, used = table.pack(...), 0
  local message = string.gsub(text .. '\0', '%%(.)', function(specifier)
    if specifier == '%' then return '%' end
    if specifier == '\0' then error("No specifier following '%'", 4) end
    if specifier ~= 's' then error('Improper lua log format specifier %' .. specifier, 4) end
    used = used + 1
    return display(arguments[used], 0)
  end)
  return string.sub(message, 1, -2)
end
function sb.print(value) return display(value, 0) end
for _, name in ipairs({'logInfo', 'logWarn', 'logError'}) do
  sb[name] = function(text, ...)
    host_value(__sb_utility_call(name, json_encode(pack_arguments(format_log(text_argument(text, name), ...)))), 2)
    return nil
  end
end
function sb.setLogMap(key, text, ...)
  key, text = text_argument(key, 'setLogMap'), text_argument(text, 'setLogMap')
  host_value(__sb_utility_call('setLogMap', json_encode(pack_arguments(key, format_log(text, ...)))), 2)
  return nil
end
function sb.makeRandomSource(seed)
  local id = host_value(__sb_random_new(json_encode(seed)), 2)
  local source = {}
  local methods = {'init','addEntropy','randu32','randu64','randi32','randi64','randf','randd','randb','randInt','randUInt'}
  for _, method in ipairs(methods) do
    source[method] = function(self, ...) return host_value(__sb_random_call(id, method, json_encode(pack_arguments(...))), 3) end
  end
  return source
end
function sb.makePerlinSource(config)
  local id = host_value(__sb_perlin_new(json_encode(config)), 2)
  return {get = function(self, ...) return host_value(__sb_perlin_get(id, json_encode(pack_arguments(...))), 3) end}
end

-- What Vanilla's sandbox (LuaEngine::create, safe) leaves a script: these
-- names and libraries, nothing else. Files, processes, `load`, `debug` and
-- Flux's own host functions stay out of reach.
local base_names = {
  'assert','error','getmetatable','ipairs','next','pairs','pcall','print','rawequal','rawget','rawlen','rawset',
  'select','setmetatable','tonumber','tostring','type','xpcall',
  'jarray','jobject','jremove','jsize','jresize'
}
for _, name in ipairs({'date','execute','exit','getenv','remove','rename','setlocale','tmpname'}) do os[name] = nil end
libraries.math.frexp, libraries.math.ldexp = nil, nil
libraries.coroutine.close, libraries.table.create = nil, nil
for name, library in pairs(libraries) do
  if name ~= 'os' then setmetatable(library, {__metatable = false}) end
end
io, debug, package = nil, nil, nil

-- The globals of a new script context (LuaEngine::createContext).
function __sb_new_globals()
  local env = {_VERSION = 'Lua 5.3'}
  for index = 1, #base_names do local name = base_names[index]; env[name] = _G[name] end
  for name, library in pairs(libraries) do env[name] = library end
  env.root, env.sb = {}, {}
  for name, callback in pairs(root) do env.root[name] = callback end
  for name, callback in pairs(sb) do env.sb[name] = callback end
  return env
end

-- LuaRoot::createContext's `require`: each absolute asset path once per
-- context, remembered in the script's own `_SBLOADED`.
function __sb_install_require(env, run)
  env.require = function(module)
    if type(module) ~= 'string' or module == '' or string.sub(module, 1, 1) ~= '/' then
      error('Starbound require expects a non-empty absolute asset path', 2)
    end
    local loaded = rawget(env, '_SBLOADED')
    if type(loaded) ~= 'table' then loaded = {}; env._SBLOADED = loaded end
    if loaded[module] ~= nil then return end
    loaded[module] = true
    run(module)
  end
end

-- Item builder and item aging scripts: one context per item. The libraries are
-- the engine's own tables (`('x'):name()` finds what a script adds to
-- `string`), so a new context puts them back as they were.
local item_env
local original_libraries = {}
for name, library in pairs(libraries) do
  local copy = {}
  for key, value in pairs(library) do copy[key] = value end
  original_libraries[name] = copy
end
function __sb_new_item_context()
  item_env = nil
  for name, original in pairs(original_libraries) do
    local library = libraries[name]
    for key in pairs(library) do
      if original[key] == nil then library[key] = nil end
    end
    for key, value in pairs(original) do library[key] = value end
  end
  return ''
end
local function run_item_script(path, source)
  local chunk, compile_error = load(source, '@' .. path, 't', item_env)
  if not chunk then error(compile_error, 3) end
  chunk()
end
function __sb_run_item_script(request_json)
  local request = json_decode(request_json)
  if not item_env then
    item_env = __sb_new_globals()
    if request.component then item_env.self = {} end
    __sb_install_require(item_env, function(module)
      local descriptor = host_value(__sb_load_asset_module(module), 3)
      run_item_script(descriptor.path, descriptor.source)
    end)
  end
  run_item_script(request.path, request.source)
  return ''
end

function __sb_execute_item_builder(request_json)
  local request = json_decode(request_json)
  local builder = item_env.build
  if type(builder) ~= 'function' then error('item builder script does not define build()', 2) end
  local config, parameters = builder(request.directory, request.config, request.parameters, request.level, request.seed)
  if config == nil then config = request.config end
  if parameters == nil then parameters = request.parameters end
  return json_encode({config = config, parameters = parameters})
end

function __sb_execute_item_aging(request_json)
  local request = json_decode(request_json)
  if item_env.init ~= nil then item_env.init() end
  local age = item_env.ageItem
  local aged
  if age ~= nil then aged = age(request.item, request.aging) end
  -- invoke<Json> converts the return value before LuaBaseComponent::uninit.
  local encoded = json_encode({item = aged})
  if item_env.uninit ~= nil then
    local ok, shutdown_error = pcall(item_env.uninit)
    if not ok then
      local response = json_decode(encoded)
      response.uninitError = tostring(shutdown_error)
      return json_encode(response)
    end
  end
  return encoded
end
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_argument_validation_matches_reference_adapter() {
        let mut random = RandomSource::new(123);
        assert!(call_random(&mut random, "randInt", &[]).is_err());
        assert!(call_random(&mut random, "randInt", &[json!(5), json!(1)]).is_err());
        assert!(call_random(&mut random, "randd", &[json!(2.0), json!(1.0)]).is_err());
    }

    #[test]
    fn rustlua_uint64_transport_preserves_signed_lua_integer_bits() {
        assert_eq!(json_u64(&json!(-1), "seed").unwrap(), u64::MAX);
        assert_eq!(json_u64(&json!(i64::MIN), "seed").unwrap(), 1u64 << 63);
        assert_eq!(json_u64(&json!(42), "seed").unwrap(), 42);
    }

    /// luars call_tm_res_into wrote an `__index` function's result through a
    /// register pointer taken before the call; when the call grew the Lua
    /// stack the result went to freed memory and `obj:method()` called the
    /// stale register (coordinator.lua: "attempt to call a table value
    /// (method 'join')"). Patched in vendor/luars-0.26.2.
    #[test]
    fn luars_index_function_result_survives_stack_growth() {
        let mut lua = Lua::new(SafeOption::default());
        lua.open_stdlib(Stdlib::All).unwrap();
        lua.load(r#"
            local function grow(n) if n == 0 then return 0 end local a, b, c, d, e, f = 1, 2, 3, 4, 5, 6 return grow(n - 1) + a end
            local Base = {}
            function Base:join(x) return x == 7 end
            local mt = { __index = function(t, k) grow(400) return Base[k] end }
            failures = 0
            for i = 1, 20 do
              local co = coroutine.create(function()
                local obj = setmetatable({}, mt)
                local holder = { obj }
                return holder[1]:join(7) and (obj.join ~= nil)
              end)
              local ok, result = coroutine.resume(co)
              if not ok or result ~= true then failures = failures + 1 end
            end
        "#).exec().unwrap();
        let failures: i64 = lua.load("return failures").eval().unwrap();
        assert_eq!(failures, 0);
    }

    /// Lua 5.3 (Vanilla) writes an integral float with ".0" everywhere a
    /// number becomes text; scripts hash such strings (colonydeed
    /// hashPolygon -> table.concat of world.distance).
    #[test]
    fn integral_floats_keep_their_point_like_lua_5_3() {
        let mut lua = Lua::new(SafeOption::default());
        lua.open_stdlib(Stdlib::All).unwrap();
        let text: String = lua.load(r#"
            return table.concat({1031.0, -2.0, 3}, ", ") .. "|" .. tostring(4.0) .. "|" .. (5.0 .. "") .. "|" .. string.format("%s", 6.0)
        "#).eval().unwrap();
        assert_eq!(text, "1031.0, -2.0, 3|4.0|5.0|6.0");
    }
}
