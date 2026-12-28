//! Flux server-plugin Lua runtime.
//!
//! This runtime is server-side only and is intentionally isolated from the
//! Starbound gameplay Lua runtime in `crate::starbound_lua::gameplay`.

use crate::{plugin::host::PluginHostHandle, runtime, world::w2::W2Services};
use anyhow::{Context, Result};
use async_lock::Mutex;
use futures_lite::io::{AsyncReadExt, AsyncWriteExt};
use mlua::{Lua, LuaSerdeExt, Value};
use serde_json::Value as JsonValue;
use std::{collections::HashSet, fs, path::{Component, Path, PathBuf}, sync::Arc, time::Duration};

const PLUGIN_MAX_ASSET_JSON_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
pub struct LuaState {
    name: Arc<str>,
    lua: Arc<Mutex<Lua>>,
}

impl LuaState {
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
        let lua = Lua::new();
        install_flux_api(&lua, name.clone(), data_root.to_path_buf(), host, allow_network, network_timeout_millis, network_max_response_bytes, world_w2, permissions)
            .context("install Flux Lua API")?;
        install_module_loader(&lua, source_root).context("install restricted Lua module loader")?;

        let source = fs::read_to_string(entry)
            .with_context(|| format!("read Lua entry {}", entry.display()))?;
        let chunk_name = entry.to_string_lossy().into_owned();
        lua.load(&source)
            .set_name(chunk_name)
            .exec()
            .with_context(|| format!("execute Lua plugin {}", entry.display()))?;

        Ok(Self { name, lua: Arc::new(Mutex::new(lua)) })
    }

    pub async fn call_json_hook(&self, function_name: &str, input: &JsonValue) -> Result<Option<JsonValue>> {
        let lua = self.lua.lock().await;
        call_json(&lua, &self.name, function_name, input, true).await
    }

    pub fn call_json_hook_sync(&self, function_name: &str, input: &JsonValue) -> Result<Option<JsonValue>> {
        let mut callback = crate::diagnostics::callback_scope(
            "plugin.lua",
            function_name,
            self.name.to_string(),
        );
        let result = (|| {
            let Some(lua) = self.lua.try_lock() else {
                anyhow::bail!("Lua state {} is busy with another hook", self.name);
            };
            let globals = lua.globals();
            let function = match globals.get::<Value>(function_name)? {
                Value::Function(function) => function,
                Value::Nil => return Ok(None),
                other => anyhow::bail!(
                    "Lua function {function_name} in {} is {}",
                    self.name,
                    other.type_name()
                ),
            };
            let argument = lua.to_value(input)?;
            let result: Value = function
                .call(argument)
                .with_context(|| format!("execute {function_name} in {}", self.name))?;
            if matches!(result, Value::Nil) {
                return Ok(None);
            }
            Ok(Some(lua.from_value(result)?))
        })();
        match &result {
            Ok(Some(_)) => callback.finish("ok", Some("return=value".into())),
            Ok(None) => callback.finish("ok", Some("return=nil-or-missing".into())),
            Err(error) => callback.finish_error(error.to_string()),
        }
        result
    }

    pub async fn notify_json_hook(&self, function_name: &str, input: &JsonValue) -> Result<bool> {
        Ok(self.call_json_hook(function_name, input).await?.is_some())
    }

    pub async fn call_command(&self, function_name: &str, context: &JsonValue) -> Result<Option<JsonValue>> {
        self.call_json_hook(function_name, context).await
    }

    pub fn name(&self) -> &str { &self.name }
}

async fn call_json(lua: &Lua, name: &str, function_name: &str, input: &JsonValue, async_call: bool) -> Result<Option<JsonValue>> {
    let mut callback = crate::diagnostics::callback_scope(
        "plugin.lua",
        function_name,
        name,
    );
    let result = async {
        let globals = lua.globals();
        let function = match globals
            .get::<Value>(function_name)
            .with_context(|| format!("resolve Lua function {function_name} in {name}"))?
        {
            Value::Function(function) => function,
            Value::Nil => return Ok(None),
            other => anyhow::bail!(
                "Lua function {function_name} in {name} is {}",
                other.type_name()
            ),
        };
        let argument = lua.to_value(input)?;
        let result: Value = if async_call {
            function.call_async(argument).await
        } else {
            function.call(argument)
        }
        .with_context(|| format!("execute Lua function {function_name} in {name}"))?;
        if matches!(result, Value::Nil) {
            return Ok(None);
        }
        Ok(Some(lua.from_value(result)?))
    }
    .await;
    match &result {
        Ok(Some(_)) => callback.finish("ok", Some("return=value".into())),
        Ok(None) => callback.finish("ok", Some("return=nil-or-missing".into())),
        Err(error) => callback.finish_error(error.to_string()),
    }
    result
}

fn checked_path(root: &Path, relative: &str) -> mlua::Result<PathBuf> {
    let path = Path::new(relative);
    if path.is_absolute() || path.components().any(|part| !matches!(part, Component::Normal(_))) {
        return Err(mlua::Error::RuntimeError(format!("invalid plugin storage path '{relative}'")));
    }
    Ok(root.join(path))
}

fn install_flux_api(lua: &Lua, plugin_name: Arc<str>, data_root: PathBuf, host: PluginHostHandle, allow_network: bool, network_timeout_millis: u64, network_max_response_bytes: usize, world_w2: W2Services, permissions: Vec<String>) -> mlua::Result<()> {
    let flux = lua.create_table()?;
    flux.set("apiVersion", 2)?;
    flux.set("pluginName", plugin_name.as_ref())?;

    let log_name = plugin_name.clone();
    flux.set("log", lua.create_function(move |_, (level, message): (String, String)| {
        match level.to_ascii_lowercase().as_str() {
            "trace" => tracing::trace!(target: "lua_plugin", plugin = %log_name, "{message}"),
            "debug" => tracing::debug!(target: "lua_plugin", plugin = %log_name, "{message}"),
            "warn" | "warning" => tracing::warn!(target: "lua_plugin", plugin = %log_name, "{message}"),
            "error" => tracing::error!(target: "lua_plugin", plugin = %log_name, "{message}"),
            _ => tracing::info!(target: "lua_plugin", plugin = %log_name, "{message}"),
        }
        Ok(())
    })?)?;
    flux.set("sleep", lua.create_async_function(|_, millis: u64| async move {
        runtime::sleep(Duration::from_millis(millis)).await;
        Ok(())
    })?)?;

    let storage = lua.create_table()?;
    let read_root = data_root.clone();
    storage.set("readJson", lua.create_function(move |lua, relative: String| {
        let path = checked_path(&read_root, &relative)?;
        if !path.exists() { return Ok(Value::Nil); }
        let bytes = fs::read(&path).map_err(mlua::Error::external)?;
        let value: JsonValue = serde_json::from_slice(&bytes).map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let write_root = data_root.clone();
    storage.set("writeJsonAtomic", lua.create_function(move |lua, (relative, value): (String, Value)| {
        let path = checked_path(&write_root, &relative)?;
        if let Some(parent) = path.parent() { fs::create_dir_all(parent).map_err(mlua::Error::external)?; }
        let value: JsonValue = lua.from_value(value)?;
        let bytes = serde_json::to_vec_pretty(&value).map_err(mlua::Error::external)?;
        let temporary = path.with_extension("tmp");
        fs::write(&temporary, bytes).map_err(mlua::Error::external)?;
        fs::rename(&temporary, &path).map_err(mlua::Error::external)?;
        Ok(())
    })?)?;
    let remove_root = data_root.clone();
    storage.set("remove", lua.create_function(move |_, relative: String| {
        let path = checked_path(&remove_root, &relative)?;
        if path.exists() { fs::remove_file(path).map_err(mlua::Error::external)?; }
        Ok(())
    })?)?;
    flux.set("storage", storage)?;

    let player = lua.create_table()?;
    let location_host = host.clone();
    player.set("location", lua.create_function(move |lua, connection_id: u64| {
        let value = location_host.player_location(connection_id).map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let whisper_host = host.clone();
    player.set("reply", lua.create_function(move |_, (connection_id, message): (u64, String)| {
        whisper_host.player_reply(connection_id, &message).map_err(mlua::Error::external)
    })?)?;
    let warp_host = host.clone();
    player.set("warp", lua.create_function(move |_, (connection_id, world, x, y): (u64, String, f64, f64)| {
        warp_host.player_warp(connection_id, &world, x, y).map_err(mlua::Error::external)
    })?)?;
    let ghost_host = host.clone();
    player.set("setGhost", lua.create_function(move |_, (connection_id, enabled): (u64, bool)| {
        ghost_host.set_ghost(connection_id, enabled).map_err(mlua::Error::external)
    })?)?;
    let ghost_query_host = host.clone();
    player.set("ghost", lua.create_function(move |_, connection_id: u64| {
        ghost_query_host.ghost(connection_id).map_err(mlua::Error::external)
    })?)?;
    let spectator_host = host.clone();
    player.set("setSpectator", lua.create_function(move |lua, (connection_id, enabled): (u64, bool)| {
        let value = spectator_host.set_spectator(connection_id, enabled).map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let speed_host = host.clone();
    player.set("setSpectatorFlySpeed", lua.create_function(move |lua, (connection_id, speed): (u64, f32)| {
        let value = speed_host.set_spectator_fly_speed(connection_id, speed).map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    flux.set("player", player)?;

    let chat = lua.create_table()?;
    let broadcast_host = host.clone();
    chat.set("broadcast", lua.create_function(move |_, (sender, message): (String, String)| {
        let rendered = if sender.trim().is_empty() { message } else { format!("<{}> {}", sender.trim(), message) };
        broadcast_host.broadcast("", &rendered).map_err(mlua::Error::external)
    })?)?;
    let named_whisper_host = host.clone();
    chat.set("player", lua.create_function(move |_, (connection_id, sender, message): (u64, String, String)| {
        let rendered = if sender.trim().is_empty() { message } else { format!("<{}> {}", sender.trim(), message) };
        named_whisper_host.player_reply(connection_id, &rendered).map_err(mlua::Error::external)
    })?)?;
    flux.set("chat", chat)?;

    let permissions: Arc<HashSet<String>> = Arc::new(permissions.into_iter().map(|value| value.to_ascii_lowercase()).collect());
    let mut permission_values = permissions.iter().cloned().collect::<Vec<_>>();
    permission_values.sort();
    flux.set("permissions", lua.to_value(&permission_values)?)?;

    let command_permissions = lua.create_table()?;
    let permission_has_host = host.clone();
    let permission_has_caps = permissions.clone();
    command_permissions.set("has", lua.create_function(move |_, (connection_id, permission): (u64, String)| {
        require_permission(&permission_has_caps, "permissions.read")?;
        permission_has_host.command_permission_has(connection_id, &permission).map_err(mlua::Error::external)
    })?)?;
    let permission_list_host = host.clone();
    let permission_list_caps = permissions.clone();
    command_permissions.set("list", lua.create_function(move |lua, connection_id: u64| {
        require_permission(&permission_list_caps, "permissions.read")?;
        let value = permission_list_host.command_permission_list(connection_id).map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let permission_grant_host = host.clone();
    let permission_grant_caps = permissions.clone();
    command_permissions.set("grant", lua.create_function(move |lua, (connection_id, permission): (u64, String)| {
        require_permission(&permission_grant_caps, "permissions.manage")?;
        let value = permission_grant_host.command_permission_grant(connection_id, &permission).map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let permission_revoke_host = host.clone();
    let permission_revoke_caps = permissions.clone();
    command_permissions.set("revoke", lua.create_function(move |lua, (connection_id, permission): (u64, String)| {
        require_permission(&permission_revoke_caps, "permissions.manage")?;
        let value = permission_revoke_host.command_permission_revoke(connection_id, &permission).map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    flux.set("commandPermissions", command_permissions)?;

    let world = lua.create_table()?;
    let list_services = world_w2.clone();
    let list_permissions = permissions.clone();
    world.set("list", lua.create_function(move |lua, ()| {
        require_permission(&list_permissions, "world.read")?;
        let value = list_services.list_worlds().map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let info_services = world_w2.clone();
    let info_permissions = permissions.clone();
    world.set("info", lua.create_function(move |lua, world_id: String| {
        require_permission(&info_permissions, "world.read")?;
        let value = info_services.world_info(&world_id).map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let stats_services = world_w2.clone();
    let stats_permissions = permissions.clone();
    world.set("stats", lua.create_function(move |lua, world_id: String| {
        require_permission(&stats_permissions, "world.read")?;
        let value = stats_services.world_stats(&world_id).map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let entity_stats_services = world_w2.clone();
    let entity_stats_permissions = permissions.clone();
    world.set("entityStats", lua.create_function(move |lua, world_id: String| {
        require_permission(&entity_stats_permissions, "world.read")?;
        let value = entity_stats_services.entity_stats(&world_id).map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let clock_services = world_w2.clone();
    let clock_permissions = permissions.clone();
    world.set("setClockScale", lua.create_function(move |lua, (world_id, scale): (String, f32)| {
        require_permission(&clock_permissions, "world.clock")?;
        let value = clock_services.set_clock_scale_for_world(&world_id, scale).map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let spawn_services = world_w2.clone();
    let spawn_permissions = permissions.clone();
    world.set("setSpawn", lua.create_function(move |lua, (world_id, x, y, respawn): (String, f32, f32, Option<bool>)| {
        require_permission(&spawn_permissions, "world.spawn")?;
        let value = spawn_services
            .set_spawn_for_world(&world_id, crate::game::Vec2::new(x, y), respawn.unwrap_or(false))
            .map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let protect_host = host.clone();
    let protect_permissions = permissions.clone();
    world.set("protectRegion", lua.create_function(move |lua, (world_id, x1, y1, x2, y2, dungeon_id): (String, i32, i32, i32, i32, u16)| {
        require_permission(&protect_permissions, "world.protection")?;
        let value = protect_host.world_protect_region(
            &world_id, crate::game::Vec2::new(x1, y1), crate::game::Vec2::new(x2, y2), dungeon_id
        ).map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let protection_toggle_host = host.clone();
    let protection_toggle_permissions = permissions.clone();
    world.set("setDungeonProtected", lua.create_function(move |lua, (world_id, dungeon_id, protected): (String, u16, bool)| {
        require_permission(&protection_toggle_permissions, "world.protection")?;
        let value = protection_toggle_host.world_set_dungeon_protected(&world_id, dungeon_id, protected)
            .map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let protection_at_host = host.clone();
    let protection_at_permissions = permissions.clone();
    world.set("protectionAt", lua.create_function(move |lua, (world_id, x, y): (String, i32, i32)| {
        require_permission(&protection_at_permissions, "world.read")?;
        let value = protection_at_host.world_protection_at(&world_id, crate::game::Vec2::new(x, y))
            .map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let weather_host = host.clone();
    let weather_permissions = permissions.clone();
    world.set("weather", lua.create_function(move |lua, world_id: String| {
        require_permission(&weather_permissions, "world.read")?;
        let value = weather_host.world_weather(&world_id).map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let set_weather_host = host.clone();
    let set_weather_permissions = permissions.clone();
    world.set("setWeather", lua.create_function(move |lua, (world_id, weather, locked): (String, String, Option<bool>)| {
        require_permission(&set_weather_permissions, "world.weather")?;
        let value = set_weather_host.world_set_weather(&world_id, &weather, locked.unwrap_or(false))
            .map_err(mlua::Error::external)?;
        lua.to_value(&value)
    })?)?;
    let flush_host = host.clone();
    let flush_permissions = permissions.clone();
    world.set("flush", lua.create_function(move |_, world_id: String| {
        require_permission(&flush_permissions, "world.flush")?;
        flush_host.world_flush(&world_id).map_err(mlua::Error::external)
    })?)?;
    flux.set("world", world)?;

    let root = lua.create_table()?;
    let asset_exists_services = world_w2.clone();
    let asset_exists_permissions = permissions.clone();
    root.set("assetExists", lua.create_function(move |_, path: String| {
        require_permission(&asset_exists_permissions, "root.read")?;
        Ok(asset_exists_services.root().assets().asset_exists(&path))
    })?)?;
    let asset_json_services = world_w2.clone();
    let asset_json_permissions = permissions.clone();
    root.set("assetJson", lua.create_function(move |lua, path: String| {
        require_permission(&asset_json_permissions, "root.read")?;
        let value = asset_json_services.root().assets().read_json(&path)
            .map_err(mlua::Error::external)?;
        let encoded = serde_json::to_vec(value.as_ref()).map_err(mlua::Error::external)?;
        if encoded.len() > PLUGIN_MAX_ASSET_JSON_BYTES {
            return Err(mlua::Error::RuntimeError(format!(
                "JSON asset '{}' exceeds PluginAPI limit of {} bytes",
                path,
                PLUGIN_MAX_ASSET_JSON_BYTES
            )));
        }
        lua.to_value(value.as_ref())
    })?)?;
    let root_services = world_w2.clone();
    let root_permissions = permissions.clone();
    root.set("stats", lua.create_function(move |lua, ()| {
        require_permission(&root_permissions, "root.read")?;
        let root = root_services.root();
        let report = root.gameplay_database_report();
        lua.to_value(&serde_json::json!({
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
        }))
    })?)?;

    let terrestrial_services = world_w2.clone();
    let terrestrial_permissions = permissions.clone();
    root.set("terrestrialDefinition", lua.create_function(move |lua, (type_name, size_name): (String, String)| {
        require_permission(&terrestrial_permissions, "root.read")?;
        let definition = terrestrial_services
            .root()
            .resolve_terrestrial_definition(&type_name, &size_name)
            .map_err(mlua::Error::external)?;
        lua.to_value(&definition)
    })?)?;

    let material_services = world_w2.clone();
    let material_permissions = permissions.clone();
    root.set("material", lua.create_function(move |lua, selector: String| {
        require_permission(&material_permissions, "root.read")?;
        let root = material_services.root();
        let definition = selector.parse::<u16>().ok()
            .and_then(|id| root.material_definition(id))
            .or_else(|| root.gameplay().material_named(&selector));
        lua.to_value(&definition)
    })?)?;
    let mod_services = world_w2.clone();
    let mod_permissions = permissions.clone();
    root.set("mod", lua.create_function(move |lua, selector: String| {
        require_permission(&mod_permissions, "root.read")?;
        let root = mod_services.root();
        let definition = selector.parse::<u16>().ok()
            .and_then(|id| root.mod_definition(id))
            .or_else(|| root.gameplay().mod_named(&selector));
        lua.to_value(&definition)
    })?)?;
    let liquid_services = world_w2.clone();
    let liquid_permissions = permissions.clone();
    root.set("liquid", lua.create_function(move |lua, selector: String| {
        require_permission(&liquid_permissions, "root.read")?;
        let root = liquid_services.root();
        let definition = selector.parse::<u8>().ok()
            .and_then(|id| root.liquid_definition(id))
            .or_else(|| root.gameplay().liquid_named(&selector));
        lua.to_value(&definition)
    })?)?;
    let interaction_services = world_w2.clone();
    let interaction_permissions = permissions.clone();
    root.set("liquidInteraction", lua.create_function(move |lua, (target, other): (u8, u8)| {
        require_permission(&interaction_permissions, "root.read")?;
        lua.to_value(&interaction_services.root().liquid_interaction(target, other))
    })?)?;
    let interaction_services = world_w2.clone();
    let interaction_permissions = permissions.clone();
    root.set("liquidMaterialInteraction", lua.create_function(move |lua, (liquid, material): (u8, u16)| {
        require_permission(&interaction_permissions, "root.read")?;
        lua.to_value(&interaction_services.root().liquid_material_interaction(liquid, material))
    })?)?;
    let interaction_services = world_w2.clone();
    let interaction_permissions = permissions.clone();
    root.set("liquidModInteraction", lua.create_function(move |lua, (liquid, tile_mod): (u8, u16)| {
        require_permission(&interaction_permissions, "root.read")?;
        lua.to_value(&interaction_services.root().liquid_mod_interaction(liquid, tile_mod))
    })?)?;
    flux.set("root", root)?;

    let network = lua.create_table()?;
    network.set("enabled", allow_network)?;
    network.set("tcpRequest", lua.create_async_function(move |lua, (host, port, payload, timeout): (String, u16, mlua::LuaString, Option<u64>)| {
        let bytes = payload.as_bytes().to_vec();
        async move {
            if !allow_network {
                return Err(mlua::Error::RuntimeError("plugin network access is disabled".into()));
            }
            if host.trim().is_empty() || host.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err(mlua::Error::RuntimeError("invalid network host".into()));
            }
            let timeout_ms = timeout.unwrap_or(network_timeout_millis).min(network_timeout_millis.max(1));
            let address = format!("{}:{}", host, port);
            enum Outcome<T> { Done(T), Timeout }
            let result = futures_lite::future::race(
                async {
                    let value = async {
                        let mut stream = async_net::TcpStream::connect(&address).await?;
                        stream.write_all(&bytes).await?;
                        stream.flush().await?;
                        let mut output = Vec::new();
                        let mut chunk = vec![0u8; 8192];
                        loop {
                            let amount = stream.read(&mut chunk).await?;
                            if amount == 0 { break; }
                            if output.len() + amount > network_max_response_bytes {
                                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "plugin network response exceeds configured limit"));
                            }
                            output.extend_from_slice(&chunk[..amount]);
                        }
                        Ok::<_, std::io::Error>(output)
                    }.await;
                    Outcome::Done(value)
                },
                async { runtime::sleep(Duration::from_millis(timeout_ms.max(1))).await; Outcome::Timeout },
            ).await;
            match result {
                Outcome::Done(Ok(output)) => Ok(Value::String(lua.create_string(&output)?)),
                Outcome::Done(Err(error)) => Err(mlua::Error::external(error)),
                Outcome::Timeout => Err(mlua::Error::RuntimeError(format!("plugin network request timed out after {} ms", timeout_ms))),
            }
        }
    })?)?;
    flux.set("network", network)?;

    lua.globals().set("flux", flux)?;
    Ok(())
}

fn require_permission(permissions: &HashSet<String>, requested: &str) -> mlua::Result<()> {
    let requested = requested.to_ascii_lowercase();
    let namespace = requested.split_once('.').map(|(namespace, _)| format!("{namespace}.*"));
    if permissions.contains("*")
        || permissions.contains(&requested)
        || namespace.as_ref().is_some_and(|value| permissions.contains(value))
    {
        return Ok(());
    }
    Err(mlua::Error::RuntimeError(format!(
        "plugin permission '{requested}' is required"
    )))
}

fn install_module_loader(lua: &Lua, root: &Path) -> mlua::Result<()> {
    let root = root.to_path_buf();
    let loaded = lua.create_table()?;
    lua.globals().set("_fluxLoadedModules", loaded.clone())?;
    let require = lua.create_function(move |lua, module: String| {
        if module.is_empty() || module.starts_with('.') || module.contains("..") ||
            !module.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) {
            return Err(mlua::Error::RuntimeError(format!("invalid Lua module name '{module}'")));
        }
        let loaded: mlua::Table = lua.globals().get("_fluxLoadedModules")?;
        let existing: Value = loaded.get(module.as_str())?;
        if !matches!(existing, Value::Nil) { return Ok(existing); }
        let relative = module.replace('.', "/");
        let direct = root.join(format!("{relative}.lua"));
        let init = root.join(&relative).join("init.lua");
        let path = if direct.is_file() { direct } else if init.is_file() { init } else {
            return Err(mlua::Error::RuntimeError(format!("Lua module '{module}' not found")));
        };
        loaded.set(module.as_str(), true)?;
        let source = fs::read_to_string(&path).map_err(mlua::Error::external)?;
        let result = match lua.load(&source).set_name(path.to_string_lossy().into_owned()).eval::<Value>() {
            Ok(Value::Nil) => Value::Boolean(true),
            Ok(value) => value,
            Err(error) => { loaded.set(module.as_str(), Value::Nil)?; return Err(error); }
        };
        loaded.set(module.as_str(), result.clone())?;
        Ok(result)
    })?;
    lua.globals().set("require", require.clone())?;
    let flux: mlua::Table = lua.globals().get("flux")?;
    flux.set("require", require)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_permission_namespace_is_supported() {
        let direct = HashSet::from(["world.read".to_string()]);
        assert!(require_permission(&direct, "world.read").is_ok());
        assert!(require_permission(&direct, "world.spawn").is_err());

        let namespace = HashSet::from(["world.*".to_string()]);
        assert!(require_permission(&namespace, "world.spawn").is_ok());

        let wildcard = HashSet::from(["*".to_string()]);
        assert!(require_permission(&wildcard, "world.clock").is_ok());
    }
}
