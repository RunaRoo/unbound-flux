pub mod host;
pub mod events;
pub mod lua_runtime;

#[cfg(feature = "rustlua")]
mod lua_runtime_luars;
#[cfg(any(feature = "cpplua", feature = "superfast-lua"))]
mod lua_runtime_mlua;

use crate::{command::registry, config::PluginConfig, runtime, scripting::backend::LuaBackend, world::w2::W2Services};
use self::host::PluginHostHandle;
use self::lua_runtime::LuaState;
use anyhow::{Context, Result};
use futures_lite::future;
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};
use std::{collections::{BTreeMap, HashMap, HashSet}, fs, io, path::{Component, Path, PathBuf}, sync::Arc, time::Duration};


#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum PluginCommandDefinition {
    Handler(String),
    Detailed(PluginCommandSpec),
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct PluginCommandSpec {
    pub handler: String,
    pub description: String,
    pub usage: String,
    pub arguments: Vec<String>,
    pub allow_empty: bool,
    pub permission: String,
}

impl PluginCommandDefinition {
    fn handler(&self) -> &str {
        match self {
            Self::Handler(handler) => handler,
            Self::Detailed(spec) => &spec.handler,
        }
    }

    fn spec(&self, command: &str, plugin_description: &str) -> PluginCommandSpec {
        match self {
            Self::Handler(handler) => PluginCommandSpec {
                handler: handler.clone(),
                description: plugin_description.to_owned(),
                usage: format!("/{command} [arguments]"),
                arguments: Vec::new(),
                allow_empty: true,
                permission: String::new(),
            },
            Self::Detailed(spec) => {
                let mut spec = spec.clone();
                if spec.description.trim().is_empty() {
                    spec.description = plugin_description.to_owned();
                }
                if spec.usage.trim().is_empty() {
                    spec.usage = format!("/{command} [arguments]");
                }
                spec
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub license: String,
    pub plugin_api: u32,
    pub class: String,
    pub entrypoint: String,
    pub enabled: bool,
    pub hooks: Vec<String>,
    pub required_plugins: Vec<String>,
    pub optional_plugins: Vec<String>,
    pub conflicts: Vec<String>,
    pub commands: BTreeMap<String, PluginCommandDefinition>,
    pub public: bool,
    pub allow_network: bool,
    pub permissions: Vec<String>,
}

impl Default for PluginManifest {
    fn default() -> Self {
        Self {
            id: "unnamed.plugin".into(), name: "Unnamed Plugin".into(), version: "0.0.0".into(),
            author: "Unknown".into(), description: String::new(), license: "UNLICENSED".into(),
            plugin_api: 1, class: "server".into(), entrypoint: "scripts/main.lua".into(), enabled: true,
            hooks: Vec::new(), required_plugins: Vec::new(), optional_plugins: Vec::new(),
            conflicts: Vec::new(), commands: BTreeMap::new(), public: true, allow_network: false, permissions: Vec::new(),
        }
    }
}

struct LoadedPlugin {
    manifest: PluginManifest,
    root: PathBuf,
    data_root: PathBuf,
    lua: Option<LuaState>,
}

#[derive(Debug, Clone)]
pub struct PluginDescription {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub commands: Vec<String>,
    pub public: bool,
    pub allow_network: bool,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PluginCommandContext {
    pub connection_id: u64,
    pub player_name: String,
    pub player_uuid: String,
    pub command: String,
    pub arguments: String,
    pub administrator: bool,
    pub permissions: Vec<String>,
}

#[derive(Clone)]
pub struct PluginRegistry {
    plugins: Arc<Vec<LoadedPlugin>>,
    command_owners: Arc<HashMap<String, (usize, String)>>,
    maximum_hook_millis: u64,
}

impl PluginRegistry {
    pub fn discover(plugin_config: &PluginConfig, lua_backend: LuaBackend, host: PluginHostHandle, world_w2: W2Services) -> Result<Self> {
        if !plugin_config.enabled {
            return Ok(Self { plugins: Arc::new(Vec::new()), command_owners: Arc::new(HashMap::new()), maximum_hook_millis: plugin_config.maximum_hook_millis });
        }
        let directory = Path::new(&plugin_config.directory);
        fs::create_dir_all(directory).with_context(|| format!("create plugin directory {}", directory.display()))?;
        // What plugins write, and .plugin files unpacked. Neither holds a
        // plugin.toml of its own, so they are not taken for plugins.
        let data_base = directory.join("data");
        let bundle_cache = directory.join(".unpacked");
        let mut roots = Vec::new();
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.is_dir() {
                roots.push(path);
            } else if path.extension().and_then(|value| value.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("plugin")) {
                roots.push(extract_plugin_bundle(&path, &bundle_cache)?);
            }
        }
        roots.sort();

        let mut manifests = Vec::new();
        for root in roots {
            let manifest_path = root.join("plugin.toml");
            if !manifest_path.exists() { continue; }
            let source = fs::read_to_string(&manifest_path)?;
            let manifest: PluginManifest = toml::from_str(&source)
                .with_context(|| format!("parse {}", manifest_path.display()))?;
            if manifest.enabled { manifests.push((root, manifest)); }
        }

        let ids: HashSet<_> = manifests.iter().map(|(_, manifest)| manifest.id.clone()).collect();
        for (_, manifest) in &manifests {
            for dependency in &manifest.required_plugins {
                if !ids.contains(dependency) { anyhow::bail!("plugin {} requires missing plugin {}", manifest.id, dependency); }
            }
            for conflict in &manifest.conflicts {
                if ids.contains(conflict) { anyhow::bail!("plugin {} conflicts with loaded plugin {}", manifest.id, conflict); }
            }
        }

        let reserved = registry::reserved_names();
        let mut plugins = Vec::new();
        let mut owners = HashMap::new();
        for (root, manifest) in manifests {
            let index = plugins.len();
            for (command, definition) in &manifest.commands {
                let canonical = normalize_command(command)?;
                if definition.handler().trim().is_empty() {
                    anyhow::bail!("plugin command '/{}' from {} has an empty handler", canonical, manifest.id);
                }
                let command_spec = definition.spec(&canonical, &manifest.description);
                validate_command_permission(&command_spec.permission).with_context(|| {
                    format!("validate permission for plugin command '/{}' from {}", canonical, manifest.id)
                })?;
                if reserved.contains(canonical.as_str()) {
                    anyhow::bail!("plugin command collision: '{}' from {} collides with a Flux core command", canonical, manifest.id);
                }
                if let Some((existing, _)) = owners.get(&canonical) {
                    anyhow::bail!("plugin command collision: '{}' from {} collides with plugin index {}", canonical, manifest.id, existing);
                }
                owners.insert(canonical, (index, definition.handler().to_owned()));
            }
            let data_root = data_base.join(&manifest.name);
            let lua = if plugin_config.execute {
                match LuaState::load_plugin(
                    lua_backend,
                    Arc::<str>::from(manifest.name.clone()), &root, &data_root,
                    &root.join(&manifest.entrypoint), host.clone(),
                    plugin_config.allow_network && manifest.allow_network,
                    plugin_config.network_timeout_millis,
                    plugin_config.network_max_response_bytes,
                    world_w2.clone(),
                    manifest.permissions.clone(),
                ) {
                    Ok(lua) => Some(lua),
                    Err(error) => {
                        let message = format!("{error:#}");
                        crate::starbound_lua::gameplay::report::record_error(
                            crate::starbound_lua::gameplay::report::classify_error(&message),
                            "PluginLoad",
                            &manifest.name,
                            &message,
                        );
                        return Err(error);
                    }
                }
            } else { None };
            tracing::info!(
                plugin = %manifest.name,
                id = %manifest.id,
                version = %manifest.version,
                commands = manifest.commands.len(),
                lua = lua.is_some(),
                lua_backend = lua.as_ref().map(LuaState::backend_name).unwrap_or("disabled"),
                "plugin loaded"
            );
            plugins.push(LoadedPlugin { manifest, root, data_root, lua });
        }
        Ok(Self { plugins: Arc::new(plugins), command_owners: Arc::new(owners), maximum_hook_millis: plugin_config.maximum_hook_millis })
    }

    pub fn len(&self) -> usize { self.plugins.len() }
    pub fn executing_count(&self) -> usize { self.plugins.iter().filter(|plugin| plugin.lua.is_some()).count() }
    pub fn owns_command(&self, command: &str) -> bool { self.command_owners.contains_key(&command.to_ascii_lowercase()) }
    pub fn describe(&self) -> Vec<String> { self.plugins.iter().map(|p| p.manifest.name.clone()).collect() }
    pub fn descriptions(&self) -> Vec<PluginDescription> {
        self.plugins.iter().map(|p| PluginDescription { id: p.manifest.id.clone(), name: p.manifest.name.clone(), version: p.manifest.version.clone(), author: p.manifest.author.clone(), description: p.manifest.description.clone(), commands: p.manifest.commands.keys().cloned().collect(), public: p.manifest.public, allow_network: p.manifest.allow_network, permissions: p.manifest.permissions.clone() }).collect()
    }

    pub fn command_names(&self) -> Vec<String> {
        let mut names = self.command_owners.keys().cloned().collect::<Vec<_>>();
        names.sort();
        names
    }

    pub fn command_spec(&self, command: &str) -> Option<PluginCommandSpec> {
        let command = command.trim_start_matches('/').to_ascii_lowercase();
        let (plugin_index, _) = self.command_owners.get(&command)?;
        let plugin = &self.plugins[*plugin_index];
        plugin.manifest.commands.iter().find_map(|(declared, definition)| {
            normalize_command(declared).ok().filter(|name| name == &command).map(|_| {
                definition.spec(&command, &plugin.manifest.description)
            })
        })
    }

    pub fn command_help(&self, command: &str) -> Option<String> {
        let command = command.trim_start_matches('/').to_ascii_lowercase();
        let spec = self.command_spec(&command)?;
        let mut lines = vec![format!("{} — {}", spec.usage, spec.description)];
        if !spec.arguments.is_empty() {
            lines.push(format!("Available arguments: {}", spec.arguments.join(", ")));
        }
        if !spec.permission.trim().is_empty() {
            lines.push(format!("Required permission: {}", spec.permission));
        }
        Some(lines.join("\n"))
    }

    pub fn validate_command_arguments(&self, command: &str, arguments: &str) -> Result<()> {
        let Some(spec) = self.command_spec(command) else { return Ok(()); };
        if !spec.allow_empty && arguments.trim().is_empty() {
            anyhow::bail!("{}", self.command_help(command).unwrap_or_else(|| format!("/{command} requires arguments")));
        }
        Ok(())
    }

    pub async fn execute_command(&self, context: PluginCommandContext) -> Result<bool> {
        let command = context.command.to_ascii_lowercase();
        let Some((plugin_index, function_name)) = self.command_owners.get(&command).cloned() else { return Ok(false); };
        let plugin = &self.plugins[plugin_index];
        let Some(lua) = &plugin.lua else { anyhow::bail!("plugin {} is not executing", plugin.manifest.name); };
        let payload = json!({
            "connectionId": context.connection_id,
            "playerName": context.player_name,
            "playerUuid": context.player_uuid,
            "command": context.command,
            "arguments": context.arguments,
            "administrator": context.administrator,
            "permissions": context.permissions,
            "pluginId": plugin.manifest.id,
        });
        enum Outcome { Completed(Result<Option<JsonValue>>), TimedOut }
        let outcome = future::race(
            async { Outcome::Completed(lua.call_command(&function_name, &payload).await) },
            async { runtime::sleep(Duration::from_millis(self.maximum_hook_millis.max(1))).await; Outcome::TimedOut },
        ).await;
        match outcome {
            Outcome::Completed(result) => { result?; Ok(true) }
            Outcome::TimedOut => anyhow::bail!("plugin command /{} timed out in {}", command, plugin.manifest.name),
        }
    }

    pub async fn transform_json_hook(&self, hook: &str, mut value: JsonValue) -> Result<JsonValue> {
        let function_name = hook_function_name(hook);
        for plugin in self.plugins.iter() {
            if !plugin.manifest.hooks.iter().any(|declared| declared == hook) { continue; }
            let Some(lua) = &plugin.lua else { continue; };
            if let Some(output) = lua.call_json_hook(&function_name, &value).await? { value = output; }
        }
        Ok(value)
    }
    pub fn transform_json_hook_sync(&self, hook: &str, mut value: JsonValue) -> Result<JsonValue> {
        let function_name = hook_function_name(hook);
        for plugin in self.plugins.iter() {
            if !plugin.manifest.hooks.iter().any(|declared| declared == hook) { continue; }
            let Some(lua) = &plugin.lua else { continue; };
            if let Some(output) = lua.call_json_hook_sync(&function_name, &value)? { value = output; }
        }
        Ok(value)
    }
    pub async fn notify_json_hook(&self, hook: &str, value: &JsonValue) {
        let function_name = hook_function_name(hook);
        for plugin in self.plugins.iter() {
            if !plugin.manifest.hooks.iter().any(|declared| declared == hook) { continue; }
            if let Some(lua) = &plugin.lua { if let Err(error) = lua.notify_json_hook(&function_name, value).await { tracing::error!(plugin=%plugin.manifest.name, hook, %error, "Lua hook failed"); } }
        }
    }


    /// Publish a catalogued observation-only event.
    pub async fn notify_event(&self, event: events::PluginEventSpec, value: &JsonValue) -> Result<()> {
        if event.mode != events::PluginHookMode::Notify {
            anyhow::bail!("plugin event '{}' is {:?}, not Notify", event.name, event.mode);
        }
        self.notify_json_hook(event.name, value).await;
        Ok(())
    }

    /// Publish a catalogued transform event. Plugins receive the previous
    /// plugin's structured output; the core validates/commits the final value.
    pub async fn transform_event(&self, event: events::PluginEventSpec, value: JsonValue) -> Result<JsonValue> {
        if event.mode != events::PluginHookMode::Transform {
            anyhow::bail!("plugin event '{}' is {:?}, not Transform", event.name, event.mode);
        }
        self.transform_json_hook(event.name, value).await
    }

    /// Publish a cancellable transaction boundary. The standard envelope is a
    /// JSON object containing `cancelled`; plugins may additionally transform
    /// domain fields. This does not expose mutable engine state.
    pub async fn cancellable_event(&self, event: events::PluginEventSpec, mut value: JsonValue) -> Result<JsonValue> {
        if event.mode != events::PluginHookMode::Cancellable {
            anyhow::bail!("plugin event '{}' is {:?}, not Cancellable", event.name, event.mode);
        }
        if let Some(object) = value.as_object_mut() {
            object.entry("cancelled").or_insert(JsonValue::Bool(false));
        } else {
            anyhow::bail!("cancellable plugin event '{}' requires a JSON object envelope", event.name);
        }
        self.transform_json_hook(event.name, value).await
    }
}


fn extract_plugin_bundle(bundle: &Path, cache: &Path) -> Result<PathBuf> {
    let file = fs::File::open(bundle).with_context(|| format!("open plugin bundle {}", bundle.display()))?;
    let mut archive = zip::ZipArchive::new(file).with_context(|| format!("read plugin bundle {}", bundle.display()))?;
    let name = bundle.file_stem().and_then(|value| value.to_str()).unwrap_or("plugin");
    let destination = cache.join(name);
    if destination.exists() { fs::remove_dir_all(&destination)?; }
    fs::create_dir_all(&destination)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let enclosed = entry.enclosed_name().ok_or_else(|| anyhow::anyhow!("plugin bundle contains unsafe path '{}'", entry.name()))?;
        if enclosed.components().any(|component| !matches!(component, Component::Normal(_))) {
            anyhow::bail!("plugin bundle contains invalid path '{}'", entry.name());
        }
        let output = destination.join(enclosed);
        if entry.is_dir() {
            fs::create_dir_all(&output)?;
        } else {
            if let Some(parent) = output.parent() { fs::create_dir_all(parent)?; }
            let mut target = fs::File::create(&output)?;
            io::copy(&mut entry, &mut target)?;
        }
    }
    Ok(destination)
}


fn validate_command_permission(permission: &str) -> Result<()> {
    let permission = permission.trim();
    if permission.is_empty() {
        return Ok(());
    }
    let valid = !permission.contains('*')
        && permission.split('.').all(|segment| {
            !segment.is_empty()
                && segment.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
                })
        });
    if !valid {
        anyhow::bail!("plugin command requirements must use an exact permission, got '{permission}'");
    }
    Ok(())
}

fn normalize_command(command: &str) -> Result<String> {
    let command = command.trim().trim_start_matches('/').to_ascii_lowercase();
    if command.is_empty() || !command.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
        anyhow::bail!("invalid plugin command name '{command}'");
    }
    Ok(command)
}


fn hook_function_name(hook: &str) -> String { format!("on_{}", hook.replace(['.', '-'], "_")) }

#[cfg(test)]
mod command_tests {
    use super::*;

    #[test]
    fn detailed_command_metadata_produces_useful_no_argument_help() {
        let manifest: PluginManifest = toml::from_str(r#"
            id = "example.plugin"
            name = "Example"
            description = "Example plugin"

            [commands.wp]
            handler = "command_wp"
            description = "Travel to a waypoint."
            usage = "/wp <list|tp> [destination]"
            arguments = ["list", "tp <destination>"]
            allow_empty = false
            permission = "waypoints.use"
        "#).unwrap();
        let definition = manifest.commands.get("wp").unwrap();
        let spec = definition.spec("wp", &manifest.description);
        assert!(!spec.allow_empty);
        assert_eq!(spec.usage, "/wp <list|tp> [destination]");
        assert_eq!(spec.arguments, vec!["list", "tp <destination>"]);
        assert_eq!(spec.permission, "waypoints.use");
    }

    #[test]
    fn legacy_string_command_remains_compatible() {
        let manifest: PluginManifest = toml::from_str(r#"
            id = "legacy.plugin"
            name = "Legacy"
            description = "Legacy description"
            commands = { ping = "command_ping" }
        "#).unwrap();
        let spec = manifest.commands.get("ping").unwrap().spec("ping", &manifest.description);
        assert_eq!(spec.handler, "command_ping");
        assert!(spec.allow_empty);
        assert_eq!(spec.usage, "/ping [arguments]");
    }
}
