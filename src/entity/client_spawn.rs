//! Vanilla `WorldServer` SpawnEntityPacket for the server-mastered entity
//! types a client may create (`EntityFactory::netLoadEntity` followed by
//! `readNetState(firstNetState)` and `addEntity`). Crew, pod pets, bounty
//! helpers and client-script stagehands arrive this way.
//!
//! The server keeps only what Vanilla keeps from those bytes: the net store
//! variant and the movement controller state (position). Scalar members are
//! rewritten by the new master, so they are read and dropped.

use super::client_wire::{state::StateReader, Movement};
use super::client_wire::codec::{
    animator_schema, count, fixed, float, forces, optional, skip_group, sources, string, team, Skip,
};
use crate::game::Vec2;
use crate::network::protocol::data_stream::DataReader;
use crate::root::ItemDescriptor;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// A client SpawnEntity accepted for server authority.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientSpawn {
    /// `MonsterDatabase::readMonsterVariant` (type, seed, uniqueParameters).
    /// The level is not in the store: `Monster::init` uses the World threat
    /// level.
    Monster { type_name: String, seed: u64, unique_parameters: Value, position: Vec2<f32> },
    /// `NpcDatabase::readNpcVariant`, as the NPC spawn parameter shape.
    Npc { type_name: String, seed: u64, parameters: Value, position: Vec2<f32> },
    /// `Stagehand(ByteArray)`: the serialized config.
    Stagehand { config: Value, position: Vec2<f32> },
    /// `VehicleDatabase::netLoad`: name and dynamic config.
    Vehicle { name: String, dynamic_config: Value, position: Vec2<f32> },
}

impl ClientSpawn {
    pub fn position(&self) -> Vec2<f32> {
        match self {
            Self::Monster { position, .. } | Self::Npc { position, .. } | Self::Stagehand { position, .. }
                | Self::Vehicle { position, .. } => *position,
        }
    }
}

/// `Monster::setupNetStates` order up to the movement controller.
pub fn decode_monster(
    store: &[u8],
    state: &[u8],
    animator_config: impl FnOnce(&str, u64, &Value) -> Result<Value>,
) -> Result<ClientSpawn> {
    let mut r = DataReader::new(store);
    let type_name = string(&mut r)?;
    let seed = r.read_u64()?;
    let unique_parameters = r.read_json()?;
    if !r.is_empty() { bail!("trailing bytes after Monster net store"); }
    if !unique_parameters.is_object() && !unique_parameters.is_null() {
        bail!("Monster uniqueParameters must be an object");
    }
    let unique_parameters = if unique_parameters.is_null() { json!({}) } else { unique_parameters };
    let schema = animator_schema(&animator_config(&type_name, seed, &unique_parameters)?);

    let mut r = StateReader::new(state);
    top_full(&mut r)?;
    optional(&mut r, string)?; // uniqueId
    team(&mut r)?;
    optional(&mut r, float)?; // monsterLevel
    r.read_bool()?; // damageOnTouch
    sources(&mut r)?;
    r.read_bool()?; // aggressive
    r.read_bool()?; // knockedOut
    string(&mut r)?; // deathParticleBurst
    string(&mut r)?; // deathSound
    string(&mut r)?; // activeSkillName
    optional(&mut r, string)?; // name
    r.read_bool()?; // displayNametag
    r.read_json()?; // dropPool
    forces(&mut r)?;
    skip_group(&mut r, true, &schema)?;
    let mut movement = Movement::default();
    movement.read(&mut r, true, true)?;
    Ok(ClientSpawn::Monster { type_name, seed, unique_parameters, position: finite(movement.position)? })
}

/// `NpcDatabase::readNpcVariant` and `Npc::setupNetStates` up to the
/// movement controller.
pub fn decode_npc(store: &[u8], state: &[u8]) -> Result<ClientSpawn> {
    let mut r = DataReader::new(store);
    let species = string(&mut r)?;
    let type_name = string(&mut r)?;
    let level = float(&mut r)?;
    let seed = r.read_u64()?;
    let overrides = r.read_json().context("Npc overrides")?;
    r.read_u32()?; // initialScriptDelta
    let identity = read_identity(&mut r).context("Npc identity")?;
    let items = count(&mut r, 64)?;
    for _ in 0..items {
        string(&mut r)?;
        ItemDescriptor::read(&mut r)?;
    }
    let persistent = r.read_bool()?;
    let keep_alive = r.read_bool()?;
    let damage_team = r.read_u8()?;
    let damage_team_type = r.read_u8()?;
    if !r.is_empty() { bail!("trailing bytes after Npc net store"); }
    let mut overrides = match overrides {
        Value::Null => json!({}),
        v @ Value::Object(_) => v,
        _ => bail!("Npc overrides must be an object"),
    };
    // Vanilla keeps the client's generated identity; the identity override
    // makes the server's NPC generation produce the same one.
    if let Some(o) = overrides.as_object_mut() {
        let merged = match o.remove("identity") {
            Some(Value::Object(mut base)) => {
                if let Value::Object(id) = identity { base.extend(id); }
                Value::Object(base)
            }
            _ => identity,
        };
        o.insert("identity".into(), merged);
    }

    let mut r = StateReader::new(state);
    top_full(&mut r)?;
    fixed(&mut r, 0.0625)?; // xAimPosition
    fixed(&mut r, 0.0625)?; // yAimPosition
    optional(&mut r, string)?; // uniqueId
    team(&mut r)?;
    r.read_vlq_i64()?; // humanoidState
    r.read_vlq_i64()?; // humanoidEmoteState
    optional(&mut r, string)?; // humanoidDance
    r.read_vlq_u64()?; // newChatMessageEvent
    string(&mut r)?; // chatMessage
    string(&mut r)?; // chatPortrait
    r.read_json().context("Npc chatConfig")?;
    optional(&mut r, string)?; // statusText
    r.read_bool()?; // displayNametag
    r.read_bool()?; // isInteractive
    skip_quest_arcs(&mut r).context("Npc offeredQuests")?;
    Skip::Strings.read(&mut r, true)?; // turnInQuests
    r.read_bool()?; // shifting
    r.read_bool()?; // damageOnTouch
    r.read_bool()?; // disableWornArmor
    optional(&mut r, string)?; // deathParticleBurst
    Skip::Strings.read(&mut r, true)?; // dropPools
    r.read_bool()?; // aggressive
    let mut movement = Movement::default();
    movement.read(&mut r, true, true)?;
    let _ = (persistent, keep_alive, damage_team, damage_team_type);
    Ok(ClientSpawn::Npc {
        type_name: type_name.clone(),
        seed,
        parameters: json!({"species": species, "typeName": type_name, "level": level, "seed": seed, "parameters": overrides}),
        position: finite(movement.position)?,
    })
}

/// `Stagehand(ByteArray)` and its `x`, `y` net elements.
pub fn decode_stagehand(store: &[u8], state: &[u8]) -> Result<ClientSpawn> {
    let mut r = DataReader::new(store);
    let config = r.read_json()?;
    if !r.is_empty() { bail!("trailing bytes after Stagehand net store"); }
    if !config.is_object() { bail!("Stagehand config must be an object"); }
    let mut r = StateReader::new(state);
    top_full(&mut r)?;
    let position = Vec2::new(float(&mut r)?, float(&mut r)?);
    Ok(ClientSpawn::Stagehand { config, position })
}

/// `VehicleDatabase::netLoad` and `Vehicle` m_netGroup up to the movement
/// controller (interactive, then the MovementController group).
pub fn decode_vehicle(store: &[u8], state: &[u8]) -> Result<ClientSpawn> {
    let mut r = DataReader::new(store);
    let name = string(&mut r)?;
    let dynamic_config = r.read_json()?;
    if !r.is_empty() { bail!("trailing bytes after Vehicle net store"); }
    let mut r = StateReader::new(state);
    top_full(&mut r)?;
    r.read_bool()?; // interactive
    // A plain MovementController group (16 elements), not an actor's.
    let mut movement = Movement::default();
    movement.read(&mut r, true, false)?;
    Ok(ClientSpawn::Vehicle { name, dynamic_config, position: finite(movement.position)? })
}

/// `NetElementTopGroup::writeNetState(0)`: a `true` full-store flag first.
fn top_full(r: &mut DataReader<'_>) -> Result<()> {
    if !r.read_bool()? { bail!("client SpawnEntity first net state is not a full store"); }
    Ok(())
}

fn finite(p: Vec2<f32>) -> Result<Vec2<f32>> {
    if p.x.is_finite() && p.y.is_finite() { Ok(p) } else { bail!("non-finite client spawn position") }
}

/// `HumanoidIdentity` DataStream form (Humanoid operator>>), as
/// its `toJson` shape.
fn read_identity(r: &mut DataReader<'_>) -> Result<Value> {
    let mut o = serde_json::Map::new();
    o.insert("name".into(), json!(string(r)?));
    o.insert("species".into(), json!(string(r)?));
    o.insert("gender".into(), json!(match r.read_u8()? { 0 => "male", 1 => "female", n => bail!("invalid Gender {n}") }));
    for key in ["hairGroup", "hairType", "hairDirectives", "bodyDirectives", "emoteDirectives",
        "facialHairGroup", "facialHairType", "facialHairDirectives", "facialMaskGroup", "facialMaskType",
        "facialMaskDirectives", "personalityIdle", "personalityArmIdle"] {
        o.insert(key.into(), json!(string(r)?));
    }
    for key in ["personalityHeadOffset", "personalityArmOffset"] {
        o.insert(key.into(), json!([float(r)?, float(r)?]));
    }
    let c = [r.read_u8()?, r.read_u8()?, r.read_u8()?, r.read_u8()?];
    o.insert("color".into(), json!(c));
    if let Some(path) = optional(r, string)? { o.insert("imagePath".into(), json!(path)); }
    Ok(Value::Object(o))
}

/// `List<QuestArcDescriptor>` (inverse of quest_wire::encode_offered_quests).
fn skip_quest_arcs(r: &mut DataReader<'_>) -> Result<()> {
    let arcs = count(r, 1024)?;
    for _ in 0..arcs {
        let quests = count(r, 1024)?;
        for _ in 0..quests {
            string(r)?;
            string(r)?;
            let params = count(r, 1024)?;
            for _ in 0..params {
                string(r)?;
                skip_quest_detail(r)?;
                optional(r, string)?;
                optional(r, |r| r.read_json())?;
                optional(r, string)?;
            }
            r.read_u64()?;
        }
        optional(r, string)?;
    }
    Ok(())
}

fn skip_json_object(r: &mut DataReader<'_>) -> Result<()> {
    let n = count(r, 65536)?;
    for _ in 0..n { string(r)?; r.read_json()?; }
    Ok(())
}

fn skip_quest_detail(r: &mut DataReader<'_>) -> Result<()> {
    match r.read_u8()? {
        0 => {}
        1 => { string(r)?; r.read_json()?; }
        2 => { string(r)?; }
        3 => { let n = count(r, 4096)?; for _ in 0..n { ItemDescriptor::read(r)?; } }
        4 => { optional(r, string)?; optional(r, string)?; optional(r, |r| r.read_u8())?; }
        5 => { optional(r, string)?; for _ in 0..4 { r.read_f32()?; } }
        6 => { string(r)?; skip_json_object(r)?; }
        7 => { string(r)?; string(r)?; skip_json_object(r)?; optional(r, |r| r.read_u64())?; }
        8 => { for _ in 0..5 { r.read_i32()?; } }
        9 => { r.read_json()?; }
        n => bail!("invalid QuestParam variant {n}"),
    }
    Ok(())
}
