//! Pure-Rust Flux server-plugin Lua runtime.
//!
//! `luars::Lua` is deliberately created and owned inside one dedicated plugin
//! worker thread because the VM is neither `Send` nor `Sync`. Server/runtime
//! threads exchange bounded JSON hook requests with that worker; no Lua VM,
//! World pointer, or mutable engine state crosses the boundary.

use crate::{plugin::host::PluginHostHandle, world::w2::W2Services};
use anyhow::{bail, Context, Result};
use luars::{Lua, LuaApi, SafeOption, Stdlib};
use serde::Serialize;
use serde_json::{json, Value as JsonValue};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    net::{Shutdown, TcpStream, ToSocketAddrs},
    path::{Component, Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};

const PLUGIN_QUEUE_CAPACITY: usize = 32;
const PLUGIN_THREAD_STACK_BYTES: usize = 1024 * 1024;
const PLUGIN_MAX_HOOK_JSON_BYTES: usize = 1024 * 1024;
const PLUGIN_MAX_ASSET_JSON_BYTES: usize = 1024 * 1024;

macro_rules! register_host {
    ($lua:expr, $name:expr, $callback:expr) => {{
        lua_call($lua, &format!("register Lua host function {}", $name), move |lua| {
            lua.register_function($name, $callback)
        })
    }};
}

#[derive(Clone)]
pub struct LuaState {
    name: Arc<str>,
    requests: async_channel::Sender<LuaRequest>,
}

enum LuaRequest {
    Call {
        function_name: String,
        input_json: String,
        response: async_channel::Sender<Result<Option<JsonValue>>>,
    },
}

struct PluginRuntimeConfig {
    name: Arc<str>,
    source_root: PathBuf,
    data_root: PathBuf,
    entry: PathBuf,
    host: PluginHostHandle,
    allow_network: bool,
    network_timeout_millis: u64,
    network_max_response_bytes: usize,
    world_w2: W2Services,
    permissions: Arc<HashSet<String>>,
}

impl LuaState {
    #[allow(clippy::too_many_arguments)]
    pub fn load_plugin(
        name: impl Into<Arc<str>>,
        source_root: &Path,
        data_root: &Path,
        entry: &Path,
        host: PluginHostHandle,
        allow_network: bool,
        network_timeout_millis: u64,
        network_max_response_bytes: usize,
        world_w2: W2Services,
        permissions: Vec<String>,
    ) -> Result<Self> {
        let name = name.into();
        fs::create_dir_all(data_root)
            .with_context(|| format!("create plugin data root {}", data_root.display()))?;

        let permissions = permissions
            .into_iter()
            .map(|permission| permission.trim().to_ascii_lowercase())
            .filter(|permission| !permission.is_empty())
            .collect::<HashSet<_>>();
        let config = PluginRuntimeConfig {
            name: name.clone(),
            source_root: source_root.to_path_buf(),
            data_root: data_root.to_path_buf(),
            entry: entry.to_path_buf(),
            host,
            allow_network,
            network_timeout_millis,
            network_max_response_bytes,
            world_w2,
            permissions: Arc::new(permissions),
        };

        let (requests, receiver) = async_channel::bounded(PLUGIN_QUEUE_CAPACITY);
        let (startup_sender, startup_receiver) = async_channel::bounded::<std::result::Result<(), String>>(1);
        let thread_name = format!("flux-plugin-{}", sanitize_thread_name(&name));
        thread::Builder::new()
            .name(thread_name)
            .stack_size(PLUGIN_THREAD_STACK_BYTES)
            .spawn(move || plugin_worker(config, receiver, startup_sender))
            .context("spawn pure-Rust plugin Lua worker")?;

        match crate::runtime::recv_blocking(&startup_receiver).context("plugin Lua worker ended during startup")? {
            Ok(()) => Ok(Self { name, requests }),
            Err(error) => bail!("load plugin Lua runtime: {error}"),
        }
    }

    pub async fn call_json_hook(
        &self,
        function_name: &str,
        input: &JsonValue,
    ) -> Result<Option<JsonValue>> {
        let input_json = serialize_hook_input(input)?;
        let (response, receiver) = async_channel::bounded(1);
        self.requests
            .send(LuaRequest::Call {
                function_name: function_name.to_owned(),
                input_json,
                response,
            })
            .await
            .with_context(|| format!("plugin Lua worker {} is unavailable", self.name))?;
        receiver
            .recv()
            .await
            .with_context(|| format!("plugin Lua worker {} dropped its response", self.name))?
    }

    pub fn call_json_hook_sync(
        &self,
        function_name: &str,
        input: &JsonValue,
    ) -> Result<Option<JsonValue>> {
        let input_json = serialize_hook_input(input)?;
        let (response, receiver) = async_channel::bounded(1);
        self.requests
            .try_send(LuaRequest::Call {
                function_name: function_name.to_owned(),
                input_json,
                response,
            })
            .with_context(|| format!("plugin Lua queue {} is full or closed", self.name))?;
        crate::runtime::recv_blocking(&receiver)
            .with_context(|| format!("plugin Lua worker {} dropped its response", self.name))?
    }

    pub async fn notify_json_hook(&self, function_name: &str, input: &JsonValue) -> Result<bool> {
        Ok(self.call_json_hook(function_name, input).await?.is_some())
    }

    pub async fn call_command(
        &self,
        function_name: &str,
        context: &JsonValue,
    ) -> Result<Option<JsonValue>> {
        self.call_json_hook(function_name, context).await
    }

    pub fn name(&self) -> &str { &self.name }
}

fn serialize_hook_input(input: &JsonValue) -> Result<String> {
    let input_json = serde_json::to_string(input).context("serialize plugin hook input")?;
    if input_json.len() > PLUGIN_MAX_HOOK_JSON_BYTES {
        bail!(
            "plugin hook input exceeds {} bytes",
            PLUGIN_MAX_HOOK_JSON_BYTES
        );
    }
    Ok(input_json)
}

fn plugin_worker(
    config: PluginRuntimeConfig,
    receiver: async_channel::Receiver<LuaRequest>,
    startup: async_channel::Sender<std::result::Result<(), String>>,
) {
    let mut lua = match build_plugin_vm(&config) {
        Ok(lua) => {
            let _ = crate::runtime::send_blocking(&startup, Ok(()));
            lua
        }
        Err(error) => {
            let _ = crate::runtime::send_blocking(&startup, Err(format!("{error:#}")));
            return;
        }
    };

    while let Ok(request) = crate::runtime::recv_blocking(&receiver) {
        match request {
            LuaRequest::Call { function_name, input_json, response } => {
                let result = call_json_hook_in_vm(&mut lua, &config.name, &function_name, &input_json);
                let _ = crate::runtime::send_blocking(&response, result);
            }
        }
    }
}

fn build_plugin_vm(config: &PluginRuntimeConfig) -> Result<Lua> {
    let mut lua = Lua::new(SafeOption::default());
    lua_call(&mut lua, "open Lua standard library", |lua| lua.open_stdlib(Stdlib::All))?;
    install_host_callbacks(&mut lua, config)?;
    lua_call(&mut lua, "install Flux plugin prelude", |lua| lua.load(PLUGIN_PRELUDE).exec())?;

    let source = fs::read_to_string(&config.entry)
        .with_context(|| format!("read Lua entry {}", config.entry.display()))?;
    lua_call(&mut lua, &format!("execute Lua plugin {}", config.entry.display()), |lua| {
        lua.load(&source).exec()
    })?;
    Ok(lua)
}

fn call_json_hook_in_vm(
    lua: &mut Lua,
    plugin_name: &str,
    function_name: &str,
    input_json: &str,
) -> Result<Option<JsonValue>> {
    let mut callback = crate::diagnostics::callback_scope(
        "plugin.lua",
        function_name,
        plugin_name,
    );
    // `LuaApi::call_global1` deliberately carries one Lua argument.  Encode the
    // function name and hook input into one JSON envelope instead of relying on
    // backend-specific tuple conversion semantics.
    let request_json = serde_json::to_string(&json!({
        "functionName": function_name,
        "input": serde_json::from_str::<JsonValue>(input_json)
            .context("decode queued plugin hook JSON")?,
    }))
    .context("encode plugin hook invocation")?;
    let call: luars::LuaResult<Option<String>> =
        lua.call_global1("__flux_invoke_json", request_json);
    let result: Result<Option<JsonValue>> = match call {
        Ok(None) => Ok(None),
        Ok(Some(output)) if output.len() > PLUGIN_MAX_HOOK_JSON_BYTES => bail!(
            "plugin hook result exceeds {} bytes",
            PLUGIN_MAX_HOOK_JSON_BYTES
        ),
        Ok(Some(output)) => serde_json::from_str::<JsonValue>(&output)
            .context("decode plugin hook JSON result")
            .map(Some),
        Err(error) => Err(anyhow::anyhow!(
            "execute {function_name} in {plugin_name}: {}",
            lua.get_error_message(error)
        )),
    };
    match &result {
        Ok(Some(_)) => callback.finish("ok", Some("return=value".into())),
        Ok(None) => callback.finish("ok", Some("return=nil-or-missing".into())),
        Err(error) => callback.finish_error(error.to_string()),
    }
    result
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

fn install_host_callbacks(lua: &mut Lua, config: &PluginRuntimeConfig) -> Result<()> {
    let plugin_name = config.name.clone();
    register_host!(lua, "__flux_plugin_name", move || envelope(Ok(plugin_name.as_ref().to_owned())))?;
    let mut declared_permissions = config.permissions.iter().cloned().collect::<Vec<_>>();
    declared_permissions.sort();
    register_host!(lua, "__flux_plugin_permissions", move || envelope(Ok(declared_permissions.clone())))?;
    let name = config.name.clone();
    register_host!(lua, "__flux_log", move |level: String, message: String| {
        match level.trim().to_ascii_lowercase().as_str() {
            "trace" => tracing::trace!(target: "lua_plugin", plugin = %name, "{message}"),
            "debug" => tracing::debug!(target: "lua_plugin", plugin = %name, "{message}"),
            "warn" | "warning" => tracing::warn!(target: "lua_plugin", plugin = %name, "{message}"),
            "error" => tracing::error!(target: "lua_plugin", plugin = %name, "{message}"),
            _ => tracing::info!(target: "lua_plugin", plugin = %name, "{message}"),
        }
        envelope(Ok(JsonValue::Null))
    })?;

    register_host!(lua, "__flux_sleep", |millis: u64| {
        thread::sleep(Duration::from_millis(millis));
        envelope(Ok(JsonValue::Null))
    })?;

    let read_root = config.data_root.clone();
    register_host!(lua, "__flux_storage_read_json", move |relative: String| {
        envelope((|| {
            let path = checked_path(&read_root, &relative)?;
            if !path.exists() {
                return Ok(JsonValue::Null);
            }
            let bytes = fs::read(&path)
                .with_context(|| format!("read plugin storage {}", path.display()))?;
            serde_json::from_slice(&bytes)
                .with_context(|| format!("decode plugin storage {}", path.display()))
        })())
    })?;

    let write_root = config.data_root.clone();
    register_host!(lua, "__flux_storage_write_json_atomic", move |relative: String, value_json: String| {
        envelope((|| {
            let path = checked_path(&write_root, &relative)?;
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("create plugin storage directory {}", parent.display()))?;
            }
            let value: JsonValue = serde_json::from_str(&value_json)
                .context("decode plugin writeJsonAtomic value")?;
            let bytes = serde_json::to_vec_pretty(&value)?;
            let temporary = path.with_extension("tmp");
            fs::write(&temporary, bytes)
                .with_context(|| format!("write plugin storage temporary {}", temporary.display()))?;
            fs::rename(&temporary, &path)
                .with_context(|| format!("commit plugin storage {}", path.display()))?;
            Ok(JsonValue::Null)
        })())
    })?;

    let remove_root = config.data_root.clone();
    register_host!(lua, "__flux_storage_remove", move |relative: String| {
        envelope((|| {
            let path = checked_path(&remove_root, &relative)?;
            if path.exists() {
                fs::remove_file(&path)
                    .with_context(|| format!("remove plugin storage {}", path.display()))?;
            }
            Ok(JsonValue::Null)
        })())
    })?;

    let location_host = config.host.clone();
    register_host!(lua, "__flux_player_location", move |connection_id: u64| {
        envelope(location_host.player_location(connection_id))
    })?;
    let reply_host = config.host.clone();
    register_host!(lua, "__flux_player_reply", move |connection_id: u64, message: String| {
        envelope(reply_host.player_reply(connection_id, &message).map(|()| JsonValue::Null))
    })?;
    let warp_host = config.host.clone();
    register_host!(lua, "__flux_player_warp", move |connection_id: u64, world: String, x: f64, y: f64| {
        envelope(warp_host.player_warp(connection_id, &world, x, y).map(|()| JsonValue::Null))
    })?;
    let ghost_host = config.host.clone();
    register_host!(lua, "__flux_player_set_ghost", move |connection_id: u64, enabled: bool| {
        envelope(ghost_host.set_ghost(connection_id, enabled))
    })?;
    let ghost_query_host = config.host.clone();
    register_host!(lua, "__flux_player_ghost", move |connection_id: u64| {
        envelope(ghost_query_host.ghost(connection_id))
    })?;
    let spectator_host = config.host.clone();
    register_host!(lua, "__flux_player_set_spectator", move |connection_id: u64, enabled: bool| {
        envelope(spectator_host.set_spectator(connection_id, enabled))
    })?;
    let speed_host = config.host.clone();
    register_host!(lua, "__flux_player_set_spectator_speed", move |connection_id: u64, speed: f32| {
        envelope(speed_host.set_spectator_fly_speed(connection_id, speed))
    })?;

    let broadcast_host = config.host.clone();
    register_host!(lua, "__flux_chat_broadcast", move |sender: String, message: String| {
        envelope(broadcast_host.broadcast(&sender, &message).map(|()| JsonValue::Null))
    })?;
    let whisper_host = config.host.clone();
    register_host!(lua, "__flux_chat_reply", move |connection_id: u64, message: String| {
        envelope(whisper_host.player_reply(connection_id, &message).map(|()| JsonValue::Null))
    })?;

    let permission_host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_permission_has", move |connection_id: u64, permission: String| {
        envelope(require_permission(&permissions, "permissions.read")
            .and_then(|()| permission_host.command_permission_has(connection_id, &permission)))
    })?;
    let permission_host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_permission_list", move |connection_id: u64| {
        envelope(require_permission(&permissions, "permissions.read")
            .and_then(|()| permission_host.command_permission_list(connection_id)))
    })?;
    let permission_host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_permission_grant", move |connection_id: u64, permission: String| {
        envelope(require_permission(&permissions, "permissions.manage")
            .and_then(|()| permission_host.command_permission_grant(connection_id, &permission)))
    })?;
    let permission_host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_permission_revoke", move |connection_id: u64, permission: String| {
        envelope(require_permission(&permissions, "permissions.manage")
            .and_then(|()| permission_host.command_permission_revoke(connection_id, &permission)))
    })?;

    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_list", move || {
        envelope(require_permission(&permissions, "world.read")
            .and_then(|()| services.list_worlds()))
    })?;
    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_info", move |world_id: String| {
        envelope(require_permission(&permissions, "world.read")
            .and_then(|()| services.world_info(&world_id)))
    })?;
    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_stats", move |world_id: String| {
        envelope(require_permission(&permissions, "world.read")
            .and_then(|()| services.world_stats(&world_id)))
    })?;
    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_entity_stats", move |world_id: String| {
        envelope(require_permission(&permissions, "world.read")
            .and_then(|()| services.entity_stats(&world_id)))
    })?;
    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_set_clock_scale", move |world_id: String, scale: f32| {
        envelope(require_permission(&permissions, "world.clock")
            .and_then(|()| services.set_clock_scale_for_world(&world_id, scale)))
    })?;
    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_set_spawn", move |world_id: String, x: f32, y: f32, respawn: bool| {
        envelope(require_permission(&permissions, "world.spawn").and_then(|()| {
            services.set_spawn_for_world(&world_id, crate::game::Vec2::new(x, y), respawn)
        }))
    })?;

    let host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_protect_region", move |world_id: String, x1: i32, y1: i32, x2: i32, y2: i32, dungeon_id: u16| {
        envelope(require_permission(&permissions, "world.protection").and_then(|()| {
            host.world_protect_region(
                &world_id,
                crate::game::Vec2::new(x1, y1),
                crate::game::Vec2::new(x2, y2),
                dungeon_id,
            )
        }))
    })?;
    let host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_set_dungeon_protected", move |world_id: String, dungeon_id: u16, protected: bool| {
        envelope(require_permission(&permissions, "world.protection")
            .and_then(|()| host.world_set_dungeon_protected(&world_id, dungeon_id, protected)))
    })?;
    let host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_protection_at", move |world_id: String, x: i32, y: i32| {
        envelope(require_permission(&permissions, "world.read")
            .and_then(|()| host.world_protection_at(&world_id, crate::game::Vec2::new(x, y))))
    })?;
    let host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_weather", move |world_id: String| {
        envelope(require_permission(&permissions, "world.read")
            .and_then(|()| host.world_weather(&world_id)))
    })?;
    let host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_set_weather", move |world_id: String, weather: String, locked: bool| {
        envelope(require_permission(&permissions, "world.weather")
            .and_then(|()| host.world_set_weather(&world_id, &weather, locked)))
    })?;
    let host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_flush", move |world_id: String| {
        envelope(require_permission(&permissions, "world.flush")
            .and_then(|()| host.world_flush(&world_id)))
    })?;

    // 0.38.0-alpha.14: combat switches and server entities.
    let host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_combat", move |world_id: String| {
        envelope(require_permission(&permissions, "world.read").and_then(|()| host.world_combat(&world_id)))
    })?;
    let host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_set_combat", move |world_id: String, switch: String, enabled: bool| {
        envelope(require_permission(&permissions, "world.combat")
            .and_then(|()| host.world_set_combat(&world_id, &switch, enabled)))
    })?;
    let host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_player_set_pvp", move |connection_id: u64, enabled: bool| {
        envelope(require_permission(&permissions, "world.combat")
            .and_then(|()| host.player_set_pvp(connection_id, enabled)))
    })?;
    let host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_spawn_monster", move |world_id: String, monster_type: String, seed: u64, x: f32, y: f32| {
        envelope(require_permission(&permissions, "world.entities")
            .and_then(|()| host.world_spawn_monster(&world_id, &monster_type, seed, crate::game::Vec2::new(x, y))))
    })?;
    let host = config.host.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_world_entity_message", move |world_id: String, entity_id: i32, message: String, arguments_json: String| {
        envelope(require_permission(&permissions, "world.entities").and_then(|()| {
            let arguments: Vec<serde_json::Value> = serde_json::from_str(&arguments_json)?;
            host.world_entity_message(&world_id, entity_id, &message, arguments)
        }))
    })?;

    install_root_callbacks(lua, config)?;
    install_module_callback(lua, config)?;
    install_network_callbacks(lua, config)?;
    Ok(())
}

fn install_root_callbacks(lua: &mut Lua, config: &PluginRuntimeConfig) -> Result<()> {
    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_root_asset_exists", move |path: String| {
        envelope(require_permission(&permissions, "root.read").map(|()| {
            services.root().assets().asset_exists(&path)
        }))
    })?;

    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_root_asset_json", move |path: String| {
        envelope(require_permission(&permissions, "root.read").and_then(|()| {
            let value = services.root().assets().read_json(&path)
                .with_context(|| format!("resolve plugin JSON asset '{path}'"))?;
            let encoded = serde_json::to_vec(value.as_ref())
                .context("measure plugin JSON asset")?;
            if encoded.len() > PLUGIN_MAX_ASSET_JSON_BYTES {
                bail!(
                    "JSON asset '{}' exceeds PluginAPI limit of {} bytes",
                    path,
                    PLUGIN_MAX_ASSET_JSON_BYTES
                );
            }
            Ok(value.as_ref().clone())
        }))
    })?;

    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_root_stats", move || {
        envelope(require_permission(&permissions, "root.read").map(|()| {
            let root = services.root();
            let report = root.gameplay_database_report();
            json!({
                "assetDigest": root.asset_digest_hex(),
                "assets": root.asset_count(),
                "materials": root.material_count(),
                "metaMaterials": root.meta_material_count(),
                "mods": root.mod_count(),
                "liquids": root.liquid_count(),
                "species": root.species_count(),
                "biomes": root.biome_count(),
                "npcTypes": root.entity_definition_count("npc"),
                "monsterTypes": root.entity_definition_count("monster"),
                "objectTypes": root.entity_definition_count("object"),
                "plantStems": root.entity_definition_count("plantstem"),
                "plantFoliage": root.entity_definition_count("plantfoliage"),
                "grasses": root.entity_definition_count("grass"),
                "bushes": root.entity_definition_count("bush"),
                "databaseReport": report,
                "worldgenDatabaseReport": root.worldgen_database_report(),
                "liquidEngine": root.gameplay().liquid_engine_parameters(),
                "backgroundDrain": root.gameplay().background_drain(),
            })
        }))
    })?;

    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_root_terrestrial_definition", move |type_name: String, size_name: String| {
        envelope((|| {
            require_permission(&permissions, "root.read")?;
            services.root().resolve_terrestrial_definition(&type_name, &size_name)
        })())
    })?;

    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_root_material", move |selector: String| {
        envelope(require_permission(&permissions, "root.read").map(|()| {
            let root = services.root();
            let definition = selector.parse::<u16>().ok()
                .and_then(|id| root.material_definition(id))
                .or_else(|| root.gameplay().material_named(&selector));
            definition.map_or(JsonValue::Null, |value| serde_json::to_value(value).unwrap_or(JsonValue::Null))
        }))
    })?;
    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_root_mod", move |selector: String| {
        envelope(require_permission(&permissions, "root.read").map(|()| {
            let root = services.root();
            let definition = selector.parse::<u16>().ok()
                .and_then(|id| root.mod_definition(id))
                .or_else(|| root.gameplay().mod_named(&selector));
            definition.map_or(JsonValue::Null, |value| serde_json::to_value(value).unwrap_or(JsonValue::Null))
        }))
    })?;
    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_root_liquid", move |selector: String| {
        envelope(require_permission(&permissions, "root.read").map(|()| {
            let root = services.root();
            let definition = selector.parse::<u8>().ok()
                .and_then(|id| root.liquid_definition(id))
                .or_else(|| root.gameplay().liquid_named(&selector));
            definition.map_or(JsonValue::Null, |value| serde_json::to_value(value).unwrap_or(JsonValue::Null))
        }))
    })?;
    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_root_liquid_interaction", move |target: u8, other: u8| {
        envelope(require_permission(&permissions, "root.read").map(|()| {
            services.root().liquid_interaction(target, other)
                .map_or(JsonValue::Null, |value| serde_json::to_value(value).unwrap_or(JsonValue::Null))
        }))
    })?;
    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_root_liquid_material_interaction", move |liquid: u8, material: u16| {
        envelope(require_permission(&permissions, "root.read").map(|()| {
            services.root().liquid_material_interaction(liquid, material)
                .map_or(JsonValue::Null, |value| serde_json::to_value(value).unwrap_or(JsonValue::Null))
        }))
    })?;
    let services = config.world_w2.clone();
    let permissions = config.permissions.clone();
    register_host!(lua, "__flux_root_liquid_mod_interaction", move |liquid: u8, tile_mod: u16| {
        envelope(require_permission(&permissions, "root.read").map(|()| {
            services.root().liquid_mod_interaction(liquid, tile_mod)
                .map_or(JsonValue::Null, |value| serde_json::to_value(value).unwrap_or(JsonValue::Null))
        }))
    })?;
    Ok(())
}

fn install_module_callback(lua: &mut Lua, config: &PluginRuntimeConfig) -> Result<()> {
    let root = config.source_root.clone();
    register_host!(lua, "__flux_load_module", move |module: String| {
        envelope((|| {
            validate_module_name(&module)?;
            let relative = module.replace('.', "/");
            let direct = root.join(format!("{relative}.lua"));
            let init = root.join(&relative).join("init.lua");
            let path = if direct.is_file() {
                direct
            } else if init.is_file() {
                init
            } else {
                bail!("Lua module '{module}' not found");
            };
            let source = fs::read_to_string(&path)
                .with_context(|| format!("read Lua module {}", path.display()))?;
            Ok(json!({"source": source, "path": path.to_string_lossy()}))
        })())
    })
}

fn install_network_callbacks(lua: &mut Lua, config: &PluginRuntimeConfig) -> Result<()> {
    let allow_network = config.allow_network;
    let maximum_timeout = config.network_timeout_millis.max(1);
    let maximum_response = config.network_max_response_bytes.max(1);
    register_host!(lua, "__flux_network_enabled", move || envelope(Ok(allow_network)))?;
    register_host!(lua, "__flux_network_default_timeout", move || envelope(Ok(maximum_timeout)))?;
    register_host!(lua, "__flux_network_tcp_request", move |host: String, port: u16, payload: String, timeout: u64| {
        envelope((|| {
            if !allow_network {
                bail!("plugin network access is disabled");
            }
            validate_network_host(&host)?;
            let timeout = Duration::from_millis(timeout.max(1).min(maximum_timeout));
            let mut addresses = (host.as_str(), port)
                .to_socket_addrs()
                .with_context(|| format!("resolve plugin network host {host}:{port}"))?;
            let address = addresses.next().context("plugin network host resolved to no addresses")?;
            let mut stream = TcpStream::connect_timeout(&address, timeout)
                .with_context(|| format!("connect plugin TCP request to {address}"))?;
            stream.set_read_timeout(Some(timeout))?;
            stream.set_write_timeout(Some(timeout))?;
            stream.write_all(payload.as_bytes())?;
            stream.flush()?;
            let _ = stream.shutdown(Shutdown::Write);
            let mut output = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                let amount = stream.read(&mut chunk)?;
                if amount == 0 { break; }
                if output.len().saturating_add(amount) > maximum_response {
                    bail!("plugin network response exceeds configured limit of {maximum_response} bytes");
                }
                output.extend_from_slice(&chunk[..amount]);
            }
            String::from_utf8(output).context("plugin TCP response is not UTF-8 text")
        })())
    })
}

fn envelope<T: Serialize>(result: Result<T>) -> String {
    match result {
        Ok(value) => serde_json::to_string(&json!({"ok": true, "value": value}))
            .unwrap_or_else(|error| format!(r#"{{"ok":false,"error":"host response serialization failed: {error}"}}"#)),
        Err(error) => serde_json::to_string(&json!({"ok": false, "error": format!("{error:#}")}))
            .unwrap_or_else(|_| r#"{"ok":false,"error":"host operation failed"}"#.to_owned()),
    }
}

fn checked_path(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = Path::new(relative);
    if path.is_absolute() || path.components().any(|part| !matches!(part, Component::Normal(_))) {
        bail!("invalid plugin storage path '{relative}'");
    }
    Ok(root.join(path))
}

fn validate_module_name(module: &str) -> Result<()> {
    if module.is_empty()
        || module.starts_with('.')
        || module.contains("..")
        || !module.chars().all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.'))
    {
        bail!("invalid Lua module name '{module}'");
    }
    Ok(())
}

fn validate_network_host(host: &str) -> Result<()> {
    if host.trim().is_empty() || host.chars().any(|character| character.is_control() || character.is_whitespace()) {
        bail!("invalid network host");
    }
    Ok(())
}

fn require_permission(permissions: &HashSet<String>, requested: &str) -> Result<()> {
    let requested = requested.to_ascii_lowercase();
    let namespace = requested.split_once('.').map(|(namespace, _)| format!("{namespace}.*"));
    if permissions.contains("*")
        || permissions.contains(&requested)
        || namespace.as_ref().is_some_and(|value| permissions.contains(value))
    {
        return Ok(());
    }
    bail!("plugin permission '{requested}' is required")
}

fn sanitize_thread_name(name: &str) -> String {
    let mut output = name
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
        .take(32)
        .collect::<String>();
    if output.is_empty() { output.push_str("unnamed"); }
    output
}

const PLUGIN_PRELUDE: &str = r#"
local json_null = {}
local json_array_mt = {__flux_json_kind = 'array'}
local json_object_mt = {__flux_json_kind = 'object'}
local function json_array() return setmetatable({}, json_array_mt) end
local function json_object() return setmetatable({}, json_object_mt) end

local function json_escape(value)
  return value:gsub('[%z\1-\31\\\"]', function(c)
    local map = {['\"']='\\\"', ['\\']='\\\\', ['\b']='\\b', ['\f']='\\f', ['\n']='\\n', ['\r']='\\r', ['\t']='\\t'}
    return map[c] or string.format('\\u%04x', string.byte(c))
  end)
end

local function json_encode(value, seen)
  local kind = type(value)
  if value == json_null or kind == 'nil' then return 'null' end
  if kind == 'boolean' then return value and 'true' or 'false' end
  if kind == 'number' then
    if value ~= value or value == math.huge or value == -math.huge then error('cannot encode non-finite JSON number', 2) end
    return tostring(value)
  end
  if kind == 'string' then return '"' .. json_escape(value) .. '"' end
  if kind ~= 'table' then error('cannot encode Lua ' .. kind .. ' as JSON', 2) end
  seen = seen or {}
  if seen[value] then error('cannot encode cyclic table as JSON', 2) end
  seen[value] = true
  local declared_kind = (getmetatable(value) or {}).__flux_json_kind
  local count, maximum, array = 0, 0, declared_kind ~= 'object'
  for key in pairs(value) do
    count = count + 1
    if type(key) ~= 'number' or key < 1 or key % 1 ~= 0 then array = false else maximum = math.max(maximum, key) end
  end
  local output = {}
  if declared_kind == 'array' or (array and maximum == count and declared_kind ~= 'object') then
    for index = 1, maximum do output[#output + 1] = json_encode(value[index], seen) end
    seen[value] = nil
    return '[' .. table.concat(output, ',') .. ']'
  end
  for key, item in pairs(value) do
    if type(key) ~= 'string' then error('JSON object keys must be strings', 2) end
    output[#output + 1] = '"' .. json_escape(key) .. '":' .. json_encode(item, seen)
  end
  table.sort(output)
  seen[value] = nil
  return '{' .. table.concat(output, ',') .. '}'
end

local function json_decode(source)
  local position, length = 1, #source
  local function whitespace()
    while position <= length and source:sub(position, position):match('%s') do position = position + 1 end
  end
  local parse_value
  local function parse_string()
    position = position + 1
    local output = {}
    while position <= length do
      local character = source:sub(position, position)
      if character == '"' then position = position + 1; return table.concat(output) end
      if character == '\\' then
        position = position + 1
        local escape = source:sub(position, position)
        local map = {['"']='"', ['\\']='\\', ['/']='/', b='\b', f='\f', n='\n', r='\r', t='\t'}
        if map[escape] then output[#output + 1] = map[escape]; position = position + 1
        elseif escape == 'u' then
          local hex = source:sub(position + 1, position + 4)
          if not hex:match('^%x%x%x%x$') then error('invalid JSON unicode escape') end
          output[#output + 1] = utf8.char(tonumber(hex, 16)); position = position + 5
        else error('invalid JSON escape') end
      else
        output[#output + 1] = character; position = position + 1
      end
    end
    error('unterminated JSON string')
  end
  local function parse_array()
    position = position + 1; whitespace()
    local output = json_array()
    if source:sub(position, position) == ']' then position = position + 1; return output end
    while true do
      output[#output + 1] = parse_value(); whitespace()
      local character = source:sub(position, position); position = position + 1
      if character == ']' then return output end
      if character ~= ',' then error('expected comma or ] in JSON array') end
      whitespace()
    end
  end
  local function parse_object()
    position = position + 1; whitespace()
    local output = json_object()
    if source:sub(position, position) == '}' then position = position + 1; return output end
    while true do
      if source:sub(position, position) ~= '"' then error('expected JSON object key') end
      local key = parse_string(); whitespace()
      if source:sub(position, position) ~= ':' then error('expected colon after JSON object key') end
      position = position + 1; whitespace(); output[key] = parse_value(); whitespace()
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

local function unwrap(payload)
  local result = json_decode(payload)
  if not result.ok then error(result.error or 'Flux host operation failed', 3) end
  return result.value
end

local function nil_if_null(value)
  if value == json_null then return nil end
  return value
end

flux = {
  apiVersion = 2,
  pluginName = unwrap(__flux_plugin_name()),
  permissions = unwrap(__flux_plugin_permissions()),
  jsonNull = json_null,
  jsonArray = json_array,
  jsonObject = json_object,
  jsonEncode = json_encode,
  jsonDecode = json_decode
}

flux.log = function(level, message) unwrap(__flux_log(tostring(level), tostring(message))) end
flux.sleep = function(milliseconds) unwrap(__flux_sleep(milliseconds)) end
flux.storage = {
  readJson = function(path) return nil_if_null(unwrap(__flux_storage_read_json(path))) end,
  writeJsonAtomic = function(path, value) unwrap(__flux_storage_write_json_atomic(path, json_encode(value))) end,
  remove = function(path) unwrap(__flux_storage_remove(path)) end
}
flux.player = {
  location = function(connection) return unwrap(__flux_player_location(connection)) end,
  reply = function(connection, message) unwrap(__flux_player_reply(connection, message)) end,
  warp = function(connection, world, x, y) unwrap(__flux_player_warp(connection, world, x or 0, y or 0)) end,
  setGhost = function(connection, enabled) return unwrap(__flux_player_set_ghost(connection, enabled)) end,
  setPvp = function(connection, enabled) return unwrap(__flux_player_set_pvp(connection, enabled == true)) end,
  ghost = function(connection) return unwrap(__flux_player_ghost(connection)) end,
  setSpectator = function(connection, enabled) return unwrap(__flux_player_set_spectator(connection, enabled)) end,
  setSpectatorFlySpeed = function(connection, speed) return unwrap(__flux_player_set_spectator_speed(connection, speed)) end
}
flux.chat = {
  broadcast = function(sender, message) unwrap(__flux_chat_broadcast(sender or '', message)) end,
  player = function(connection, sender, message)
    local rendered = (sender == nil or tostring(sender):match('^%s*$')) and tostring(message) or ('<' .. tostring(sender) .. '> ' .. tostring(message))
    unwrap(__flux_chat_reply(connection, rendered))
  end,
  reply = function(connection, message) unwrap(__flux_chat_reply(connection, message)) end
}
flux.commandPermissions = {
  has = function(connection, permission) return unwrap(__flux_permission_has(connection, permission)) end,
  list = function(connection) return unwrap(__flux_permission_list(connection)) end,
  grant = function(connection, permission) return unwrap(__flux_permission_grant(connection, permission)) end,
  revoke = function(connection, permission) return unwrap(__flux_permission_revoke(connection, permission)) end
}
flux.world = {
  list = function() return unwrap(__flux_world_list()) end,
  info = function(world) return unwrap(__flux_world_info(world)) end,
  stats = function(world) return unwrap(__flux_world_stats(world)) end,
  entityStats = function(world) return unwrap(__flux_world_entity_stats(world)) end,
  setClockScale = function(world, scale) return unwrap(__flux_world_set_clock_scale(world, scale)) end,
  setSpawn = function(world, x, y, respawn) return unwrap(__flux_world_set_spawn(world, x, y, respawn == true)) end,
  weather = function(world) return unwrap(__flux_world_weather(world)) end,
  setWeather = function(world, weather, locked) return unwrap(__flux_world_set_weather(world, weather, locked == true)) end,
  protectRegion = function(world, x1, y1, x2, y2, dungeon) return unwrap(__flux_world_protect_region(world, x1, y1, x2, y2, dungeon)) end,
  setDungeonProtected = function(world, dungeon, protected) return unwrap(__flux_world_set_dungeon_protected(world, dungeon, protected)) end,
  protectionAt = function(world, x, y) return unwrap(__flux_world_protection_at(world, x, y)) end,
  flush = function(world) return unwrap(__flux_world_flush(world)) end,
  combat = function(world) return unwrap(__flux_world_combat(world)) end,
  setCombat = function(world, switch, enabled) return unwrap(__flux_world_set_combat(world, switch, enabled == true)) end,
  spawnMonster = function(world, monsterType, x, y, seed) return unwrap(__flux_world_spawn_monster(world, monsterType, seed or 0, x, y)) end,
  sendEntityMessage = function(world, entityId, message, ...) return nil_if_null(unwrap(__flux_world_entity_message(world, entityId, message, json_encode(setmetatable({...}, json_array_mt))))) end
}
flux.root = {
  assetExists = function(path) return unwrap(__flux_root_asset_exists(path)) end,
  assetJson = function(path) return nil_if_null(unwrap(__flux_root_asset_json(path))) end,
  stats = function() return unwrap(__flux_root_stats()) end,
  terrestrialDefinition = function(typeName, sizeName) return unwrap(__flux_root_terrestrial_definition(typeName, sizeName)) end,
  material = function(selector) return nil_if_null(unwrap(__flux_root_material(tostring(selector)))) end,
  mod = function(selector) return nil_if_null(unwrap(__flux_root_mod(tostring(selector)))) end,
  liquid = function(selector) return nil_if_null(unwrap(__flux_root_liquid(tostring(selector)))) end,
  liquidInteraction = function(target, other) return nil_if_null(unwrap(__flux_root_liquid_interaction(target, other))) end,
  liquidMaterialInteraction = function(liquid, material) return nil_if_null(unwrap(__flux_root_liquid_material_interaction(liquid, material))) end,
  liquidModInteraction = function(liquid, mod) return nil_if_null(unwrap(__flux_root_liquid_mod_interaction(liquid, mod))) end
}
local network_default_timeout = unwrap(__flux_network_default_timeout())
flux.network = {
  enabled = unwrap(__flux_network_enabled()),
  tcpRequest = function(host, port, payload, timeout)
    return unwrap(__flux_network_tcp_request(host, port, payload, timeout or network_default_timeout))
  end
}

local loaded_modules = {}
local function restricted_require(module)
  if loaded_modules[module] ~= nil then return loaded_modules[module] end
  loaded_modules[module] = true
  local descriptor = unwrap(__flux_load_module(module))
  local chunk, compile_error = load(descriptor.source, '@' .. descriptor.path)
  if not chunk then loaded_modules[module] = nil; error(compile_error, 2) end
  local ok, result = pcall(chunk)
  if not ok then loaded_modules[module] = nil; error(result, 2) end
  if result == nil then result = true end
  loaded_modules[module] = result
  return result
end
require = restricted_require
flux.require = restricted_require

function __flux_invoke_json(request_json)
  local request = json_decode(request_json)
  local function_name = request.functionName
  if type(function_name) ~= 'string' then error('Flux hook request has no functionName') end
  local callback = _G[function_name]
  if callback == nil then return nil end
  if type(callback) ~= 'function' then error(function_name .. ' is not a function') end
  local output = callback(request.input)
  if output == nil then return nil end
  return json_encode(output)
end

if os then
  os.execute = nil; os.remove = nil; os.rename = nil; os.tmpname = nil
end
io = nil; package = nil; debug = nil; dofile = nil; loadfile = nil
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_support_exact_namespace_and_global_grants() {
        let exact = HashSet::from(["world.read".to_owned()]);
        assert!(require_permission(&exact, "world.read").is_ok());
        assert!(require_permission(&exact, "world.spawn").is_err());
        let namespace = HashSet::from(["world.*".to_owned()]);
        assert!(require_permission(&namespace, "world.spawn").is_ok());
        let all = HashSet::from(["*".to_owned()]);
        assert!(require_permission(&all, "root.read").is_ok());
    }

    #[test]
    fn storage_paths_cannot_escape_plugin_directory() {
        let root = Path::new("plugin/example");
        assert!(checked_path(root, "settings/config.json").is_ok());
        assert!(checked_path(root, "../secret").is_err());
        assert!(checked_path(root, "/absolute").is_err());
    }
}
