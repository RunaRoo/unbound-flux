use crate::{game::Vec2, session::SessionHub, world::w2::{W2Services, WorldPacketBroadcast}};
use anyhow::{bail, Result};
use serde_json::Value as JsonValue;
use std::sync::Arc;

/// Narrow process/session services available to server plugins.
///
/// Plugins never receive a native engine handle or mutable World internals.
/// The normal implementation is `PureRustPluginHost`, which composes session
/// policy with actor-owned Rust World services. The legacy adapter exists only
/// when the optional compatibility runtime is compiled and selected.
pub trait PluginHost: Send + Sync {
    fn player_location(&self, connection_id: u64) -> Result<JsonValue>;
    fn player_reply(&self, connection_id: u64, message: &str) -> Result<()>;
    fn player_warp(&self, connection_id: u64, world: &str, x: f64, y: f64) -> Result<()>;
    fn broadcast(&self, sender: &str, message: &str) -> Result<()>;

    fn set_ghost(&self, _connection_id: u64, _enabled: bool) -> Result<bool> {
        bail!("ghost policy is unavailable on this plugin host")
    }
    fn ghost(&self, _connection_id: u64) -> Result<bool> {
        bail!("ghost policy is unavailable on this plugin host")
    }
    fn set_spectator(&self, _connection_id: u64, _enabled: bool) -> Result<JsonValue> {
        bail!("spectator policy is unavailable on this plugin host")
    }
    fn set_spectator_fly_speed(&self, _connection_id: u64, _speed: f32) -> Result<JsonValue> {
        bail!("spectator policy is unavailable on this plugin host")
    }
    fn command_permission_has(&self, _connection_id: u64, _permission: &str) -> Result<bool> {
        bail!("command permission service is unavailable on this plugin host")
    }
    fn command_permission_list(&self, _connection_id: u64) -> Result<Vec<String>> {
        bail!("command permission service is unavailable on this plugin host")
    }
    fn command_permission_grant(&self, _connection_id: u64, _permission: &str) -> Result<Vec<String>> {
        bail!("command permission mutation is unavailable on this plugin host")
    }
    fn command_permission_revoke(&self, _connection_id: u64, _permission: &str) -> Result<Vec<String>> {
        bail!("command permission mutation is unavailable on this plugin host")
    }
    fn world_protect_region(&self, _world: &str, _first: Vec2<i32>, _second: Vec2<i32>, _dungeon_id: u16) -> Result<JsonValue> {
        bail!("World protection service is unavailable on this plugin host")
    }
    fn world_set_dungeon_protected(&self, _world: &str, _dungeon_id: u16, _protected: bool) -> Result<JsonValue> {
        bail!("World protection service is unavailable on this plugin host")
    }
    fn world_protection_at(&self, _world: &str, _position: Vec2<i32>) -> Result<JsonValue> {
        bail!("World protection query is unavailable on this plugin host")
    }
    fn world_weather(&self, _world: &str) -> Result<JsonValue> {
        bail!("World weather service is unavailable on this plugin host")
    }
    fn world_set_weather(&self, _world: &str, _weather: &str, _locked: bool) -> Result<JsonValue> {
        bail!("World weather mutation is unavailable on this plugin host")
    }
    fn world_flush(&self, _world: &str) -> Result<usize> {
        bail!("World flush service is unavailable on this plugin host")
    }
    fn world_combat(&self, _world: &str) -> Result<JsonValue> {
        bail!("World combat service is unavailable on this plugin host")
    }
    fn world_set_combat(&self, _world: &str, _switch: &str, _enabled: bool) -> Result<JsonValue> {
        bail!("World combat service is unavailable on this plugin host")
    }
    fn player_set_pvp(&self, _connection_id: u64, _enabled: bool) -> Result<JsonValue> {
        bail!("PvP service is unavailable on this plugin host")
    }
    fn world_spawn_monster(&self, _world: &str, _monster_type: &str, _seed: u64, _position: Vec2<f32>) -> Result<i32> {
        bail!("World entity service is unavailable on this plugin host")
    }
    fn world_entity_message(&self, _world: &str, _entity_id: i32, _message: &str, _arguments: Vec<JsonValue>) -> Result<JsonValue> {
        bail!("World entity service is unavailable on this plugin host")
    }
}

#[derive(Clone)]
pub struct PluginHostHandle(Arc<dyn PluginHost>);

impl PluginHostHandle {
    pub fn new(host: impl PluginHost + 'static) -> Self { Self(Arc::new(host)) }

    pub fn player_location(&self, connection_id: u64) -> Result<JsonValue> {
        self.0.player_location(connection_id)
    }
    pub fn player_reply(&self, connection_id: u64, message: &str) -> Result<()> {
        self.0.player_reply(connection_id, message)
    }
    pub fn player_warp(&self, connection_id: u64, world: &str, x: f64, y: f64) -> Result<()> {
        self.0.player_warp(connection_id, world, x, y)
    }
    pub fn broadcast(&self, sender: &str, message: &str) -> Result<()> {
        self.0.broadcast(sender, message)
    }
    pub fn set_ghost(&self, connection_id: u64, enabled: bool) -> Result<bool> {
        self.0.set_ghost(connection_id, enabled)
    }
    pub fn ghost(&self, connection_id: u64) -> Result<bool> { self.0.ghost(connection_id) }
    pub fn set_spectator(&self, connection_id: u64, enabled: bool) -> Result<JsonValue> {
        self.0.set_spectator(connection_id, enabled)
    }
    pub fn set_spectator_fly_speed(&self, connection_id: u64, speed: f32) -> Result<JsonValue> {
        self.0.set_spectator_fly_speed(connection_id, speed)
    }
    pub fn command_permission_has(&self, connection_id: u64, permission: &str) -> Result<bool> {
        self.0.command_permission_has(connection_id, permission)
    }
    pub fn command_permission_list(&self, connection_id: u64) -> Result<Vec<String>> {
        self.0.command_permission_list(connection_id)
    }
    pub fn command_permission_grant(&self, connection_id: u64, permission: &str) -> Result<Vec<String>> {
        self.0.command_permission_grant(connection_id, permission)
    }
    pub fn command_permission_revoke(&self, connection_id: u64, permission: &str) -> Result<Vec<String>> {
        self.0.command_permission_revoke(connection_id, permission)
    }
    pub fn world_protect_region(&self, world: &str, first: Vec2<i32>, second: Vec2<i32>, dungeon_id: u16) -> Result<JsonValue> {
        self.0.world_protect_region(world, first, second, dungeon_id)
    }
    pub fn world_set_dungeon_protected(&self, world: &str, dungeon_id: u16, protected: bool) -> Result<JsonValue> {
        self.0.world_set_dungeon_protected(world, dungeon_id, protected)
    }
    pub fn world_protection_at(&self, world: &str, position: Vec2<i32>) -> Result<JsonValue> {
        self.0.world_protection_at(world, position)
    }
    pub fn world_weather(&self, world: &str) -> Result<JsonValue> { self.0.world_weather(world) }
    pub fn world_set_weather(&self, world: &str, weather: &str, locked: bool) -> Result<JsonValue> {
        self.0.world_set_weather(world, weather, locked)
    }
    pub fn world_flush(&self, world: &str) -> Result<usize> { self.0.world_flush(world) }
    pub fn world_combat(&self, world: &str) -> Result<JsonValue> { self.0.world_combat(world) }
    pub fn world_set_combat(&self, world: &str, switch: &str, enabled: bool) -> Result<JsonValue> {
        self.0.world_set_combat(world, switch, enabled)
    }
    pub fn player_set_pvp(&self, connection_id: u64, enabled: bool) -> Result<JsonValue> {
        self.0.player_set_pvp(connection_id, enabled)
    }
    pub fn world_spawn_monster(&self, world: &str, monster_type: &str, seed: u64, position: Vec2<f32>) -> Result<i32> {
        self.0.world_spawn_monster(world, monster_type, seed, position)
    }
    pub fn world_entity_message(&self, world: &str, entity_id: i32, message: &str, arguments: Vec<JsonValue>) -> Result<JsonValue> {
        self.0.world_entity_message(world, entity_id, message, arguments)
    }
}

impl PluginHost for SessionHub {
    fn player_location(&self, connection_id: u64) -> Result<JsonValue> {
        self.player_location_json(connection_id)
    }

    fn player_reply(&self, connection_id: u64, message: &str) -> Result<()> {
        self.whisper(connection_id, message)
    }

    fn player_warp(&self, connection_id: u64, world: &str, _x: f64, _y: f64) -> Result<()> {
        self.request_world(connection_id, world)
    }

    fn broadcast(&self, sender: &str, message: &str) -> Result<()> {
        SessionHub::broadcast(self, sender, message)
    }

    fn set_ghost(&self, connection_id: u64, enabled: bool) -> Result<bool> {
        SessionHub::set_ghost(self, connection_id, enabled)
    }

    fn ghost(&self, connection_id: u64) -> Result<bool> {
        SessionHub::ghost(self, connection_id)
    }

    fn set_spectator(&self, connection_id: u64, enabled: bool) -> Result<JsonValue> {
        Ok(serde_json::to_value(SessionHub::set_spectator(self, connection_id, enabled)?)?)
    }

    fn set_spectator_fly_speed(&self, connection_id: u64, speed: f32) -> Result<JsonValue> {
        Ok(serde_json::to_value(SessionHub::set_spectator_fly_speed(self, connection_id, speed)?)?)
    }
    fn command_permission_has(&self, connection_id: u64, permission: &str) -> Result<bool> {
        SessionHub::has_permission(self, connection_id, permission)
    }
    fn command_permission_list(&self, connection_id: u64) -> Result<Vec<String>> {
        SessionHub::permissions(self, connection_id)
    }
    fn command_permission_grant(&self, connection_id: u64, permission: &str) -> Result<Vec<String>> {
        SessionHub::grant_permission(self, connection_id, permission)
    }
    fn command_permission_revoke(&self, connection_id: u64, permission: &str) -> Result<Vec<String>> {
        SessionHub::revoke_permission(self, connection_id, permission)
    }
}


#[derive(Clone)]
pub struct PureRustPluginHost {
    sessions: SessionHub,
    worlds: W2Services,
}

impl PureRustPluginHost {
    pub fn new(sessions: SessionHub, worlds: W2Services) -> Self { Self { sessions, worlds } }

    fn dispatch(&self, broadcast: WorldPacketBroadcast) {
        let packets = broadcast.packets.into_iter().map(Arc::new).collect::<Vec<_>>();
        for recipient in broadcast.recipients {
            for packet in &packets {
                if let Err(error) = self.sessions.send_shared_packet(recipient, packet.clone()) {
                    tracing::debug!(connection_id = recipient, world = %broadcast.world, %error, "plugin World update recipient disappeared");
                }
            }
        }
    }
}

impl PluginHost for PureRustPluginHost {
    fn player_location(&self, connection_id: u64) -> Result<JsonValue> { self.sessions.player_location_json(connection_id) }
    fn player_reply(&self, connection_id: u64, message: &str) -> Result<()> { self.sessions.whisper(connection_id, message) }
    fn player_warp(&self, connection_id: u64, world: &str, _x: f64, _y: f64) -> Result<()> { self.sessions.request_world(connection_id, world) }
    fn broadcast(&self, sender: &str, message: &str) -> Result<()> { self.sessions.broadcast(sender, message) }
    fn set_ghost(&self, connection_id: u64, enabled: bool) -> Result<bool> { self.sessions.set_ghost(connection_id, enabled) }
    fn ghost(&self, connection_id: u64) -> Result<bool> { self.sessions.ghost(connection_id) }
    fn set_spectator(&self, connection_id: u64, enabled: bool) -> Result<JsonValue> { Ok(serde_json::to_value(self.sessions.set_spectator(connection_id, enabled)?)?) }
    fn set_spectator_fly_speed(&self, connection_id: u64, speed: f32) -> Result<JsonValue> { Ok(serde_json::to_value(self.sessions.set_spectator_fly_speed(connection_id, speed)?)?) }
    fn command_permission_has(&self, connection_id: u64, permission: &str) -> Result<bool> { self.sessions.has_permission(connection_id, permission) }
    fn command_permission_list(&self, connection_id: u64) -> Result<Vec<String>> { self.sessions.permissions(connection_id) }
    fn command_permission_grant(&self, connection_id: u64, permission: &str) -> Result<Vec<String>> { self.sessions.grant_permission(connection_id, permission) }
    fn command_permission_revoke(&self, connection_id: u64, permission: &str) -> Result<Vec<String>> { self.sessions.revoke_permission(connection_id, permission) }
    fn world_protect_region(&self, world: &str, first: Vec2<i32>, second: Vec2<i32>, dungeon_id: u16) -> Result<JsonValue> {
        let (result, broadcast) = self.worlds.protect_region(world, first, second, dungeon_id)?;
        self.dispatch(broadcast);
        Ok(serde_json::to_value(result)?)
    }
    fn world_set_dungeon_protected(&self, world: &str, dungeon_id: u16, protected: bool) -> Result<JsonValue> {
        let (result, broadcast) = self.worlds.set_dungeon_protected(world, dungeon_id, protected)?;
        self.dispatch(broadcast);
        Ok(serde_json::to_value(result)?)
    }
    fn world_protection_at(&self, world: &str, position: Vec2<i32>) -> Result<JsonValue> {
        Ok(serde_json::to_value(self.worlds.protection_at(world, position)?)?)
    }
    fn world_combat(&self, world: &str) -> Result<JsonValue> {
        crate::combat::policy::combat_json(&self.worlds, world)
    }
    fn world_set_combat(&self, world: &str, switch: &str, enabled: bool) -> Result<JsonValue> {
        crate::combat::policy::set_world_combat(&self.sessions, &self.worlds, world, &switch.to_ascii_lowercase(), enabled)?;
        crate::combat::policy::combat_json(&self.worlds, world)
    }
    fn player_set_pvp(&self, connection_id: u64, enabled: bool) -> Result<JsonValue> {
        self.sessions.set_pvp(connection_id, enabled)?;
        let team = crate::combat::policy::refresh_client_team(&self.sessions, &self.worlds, connection_id)?;
        Ok(team.to_json())
    }
    fn world_spawn_monster(&self, world: &str, monster_type: &str, seed: u64, position: Vec2<f32>) -> Result<i32> {
        Ok(self.worlds.spawn_monster(world, monster_type, seed, position)?.id.0)
    }
    fn world_entity_message(&self, world: &str, entity_id: i32, message: &str, arguments: Vec<JsonValue>) -> Result<JsonValue> {
        // Vanilla receiveMessage on a server-mastered entity (its Lua handlers).
        match self.worlds.server_entity_message(
            world,
            0,
            crate::world::tile_protocol::EntityMessageTarget::Entity(entity_id),
            message.to_owned(),
            arguments,
        )? {
            Some(Ok(value)) => Ok(value),
            Some(Err(error)) => bail!("entity message failed: {error}"),
            None => Ok(JsonValue::Null),
        }
    }
    fn world_weather(&self, world: &str) -> Result<JsonValue> {
        Ok(serde_json::to_value(self.worlds.weather_for_world(world)?)?)
    }
    fn world_set_weather(&self, world: &str, weather: &str, locked: bool) -> Result<JsonValue> {
        Ok(serde_json::to_value(self.worlds.set_weather_for_world(world, weather, locked)?)?)
    }
    fn world_flush(&self, world: &str) -> Result<usize> { self.worlds.flush_world(world) }
}
