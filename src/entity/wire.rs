use super::actor_wire::{write_fixed, POSITION_QUANTUM, VELOCITY_QUANTUM};
use super::{EntityCreate, EntityType, ServerEntity, ServerEntityClass};
use crate::{
    assets::star_json::StarJsonExt,
    game::Vec2,
    network::protocol::data_stream::DataWriter,
    root::RustRoot,
    worldgen::random::RandomSource,
};
use anyhow::{bail, Context, Result};
use serde_json::{Map as JsonMap, Value as JsonValue};

const MONSTER_MOVEMENT_GROUP_INDEX: u64 = 15;
const NPC_MOVEMENT_GROUP_INDEX: u64 = 22;
const MOVEMENT_X_POSITION_INDEX: u64 = 2;
const MOVEMENT_Y_POSITION_INDEX: u64 = 3;
const MOVEMENT_X_VELOCITY_INDEX: u64 = 4;
const MOVEMENT_Y_VELOCITY_INDEX: u64 = 5;
const ACTOR_FACING_DIRECTION_INDEX: u64 = 19;

#[derive(Debug, Clone)]
pub struct ServerWireEntity {
    pub create: EntityCreate,
    /// A self-contained current movement snapshot sent immediately after
    /// EntityCreate and retained for late-joining clients.
    pub current_delta: Vec<u8>,
}

#[derive(Debug, Clone)]
struct HumanoidWireIdentity {
    name: String,
    species: String,
    gender: u8,
    hair_group: String,
    hair_type: String,
    hair_directives: String,
    body_directives: String,
    emote_directives: String,
    facial_hair_group: String,
    facial_hair_type: String,
    facial_hair_directives: String,
    facial_mask_group: String,
    facial_mask_type: String,
    facial_mask_directives: String,
    personality_idle: String,
    personality_arm_idle: String,
    personality_head_offset: Vec2<f32>,
    personality_arm_offset: Vec2<f32>,
    color: [u8; 4],
    image_path: Option<String>,
}

impl HumanoidWireIdentity {
    fn encode(&self, writer: &mut DataWriter) {
        writer.write_string(&self.name);
        writer.write_string(&self.species);
        writer.write_u8(self.gender);
        writer.write_string(&self.hair_group);
        writer.write_string(&self.hair_type);
        writer.write_string(&self.hair_directives);
        writer.write_string(&self.body_directives);
        writer.write_string(&self.emote_directives);
        writer.write_string(&self.facial_hair_group);
        writer.write_string(&self.facial_hair_type);
        writer.write_string(&self.facial_hair_directives);
        writer.write_string(&self.facial_mask_group);
        writer.write_string(&self.facial_mask_type);
        writer.write_string(&self.facial_mask_directives);
        writer.write_string(&self.personality_idle);
        writer.write_string(&self.personality_arm_idle);
        writer.write_f32(self.personality_head_offset.x);
        writer.write_f32(self.personality_head_offset.y);
        writer.write_f32(self.personality_arm_offset.x);
        writer.write_f32(self.personality_arm_offset.y);
        for component in self.color {
            writer.write_u8(component);
        }
        writer.write_bool(self.image_path.is_some());
        if let Some(path) = &self.image_path {
            writer.write_string(path);
        }
    }
}

pub fn build_server_wire_entity(entity: &ServerEntity, root: &RustRoot) -> Result<ServerWireEntity> {
    match entity.class {
        ServerEntityClass::Monster | ServerEntityClass::Critter => {
            let state=super::creature::state(entity)?.full();
            Ok(ServerWireEntity {
                create: EntityCreate { entity_type: EntityType::Monster,
                    store_data: monster_store(entity)?, first_net_state: state.clone(),
                    entity_id: entity.handle.id.0 },
                current_delta: state,
            })
        }
        ServerEntityClass::Npc => {
            let _ = root;
            let state = super::creature::state(entity)?.full();
            Ok(ServerWireEntity {
                create: EntityCreate { entity_type: EntityType::Npc,
                    store_data: super::npc::net_store(entity)?, first_net_state: state.clone(),
                    entity_id: entity.handle.id.0 },
                current_delta: state,
            })
        }
        ServerEntityClass::Stagehand => {
            let state = super::stagehand::state(entity).full();
            Ok(ServerWireEntity {
                create: EntityCreate { entity_type: EntityType::Stagehand,
                    store_data: super::stagehand::net_store(entity)?, first_net_state: state.clone(),
                    entity_id: entity.handle.id.0 },
                current_delta: state,
            })
        }
        ServerEntityClass::Vehicle => {
            let vehicle = entity.vehicle.as_ref().context("vehicle wire state was not prepared")?;
            let state = vehicle.net_state()?.full();
            Ok(ServerWireEntity {
                create: EntityCreate { entity_type: EntityType::Vehicle,
                    store_data: vehicle.net_store()?, first_net_state: state.clone(),
                    entity_id: entity.handle.id.0 },
                current_delta: state,
            })
        }
        other => bail!(
            "server entity class {other:?} does not yet have an admitted protocol-747 wire body"
        ),
    }
}

pub fn actor_movement_delta(
    entity_type: EntityType,
    position: Vec2<f32>,
    velocity: Vec2<f32>,
    facing: i8,
) -> Result<Vec<u8>> {
    if !position.x.is_finite()
        || !position.y.is_finite()
        || !velocity.x.is_finite()
        || !velocity.y.is_finite()
    {
        bail!("cannot encode non-finite actor movement state");
    }
    if !matches!(facing, -1 | 1) {
        bail!("actor facing must be -1 or 1");
    }
    let movement_group = match entity_type {
        EntityType::Monster => MONSTER_MOVEMENT_GROUP_INDEX,
        EntityType::Npc => NPC_MOVEMENT_GROUP_INDEX,
        _ => bail!("{} does not use ActorMovementController wire state", entity_type.name()),
    };

    let mut writer = DataWriter::new();
    // NetElementTop delta, not a full store.
    writer.write_bool(false);
    write_group_index(&mut writer, movement_group);
    write_group_index(&mut writer, MOVEMENT_X_POSITION_INDEX);
    write_fixed(&mut writer, position.x, POSITION_QUANTUM)?;
    write_group_index(&mut writer, MOVEMENT_Y_POSITION_INDEX);
    write_fixed(&mut writer, position.y, POSITION_QUANTUM)?;
    write_group_index(&mut writer, MOVEMENT_X_VELOCITY_INDEX);
    write_fixed(&mut writer, velocity.x, VELOCITY_QUANTUM)?;
    write_group_index(&mut writer, MOVEMENT_Y_VELOCITY_INDEX);
    write_fixed(&mut writer, velocity.y, VELOCITY_QUANTUM)?;
    write_group_index(&mut writer, ACTOR_FACING_DIRECTION_INDEX);
    // Direction::Left = 0, Direction::Right = 1.
    writer.write_u8(u8::from(facing > 0));
    writer.write_vlq_u64(0); // MovementController group terminator.
    writer.write_vlq_u64(0); // Monster/Npc top-level group terminator.
    Ok(writer.into_inner())
}

fn monster_store(entity: &ServerEntity) -> Result<Vec<u8>> {
    let mut writer = DataWriter::new();
    writer.write_string(&entity.archetype);
    writer.write_u64(entity.seed);
    writer.write_json(entity.parameters.as_ref())?;
    Ok(writer.into_inner())
}

fn npc_store(entity: &ServerEntity, root: &RustRoot) -> Result<Vec<u8>> {
    let archetype = root
        .entities()
        .npc(&entity.archetype)
        .with_context(|| format!("unknown NPC archetype '{}'", entity.archetype))?;
    let parameters = entity.parameters.as_ref();
    let species = npc_species(parameters, root)?;
    let level = parameters
        .get("level")
        .map(|value| value.star_f32())
        .transpose()
        .context("NPC parameters.level must be numeric")?
        .unwrap_or(1.0)
        .max(0.0);
    let identity = build_npc_identity(root, &species, archetype.configuration.as_ref(), parameters, entity.seed)?;
    let initial_script_delta = merged_field(parameters, archetype.configuration.as_ref(), "initialScriptDelta")
        .map(|value| value.star_u32())
        .transpose()
        .context("NPC initialScriptDelta must be an unsigned integer")?
        .unwrap_or(5);
    let persistent = parameters
        .get("persistent")
        .and_then(JsonValue::as_bool)
        .unwrap_or(archetype.persistent);
    let keep_alive = parameters
        .get("keepAlive")
        .and_then(JsonValue::as_bool)
        .unwrap_or(archetype.keep_alive);
    let damage_team = u8::try_from(archetype.damage_team)
        .context("NPC damageTeam exceeds protocol u8")?;
    let damage_team_type = team_type_code(&archetype.damage_team_type)?;

    let mut writer = DataWriter::new();
    writer.write_string(&species);
    writer.write_string(&entity.archetype);
    writer.write_f32(level);
    writer.write_u64(entity.seed);
    writer.write_json(parameters)?;
    writer.write_u32(initial_script_delta);
    identity.encode(&mut writer);
    // NpcVariant.items: empty StringMap<ItemDescriptor>. Equipment becomes a
    // separate asset-backed inventory milestone rather than fabricated items.
    writer.write_vlq_u64(0);
    writer.write_bool(persistent);
    writer.write_bool(keep_alive);
    writer.write_u8(damage_team);
    writer.write_u8(damage_team_type);
    Ok(writer.into_inner())
}

fn npc_species(parameters: &JsonValue, root: &RustRoot) -> Result<String> {
    let candidate = parameters
        .get("species")
        .and_then(JsonValue::as_str)
        .or_else(|| parameters.get("identity")?.get("species")?.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)
        .or_else(|| root.first_species());
    let species = candidate.context("NPC has no species and the resolved assets contain no species")?;
    root.validate_player_species(&species)?;
    Ok(species)
}

fn build_npc_identity(
    root: &RustRoot,
    species: &str,
    npc_config: &JsonValue,
    parameters: &JsonValue,
    seed: u64,
) -> Result<HumanoidWireIdentity> {
    let species_config = root.species_definition(species)?;
    let mut random = RandomSource::new(seed);
    let gender = u8::from(random_bool(&mut random));
    let genders = species_config
        .get("genders")
        .and_then(JsonValue::as_array)
        .context("species.genders must be an array")?;
    let gender_config = genders
        .get(usize::from(gender).min(genders.len().saturating_sub(1)))
        .and_then(JsonValue::as_object)
        .context("species has no usable gender definition")?;

    let mut body_directives = choose_color_directive(species_config.get("bodyColor"), random.u32() as usize)?;
    let alt_index = random.u32() as usize;
    let head_index = random.u32() as usize;
    let hair_index = random.u32() as usize;
    let mut alt_directives = String::new();
    if species_config.get("altOptionAsUndyColor").and_then(JsonValue::as_bool).unwrap_or(false) {
        alt_directives = choose_color_directive(species_config.get("undyColor"), alt_index)?;
    }
    let hair_options = string_array_or_empty(gender_config.get("hair"))?;
    let hair_type = wrapped_string(&hair_options, hair_index).unwrap_or_default();
    let hair_group = gender_config
        .get("hairGroup")
        .and_then(JsonValue::as_str)
        .unwrap_or("hair")
        .to_owned();
    let head_as_hair = species_config.get("headOptionAsHairColor").and_then(JsonValue::as_bool).unwrap_or(false);
    let alt_as_hair = species_config.get("altOptionAsHairColor").and_then(JsonValue::as_bool).unwrap_or(false);
    let mut hair_directives = body_directives.clone();
    if head_as_hair && alt_as_hair {
        hair_directives = choose_color_directive(species_config.get("hairColor"), head_index)?;
        hair_directives.push_str(&choose_color_directive(species_config.get("undyColor"), alt_index)?);
    } else if head_as_hair {
        hair_directives = choose_color_directive(species_config.get("hairColor"), head_index)?;
    }
    if species_config.get("hairColorAsBodySubColor").and_then(JsonValue::as_bool).unwrap_or(false) {
        body_directives.push_str(&hair_directives);
    }

    let mut facial_hair_group = String::new();
    let mut facial_hair_type = String::new();
    let mut facial_hair_directives = String::new();
    if species_config.get("headOptionAsFacialhair").and_then(JsonValue::as_bool).unwrap_or(false) {
        facial_hair_group = gender_config.get("facialHairGroup").and_then(JsonValue::as_str).unwrap_or("").to_owned();
        let options = string_array_or_empty(gender_config.get("facialHair"))?;
        facial_hair_type = wrapped_string(&options, head_index).unwrap_or_default();
        facial_hair_directives = hair_directives.clone();
    }

    let mut facial_mask_group = String::new();
    let mut facial_mask_type = String::new();
    let mut facial_mask_directives = String::new();
    if species_config.get("altOptionAsFacialMask").and_then(JsonValue::as_bool).unwrap_or(false) {
        facial_mask_group = gender_config.get("facialMaskGroup").and_then(JsonValue::as_str).unwrap_or("").to_owned();
        let options = string_array_or_empty(gender_config.get("facialMask"))?;
        facial_mask_type = wrapped_string(&options, alt_index).unwrap_or_default();
    }
    if species_config.get("bodyColorAsFacialMaskSubColor").and_then(JsonValue::as_bool).unwrap_or(false) {
        facial_mask_directives.push_str(&body_directives);
    }
    if species_config.get("altColorAsFacialMaskSubColor").and_then(JsonValue::as_bool).unwrap_or(false) {
        facial_mask_directives.push_str(&alt_directives);
    }

    let humanoid_config_path = npc_config
        .get("humanoidConfig")
        .and_then(JsonValue::as_str)
        .or_else(|| species_config.get("humanoidConfig").and_then(JsonValue::as_str))
        .unwrap_or("/humanoid.config");
    let humanoid_config = root.assets().read_json(humanoid_config_path)
        .with_context(|| format!("read NPC humanoid config '{humanoid_config_path}'"))?;
    let personalities = humanoid_config
        .get("personalities")
        .and_then(JsonValue::as_array)
        .context("NPC humanoid config personalities must be an array")?;
    let personality = personalities
        .get(if personalities.is_empty() { 0 } else { random.u64_range(0, personalities.len() as u64 - 1) as usize })
        .and_then(JsonValue::as_array)
        .context("NPC humanoid config contains no usable personality")?;
    let (personality_idle, personality_arm_idle, personality_head_offset, personality_arm_offset) = parse_personality(personality)?;

    let merged_identity = merge_identity_overrides(npc_config.get("identity"), parameters.get("identity"));
    let configured_name = parameters
        .get("npcname")
        .or_else(|| npc_config.get("npcname"))
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .or_else(|| merged_identity.get("name").and_then(JsonValue::as_str).map(str::to_owned));
    let name = configured_name.unwrap_or_else(|| format!("{} {:08x}", entity_display_name(npc_config), seed as u32));

    let mut identity = HumanoidWireIdentity {
        name,
        species: species.to_owned(),
        gender,
        hair_group,
        hair_type,
        hair_directives,
        body_directives: format!("{body_directives}{alt_directives}"),
        emote_directives: format!("{body_directives}{alt_directives}"),
        facial_hair_group,
        facial_hair_type,
        facial_hair_directives,
        facial_mask_group,
        facial_mask_type,
        facial_mask_directives,
        personality_idle,
        personality_arm_idle,
        personality_head_offset,
        personality_arm_offset,
        color: [255, 255, 255, 255],
        image_path: None,
    };
    apply_identity_overrides(&mut identity, &merged_identity)?;
    Ok(identity)
}

fn merge_identity_overrides(base: Option<&JsonValue>, overlay: Option<&JsonValue>) -> JsonValue {
    let mut object = JsonMap::new();
    if let Some(values) = base.and_then(JsonValue::as_object) {
        object.extend(values.clone());
    }
    if let Some(values) = overlay.and_then(JsonValue::as_object) {
        object.extend(values.clone());
    }
    JsonValue::Object(object)
}

fn apply_identity_overrides(identity: &mut HumanoidWireIdentity, overrides: &JsonValue) -> Result<()> {
    let Some(values) = overrides.as_object() else { return Ok(()); };
    macro_rules! string_field {
        ($key:literal, $field:ident) => {
            if let Some(value) = values.get($key).and_then(JsonValue::as_str) {
                identity.$field = value.to_owned();
            }
        };
    }
    string_field!("name", name);
    string_field!("species", species);
    string_field!("hairGroup", hair_group);
    string_field!("hairType", hair_type);
    string_field!("hairDirectives", hair_directives);
    string_field!("bodyDirectives", body_directives);
    string_field!("emoteDirectives", emote_directives);
    string_field!("facialHairGroup", facial_hair_group);
    string_field!("facialHairType", facial_hair_type);
    string_field!("facialHairDirectives", facial_hair_directives);
    string_field!("facialMaskGroup", facial_mask_group);
    string_field!("facialMaskType", facial_mask_type);
    string_field!("facialMaskDirectives", facial_mask_directives);
    string_field!("personalityIdle", personality_idle);
    string_field!("personalityArmIdle", personality_arm_idle);
    if let Some(gender) = values.get("gender").and_then(JsonValue::as_str) {
        identity.gender = match gender.to_ascii_lowercase().as_str() {
            "male" => 0,
            "female" => 1,
            other => bail!("unknown NPC identity gender '{other}'"),
        };
    }
    if let Some(value) = values.get("personalityHeadOffset") {
        identity.personality_head_offset = json_vec2(value, "identity.personalityHeadOffset")?;
    }
    if let Some(value) = values.get("personalityArmOffset") {
        identity.personality_arm_offset = json_vec2(value, "identity.personalityArmOffset")?;
    }
    if let Some(value) = values.get("imagePath") {
        identity.image_path = value.as_str().map(str::to_owned);
    }
    Ok(())
}

pub(super) fn parse_personality(values: &[JsonValue]) -> Result<(String, String, Vec2<f32>, Vec2<f32>)> {
    if values.len() < 4 {
        bail!("humanoid personality must contain idle, armIdle, headOffset, and armOffset");
    }
    Ok((
        values[0].as_str().context("personality idle must be a string")?.to_owned(),
        values[1].as_str().context("personality armIdle must be a string")?.to_owned(),
        json_vec2(&values[2], "personality headOffset")?,
        json_vec2(&values[3], "personality armOffset")?,
    ))
}

fn json_vec2(value: &JsonValue, field: &str) -> Result<Vec2<f32>> {
    let values = value.as_array().with_context(|| format!("{field} must be an array"))?;
    if values.len() != 2 {
        bail!("{field} must contain exactly two numbers");
    }
    Ok(Vec2::new(
        values[0].star_f32().with_context(|| format!("{field}[0]"))?,
        values[1].star_f32().with_context(|| format!("{field}[1]"))?,
    ))
}

fn random_bool(random: &mut RandomSource) -> bool {
    random.u32().count_ones() % 2 == 1
}

pub(super) fn choose_color_directive(value: Option<&JsonValue>, index: usize) -> Result<String> {
    let Some(values) = value.and_then(JsonValue::as_array) else { return Ok(String::new()); };
    if values.is_empty() {
        return Ok(String::new());
    }
    let selected = &values[index % values.len()];
    if let Some(text) = selected.as_str() {
        return Ok(text.to_owned());
    }
    let object = selected.as_object().context("species color directive must be a string or object")?;
    let mut result = String::from("?replace");
    for (from, to) in object {
        let to = to.as_str().context("species palette replacement target must be a string")?;
        result.push(';');
        // Vanilla parses the colors and prints them again.
        result.push_str(&from.to_ascii_lowercase());
        result.push('=');
        result.push_str(&to.to_ascii_lowercase());
    }
    Ok(result)
}

pub(super) fn string_array_or_empty(value: Option<&JsonValue>) -> Result<Vec<String>> {
    let Some(values) = value else { return Ok(Vec::new()); };
    values
        .as_array()
        .context("species option must be an array")?
        .iter()
        .map(|value| value.as_str().context("species option entry must be a string").map(str::to_owned))
        .collect()
}

pub(super) fn wrapped_string(values: &[String], index: usize) -> Option<String> {
    (!values.is_empty()).then(|| values[index % values.len()].clone())
}

fn entity_display_name(config: &JsonValue) -> String {
    config
        .get("shortdescription")
        .or_else(|| config.get("shortDescription"))
        .or_else(|| config.get("type"))
        .and_then(JsonValue::as_str)
        .unwrap_or("NPC")
        .to_owned()
}

fn merged_field<'a>(parameters: &'a JsonValue, config: &'a JsonValue, key: &str) -> Option<&'a JsonValue> {
    parameters.get(key).or_else(|| config.get(key))
}

pub(super) fn team_type_code(name: &str) -> Result<u8> {
    match name.trim().to_ascii_lowercase().as_str() {
        "null" => Ok(0),
        "friendly" => Ok(1),
        "enemy" => Ok(2),
        "pvp" => Ok(3),
        "passive" => Ok(4),
        "ghostly" => Ok(5),
        "environment" => Ok(6),
        "indiscriminate" => Ok(7),
        "assistant" => Ok(8),
        other => bail!("unknown Vanilla damage team type '{other}'"),
    }
}

fn write_group_index(writer: &mut DataWriter, zero_based: u64) {
    writer.write_vlq_u64(zero_based + 1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::protocol::data_stream::DataReader;

    #[test]
    fn monster_movement_delta_uses_vanilla_group_indexes() {
        let bytes = actor_movement_delta(
            EntityType::Monster,
            Vec2::new(12.5, 20.0),
            Vec2::new(1.0, -2.0),
            -1,
        )
        .unwrap();
        let mut reader = DataReader::new(&bytes);
        assert!(!reader.read_bool().unwrap());
        assert_eq!(reader.read_vlq_u64().unwrap(), MONSTER_MOVEMENT_GROUP_INDEX + 1);
        assert_eq!(reader.read_vlq_u64().unwrap(), MOVEMENT_X_POSITION_INDEX + 1);
        assert_eq!(reader.read_vlq_i64().unwrap(), 1000);
        assert_eq!(reader.read_vlq_u64().unwrap(), MOVEMENT_Y_POSITION_INDEX + 1);
        assert_eq!(reader.read_vlq_i64().unwrap(), 1600);
        assert_eq!(reader.read_vlq_u64().unwrap(), MOVEMENT_X_VELOCITY_INDEX + 1);
        assert_eq!(reader.read_vlq_i64().unwrap(), 160);
        assert_eq!(reader.read_vlq_u64().unwrap(), MOVEMENT_Y_VELOCITY_INDEX + 1);
        assert_eq!(reader.read_vlq_i64().unwrap(), -320);
        assert_eq!(reader.read_vlq_u64().unwrap(), ACTOR_FACING_DIRECTION_INDEX + 1);
        assert_eq!(reader.read_u8().unwrap(), 0);
        assert_eq!(reader.read_vlq_u64().unwrap(), 0);
        assert_eq!(reader.read_vlq_u64().unwrap(), 0);
        reader.finish().unwrap();
    }
}
