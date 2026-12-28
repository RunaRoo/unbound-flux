//! Combat switches: server-wide `engine.enable_pvp`, per-World properties,
//! and the per-connection ClientContext team (Vanilla
//! `UniverseServer::setPvp`). Shared by commands and the plugin API.
use super::{client_team, EntityDamageTeam, PROPERTY_INVINCIBLE_ENTITIES, PROPERTY_INVINCIBLE_PLAYERS, PROPERTY_PVP};
use crate::{session::SessionHub, world::w2::W2Services};
use anyhow::{bail, Context, Result};
use serde_json::json;

/// Recompute and send a connection's ClientContext team.
pub fn refresh_client_team(sessions: &SessionHub, worlds: &W2Services, id: u64) -> Result<EntityDamageTeam> {
    let session = sessions.snapshot(id).context("team refresh session disappeared")?;
    let policy = match session.world.as_deref() {
        Some(world) => worlds.world_combat_policy(world)?,
        None => super::WorldCombatPolicy::default(),
    };
    let team = client_team(
        u16::try_from(id).context("connection id exceeds u16")?,
        session.pvp,
        worlds.enable_pvp(),
        policy,
    );
    // updateTeams: a PvP player in a party uses the party's PvP team.
    let team = match session.player_uuid.as_deref().map(|uuid| sessions.pvp_team(uuid)) {
        Some(number) if number != 0 && team.team_type == super::TeamType::Pvp => EntityDamageTeam::new(super::TeamType::Pvp, number),
        _ => team,
    };
    sessions.send_client_context(id, None, Some(team))?;
    Ok(team)
}

/// Set one World combat switch: `pvp`, `playerdamage`, `entitydamage` or
/// `damage` (both damage switches). PvP changes re-send the teams of the
/// Players in that World.
pub fn set_world_combat(sessions: &SessionHub, worlds: &W2Services, world: &str, switch: &str, enabled: bool) -> Result<()> {
    match switch {
        "pvp" => {
            worlds.set_world_property(world, PROPERTY_PVP, json!(enabled))?;
            let canonical = worlds.world_info(world)?.world;
            for session in sessions.snapshots().into_iter().filter(|s| s.world.as_deref() == Some(canonical.as_str())) {
                refresh_client_team(sessions, worlds, session.connection_id)?;
            }
        }
        "playerdamage" => { worlds.set_world_property(world, PROPERTY_INVINCIBLE_PLAYERS, json!(!enabled))?; }
        "entitydamage" => { worlds.set_world_property(world, PROPERTY_INVINCIBLE_ENTITIES, json!(!enabled))?; }
        "damage" => {
            worlds.set_world_property(world, PROPERTY_INVINCIBLE_PLAYERS, json!(!enabled))?;
            worlds.set_world_property(world, PROPERTY_INVINCIBLE_ENTITIES, json!(!enabled))?;
        }
        other => bail!("unknown combat switch '{other}' (pvp|playerdamage|entitydamage|damage)"),
    }
    Ok(())
}

/// JSON view for commands and plugins.
pub fn combat_json(worlds: &W2Services, world: &str) -> Result<serde_json::Value> {
    let policy = worlds.world_combat_policy(world)?;
    Ok(json!({
        "serverPvp": worlds.enable_pvp(),
        "pvp": policy.pvp,
        "playerDamage": !policy.invincible_players,
        "entityDamage": !policy.invincible_entities,
    }))
}
