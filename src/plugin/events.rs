//! Stable semantic event catalog for Flux server plugins.
//!
//! Plugins subscribe to gameplay/server concepts, never packet numbers or
//! internal World structs.  New authority systems should publish one of these
//! events at their transaction boundary rather than exposing mutable engine
//! internals to plugins.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginHookMode {
    Notify,
    Transform,
    Cancellable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginEventSpec {
    pub name: &'static str,
    pub mode: PluginHookMode,
}

pub const SERVER_STARTING: PluginEventSpec = notify("server.starting");
pub const SERVER_READY: PluginEventSpec = notify("server.ready");
pub const SERVER_STOPPING: PluginEventSpec = notify("server.stopping");
pub const SESSION_AUTHENTICATED: PluginEventSpec = notify("session.authenticated");
pub const SESSION_DISCONNECTED: PluginEventSpec = notify("session.disconnected");
pub const WORLD_CLIENT_JOINED: PluginEventSpec = notify("world.client.joined");

// Gameplay event names are reserved now so plugin authors can build against a
// stable vocabulary while the corresponding authorities arrive during 0.36+
// and 0.37. Merely being listed here does not mean the core emits it yet.
pub const CHAT_MESSAGE: PluginEventSpec = cancellable("chat.message");
pub const COMMAND_EXECUTING: PluginEventSpec = cancellable("command.executing");
pub const PLAYER_SPAWNED: PluginEventSpec = notify("player.spawned");
pub const PLAYER_DIED: PluginEventSpec = notify("player.died");
pub const PLAYER_RESPAWNED: PluginEventSpec = notify("player.respawned");
pub const PLAYER_WARPING: PluginEventSpec = cancellable("player.warping");
pub const PLAYER_WARPED: PluginEventSpec = notify("player.warped");
pub const INVENTORY_CHANGING: PluginEventSpec = cancellable("inventory.changing");
pub const INVENTORY_CHANGED: PluginEventSpec = notify("inventory.changed");
pub const CRAFT_COMPLETING: PluginEventSpec = cancellable("craft.completing");
pub const CRAFT_COMPLETED: PluginEventSpec = notify("craft.completed");
pub const OBJECT_INTERACTING: PluginEventSpec = cancellable("object.interacting");
pub const OBJECT_INTERACTED: PluginEventSpec = notify("object.interacted");
pub const OBJECT_PLACED: PluginEventSpec = notify("object.placed");
pub const OBJECT_BROKEN: PluginEventSpec = notify("object.broken");
pub const ENTITY_SPAWNED: PluginEventSpec = notify("entity.spawned");
pub const ENTITY_DAMAGING: PluginEventSpec = transform("entity.damaging");
pub const ENTITY_DAMAGED: PluginEventSpec = notify("entity.damaged");
pub const ENTITY_DESTROYED: PluginEventSpec = notify("entity.destroyed");
pub const WORLD_LOADED: PluginEventSpec = notify("world.loaded");
pub const WORLD_SAVING: PluginEventSpec = notify("world.saving");
pub const WORLD_SAVED: PluginEventSpec = notify("world.saved");
pub const WORLD_WEATHER_CHANGING: PluginEventSpec = transform("world.weather.changing");
pub const WORLD_WEATHER_CHANGED: PluginEventSpec = notify("world.weather.changed");

pub const ALL_EVENTS: &[PluginEventSpec] = &[
    SERVER_STARTING,
    SERVER_READY,
    SERVER_STOPPING,
    SESSION_AUTHENTICATED,
    SESSION_DISCONNECTED,
    WORLD_CLIENT_JOINED,
    CHAT_MESSAGE,
    COMMAND_EXECUTING,
    PLAYER_SPAWNED,
    PLAYER_DIED,
    PLAYER_RESPAWNED,
    PLAYER_WARPING,
    PLAYER_WARPED,
    INVENTORY_CHANGING,
    INVENTORY_CHANGED,
    CRAFT_COMPLETING,
    CRAFT_COMPLETED,
    OBJECT_INTERACTING,
    OBJECT_INTERACTED,
    OBJECT_PLACED,
    OBJECT_BROKEN,
    ENTITY_SPAWNED,
    ENTITY_DAMAGING,
    ENTITY_DAMAGED,
    ENTITY_DESTROYED,
    WORLD_LOADED,
    WORLD_SAVING,
    WORLD_SAVED,
    WORLD_WEATHER_CHANGING,
    WORLD_WEATHER_CHANGED,
];

pub fn find(name: &str) -> Option<PluginEventSpec> {
    ALL_EVENTS.iter().copied().find(|event| event.name == name)
}

const fn notify(name: &'static str) -> PluginEventSpec {
    PluginEventSpec { name, mode: PluginHookMode::Notify }
}
const fn transform(name: &'static str) -> PluginEventSpec {
    PluginEventSpec { name, mode: PluginHookMode::Transform }
}
const fn cancellable(name: &'static str) -> PluginEventSpec {
    PluginEventSpec { name, mode: PluginHookMode::Cancellable }
}
