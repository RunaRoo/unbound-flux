//! Combat core, ported from Vanilla Starbound 1.4.4:
//! `StarDamageTypes`, `StarDamage`, `StarDamageManager` and the geometry
//! they depend on. Entity-specific parts (Monster touch damage, hit polys,
//! damage application through status Lua) live with the entities; this module
//! is pure and owns no World state.
pub mod geometry;
pub mod manager;
pub mod policy;
pub mod source;
pub mod spatial;
pub mod team;

pub use manager::{AuthoritativeHit, Combatant, DamageManager};
pub use source::{DamageArea, DamageSource, Knockback};
pub use team::{EntityDamageTeam, TeamType};

/// Vanilla World property: the stock `player_primary.lua` returns no damage
/// notifications while it is true (Vanilla sets it on ship worlds).
pub const PROPERTY_INVINCIBLE_PLAYERS: &str = "invinciblePlayers";
/// Flux World switch: false refuses PvP teams inside this World.
pub const PROPERTY_PVP: &str = "flux.pvp";
/// Flux World switch: true makes server entities (monsters, NPCs) undamageable.
pub const PROPERTY_INVINCIBLE_ENTITIES: &str = "flux.invincibleEntities";

/// Combat switches of one World. Defaults are Vanilla.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorldCombatPolicy {
    pub pvp: bool,
    pub invincible_players: bool,
    pub invincible_entities: bool,
}

impl Default for WorldCombatPolicy {
    fn default() -> Self { Self { pvp: true, invincible_players: false, invincible_entities: false } }
}

/// Vanilla `UniverseServer::setPvp` team for a connection: PvP uses the
/// party team, else `soloPvpTeam(clientId)`; otherwise Friendly. Flux has no
/// parties yet, so PvP always uses the solo team.
pub fn client_team(connection_id: u16, wants_pvp: bool, server_pvp: bool, world: WorldCombatPolicy) -> EntityDamageTeam {
    if wants_pvp && server_pvp && world.pvp {
        EntityDamageTeam::new(TeamType::Pvp, connection_id)
    } else {
        EntityDamageTeam::new(TeamType::Friendly, 0)
    }
}

/// Combat packets a client routed to the server's DamageManager
/// (`pushRemoteHitRequest` / `pushRemoteDamageRequest` /
/// `pushRemoteDamageNotification`).
#[derive(Debug, Clone)]
pub enum ServerCombatInput {
    HitRequest(crate::network::protocol::RemoteHitRequest),
    DamageRequest(crate::network::protocol::RemoteDamageRequest),
    DamageNotification(crate::network::protocol::RemoteDamageNotification),
}

#[cfg(test)]
mod tests {
    use super::geometry::{self as geo, v, Line2, Poly};
    use super::*;
    use crate::game::WorldGeometry;
    use serde_json::json;

    #[test]
    fn vanilla_team_rules_wrap_geometry_and_wire() {
        let enemy = EntityDamageTeam::new(TeamType::Enemy, 2);
        let friendly = EntityDamageTeam::new(TeamType::Friendly, 0);
        assert!(enemy.can_damage(friendly, false));
        assert!(!enemy.can_damage(EntityDamageTeam::new(TeamType::Enemy, 2), false));
        assert!(enemy.can_damage(EntityDamageTeam::new(TeamType::Enemy, 3), false));
        assert!(!EntityDamageTeam::new(TeamType::Ghostly, 0).can_damage(friendly, false));
        assert!(!friendly.can_damage(friendly, true));

        // A square straddling the wrap seam of a 100-wide world hits a poly at x≈0.
        let g = WorldGeometry::new(100, 100);
        let a = Poly::new(vec![v(98.0, 0.0), v(102.0, 0.0), v(102.0, 2.0), v(98.0, 2.0)]);
        let b = Poly::new(vec![v(0.5, 0.5), v(1.5, 0.5), v(1.5, 1.5), v(0.5, 1.5)]);
        assert!(geo::poly_intersects_poly(g, &a, &b));
        assert!(geo::line_intersects_poly(g, &Line2::new(v(95.0, 1.0), v(101.0, 1.0)), &b));

        let source = DamageSource::from_json(&json!({
            "poly": [[-1, -1], [1, -1], [1, 1], [-1, 1]], "damage": 10, "teamType": "enemy",
            "knockback": 5, "damageSourceKind": "bite"})).unwrap();
        let mut bytes = source::write_damage_source_list(std::slice::from_ref(&source)).unwrap();
        // count, DamageType::Damage, MVariant index 1 (PolyF), 4 vertexes.
        assert_eq!(&bytes[..4], &[1, 1, 1, 4]);
        bytes.clear();
    }
}
