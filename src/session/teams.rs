//! Vanilla `TeamManager`: party teams behind the client-context
//! JsonRpc handlers `team.*` (TeamClient polls them every few frames, and
//! crashes on a failed `fetchTeamStatus`, so all handlers must exist).

use serde_json::{json, Map, Value as JsonValue};
use std::collections::BTreeMap;

/// `maxTeamSize` of the Vanilla default configuration (StarRootLoader).
pub const MAX_TEAM_SIZE: usize = 4;

#[derive(Debug, Clone, Default)]
struct Member {
    name: String,
    entity: i64,
    health: f64,
    energy: f64,
    position: [f64; 2],
    world: String,
    warp_mode: String,
    portrait: JsonValue,
}

#[derive(Debug, Clone, Default)]
struct Team {
    leader: String,
    pvp_team: u16,
    /// Insertion order, like Vanilla's OrderedHashMap of members.
    members: Vec<(String, Member)>,
}

impl Team {
    fn has(&self, uuid: &str) -> bool { self.members.iter().any(|(u, _)| u == uuid) }
}

#[derive(Debug, Default)]
pub struct TeamManager {
    pvp_counter: u16,
    teams: BTreeMap<String, Team>,
    /// invitee uuid -> (inviter uuid, inviter name)
    invitations: BTreeMap<String, (String, String)>,
    /// lowercase player name -> uuids
    connected: BTreeMap<String, Vec<String>>,
}

fn new_uuid() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn s(args: &JsonValue, key: &str) -> String {
    args.get(key).and_then(JsonValue::as_str).unwrap_or_default().to_ascii_lowercase()
}

impl TeamManager {
    pub fn set_connected_players(&mut self, players: BTreeMap<String, Vec<String>>) { self.connected = players; }

    pub fn team_of(&self, player: &str) -> Option<String> {
        self.teams.iter().find(|(_, t)| t.has(player)).map(|(k, _)| k.clone())
    }

    /// `getPvpTeam` (0 = solo).
    pub fn pvp_team(&self, player: &str) -> u16 {
        self.teams.values().find(|t| t.has(player)).map_or(0, |t| t.pvp_team)
    }

    pub fn player_disconnected(&mut self, player: &str) {
        self.invitations.remove(player);
        self.invitations.retain(|_, (inviter, _)| inviter != player);
        if let Some(team) = self.team_of(player) { self.remove(player, &team); }
    }

    fn exists(&self, player: &str) -> bool { self.connected.values().any(|v| v.iter().any(|u| u == player)) }

    fn create(&mut self, leader: &str) -> String {
        let id = new_uuid();
        let mut number = 0u16;
        for _ in 0..=256 {
            self.pvp_counter = self.pvp_counter.wrapping_add(1).max(1);
            let candidate = self.pvp_counter;
            if !self.teams.values().any(|t| t.pvp_team == candidate) { number = candidate; break; }
        }
        self.teams.insert(id.clone(), Team { leader: leader.to_owned(), pvp_team: number, members: Vec::new() });
        self.add(leader, &id);
        if let Some(team) = self.teams.get_mut(&id) { team.leader = leader.to_owned(); }
        id
    }

    fn add(&mut self, player: &str, team_id: &str) -> bool {
        match self.teams.get(team_id) {
            Some(team) if !team.has(player) && team.members.len() < MAX_TEAM_SIZE => {}
            _ => return false,
        }
        self.invitations.remove(player);
        let others: Vec<String> = self.teams.iter().filter(|(k, t)| k.as_str() != team_id && t.has(player)).map(|(k, _)| k.clone()).collect();
        for other in others { self.remove(player, &other); }
        if let Some(team) = self.teams.get_mut(team_id) { team.members.push((player.to_owned(), Member::default())); }
        true
    }

    fn remove(&mut self, player: &str, team_id: &str) -> bool {
        let Some(team) = self.teams.get_mut(team_id) else { return false };
        if !team.has(player) { return false; }
        team.members.retain(|(u, _)| u != player);
        let left = team.members.len();
        let leader_left = team.leader == player;
        let pick = team.members.first().map(|(u, _)| u.clone());
        self.invitations.retain(|_, (inviter, _)| inviter != player);
        if left <= 1 { self.teams.remove(team_id); }
        else if leader_left { if let (Some(team), Some(new)) = (self.teams.get_mut(team_id), pick) { team.leader = new; } }
        true
    }

    /// `TeamManager::rpcHandlers`; None = not a team handler.
    pub fn handle(&mut self, handler: &str, args: &JsonValue) -> Option<JsonValue> {
        Some(match handler {
            "team.fetchTeamStatus" => {
                let player = s(args, "playerUuid");
                let mut result = Map::new();
                if let Some(id) = self.team_of(&player) {
                    let team = &self.teams[&id];
                    result.insert("teamUuid".into(), json!(id));
                    result.insert("leader".into(), json!(team.leader));
                    let members: Vec<JsonValue> = team.members.iter().map(|(uuid, m)| json!({
                        "name": m.name, "uuid": uuid, "leader": *uuid == team.leader, "entity": m.entity,
                        "health": m.health, "energy": m.energy, "x": m.position[0], "y": m.position[1],
                        "world": if m.world.is_empty() { "Nowhere".to_owned() } else { m.world.clone() },
                        "warpMode": if m.warp_mode.is_empty() { "None".to_owned() } else { m.warp_mode.clone() },
                        "portrait": if m.portrait.is_null() { json!([]) } else { m.portrait.clone() },
                    })).collect();
                    result.insert("members".into(), JsonValue::Array(members));
                }
                JsonValue::Object(result)
            }
            "team.updateStatus" => {
                let player = s(args, "playerUuid");
                let Some(id) = self.team_of(&player) else { return Some(json!("notAMemberOfTeam")) };
                let team = self.teams.get_mut(&id)?;
                let (_, m) = team.members.iter_mut().find(|(u, _)| *u == player)?;
                if let Some(v) = args.get("name").and_then(JsonValue::as_str) { m.name = v.to_owned(); }
                if let Some(v) = args.get("entity").and_then(JsonValue::as_i64) { m.entity = v; }
                let f = |k: &str| args.get(k).and_then(JsonValue::as_f64).unwrap_or(0.0);
                m.health = f("health");
                m.energy = f("energy");
                m.position = [f("x"), f("y")];
                if let Some(v) = args.get("warpMode").and_then(JsonValue::as_str) { m.warp_mode = v.to_owned(); }
                if let Some(v) = args.get("world").and_then(JsonValue::as_str) { m.world = v.to_owned(); }
                if let Some(v) = args.get("portrait") { m.portrait = v.clone(); }
                JsonValue::Null
            }
            "team.invite" => {
                let name = args.get("inviteeName").and_then(JsonValue::as_str).unwrap_or_default().to_lowercase();
                let Some(invitees) = self.connected.get(&name).cloned() else { return Some(json!("inviteeNotFound")) };
                let inviter = s(args, "inviterUuid");
                let inviter_name = args.get("inviterName").and_then(JsonValue::as_str).unwrap_or_default().to_owned();
                for invitee in invitees.into_iter().filter(|u| *u != inviter) {
                    self.invitations.insert(invitee, (inviter.clone(), inviter_name.clone()));
                }
                JsonValue::Null
            }
            "team.pollInvitation" => match self.invitations.remove(&s(args, "playerUuid")) {
                Some((uuid, name)) => json!({"inviterUuid": uuid, "inviterName": name}),
                None => JsonValue::Null,
            },
            "team.acceptInvitation" => {
                let (inviter, invitee) = (s(args, "inviterUuid"), s(args, "inviteeUuid"));
                if !self.exists(&inviter) || !self.exists(&invitee) { return Some(json!("acceptInvitationFailed")); }
                self.invitations.retain(|_, (from, _)| *from != invitee);
                let team = self.team_of(&inviter).unwrap_or_else(|| self.create(&inviter));
                if self.add(&invitee, &team) { JsonValue::Null } else { json!("acceptInvitationFailed") }
            }
            "team.removeFromTeam" => {
                if self.remove(&s(args, "playerUuid"), &s(args, "teamUuid")) { JsonValue::Null } else { json!("removeFromTeamFailed") }
            }
            "team.makeLeader" => {
                let (player, team) = (s(args, "playerUuid"), s(args, "teamUuid"));
                match self.teams.get_mut(&team) {
                    None => json!("noSuchTeam"),
                    Some(t) if !t.has(&player) => json!("notAMemberOfTeam"),
                    Some(t) => { t.leader = player; JsonValue::Null }
                }
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invite_accept_and_status() {
        let mut m = TeamManager::default();
        m.set_connected_players(BTreeMap::from([("a".into(), vec!["aa".into()]), ("b".into(), vec!["bb".into()])]));
        assert_eq!(m.handle("team.fetchTeamStatus", &json!({"playerUuid": "aa"})), Some(json!({})));
        m.handle("team.invite", &json!({"inviteeName": "B", "inviterUuid": "aa", "inviterName": "A"}));
        assert_eq!(m.handle("team.pollInvitation", &json!({"playerUuid": "bb"})).unwrap()["inviterUuid"], "aa");
        assert_eq!(m.handle("team.acceptInvitation", &json!({"inviterUuid": "aa", "inviteeUuid": "bb"})), Some(JsonValue::Null));
        let status = m.handle("team.fetchTeamStatus", &json!({"playerUuid": "bb"})).unwrap();
        assert_eq!(status["members"].as_array().unwrap().len(), 2);
        assert_eq!(status["leader"], "aa");
        assert!(m.pvp_team("aa") > 0);
    }
}
