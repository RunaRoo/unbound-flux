use crate::{
    entity::VanillaInteractAction,
    game::{TilePos, Vec2},
    network::protocol::{data_stream::{DataReader, DataWriter}, PacketGroup, PacketType},
    world::w2::sector::{DenseTile, LiquidState, TileDamageState},
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

const MAX_DAMAGE_TILES: usize = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum TileLayer {
    Foreground = 0,
    Background = 1,
}

impl TileLayer {
    pub fn from_u8(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Foreground),
            1 => Ok(Self::Background),
            _ => bail!("unknown Starbound TileLayer {value}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum TileDamageType {
    Protected = 0,
    Plantish = 1,
    Blockish = 2,
    Beamish = 3,
    Explosive = 4,
    Fire = 5,
    Tilling = 6,
}

impl TileDamageType {
    /// TileDamageTypeNames (Lua names).
    pub fn from_name(name: &str) -> Result<Self> {
        Ok(match name.to_ascii_lowercase().as_str() {
            "protected" => Self::Protected, "plantish" => Self::Plantish, "blockish" => Self::Blockish,
            "beamish" => Self::Beamish, "explosive" => Self::Explosive, "fire" => Self::Fire, "tilling" => Self::Tilling,
            other => anyhow::bail!("unknown tile damage type '{other}'"),
        })
    }
    pub fn from_u8(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Protected),
            1 => Ok(Self::Plantish),
            2 => Ok(Self::Blockish),
            3 => Ok(Self::Beamish),
            4 => Ok(Self::Explosive),
            5 => Ok(Self::Fire),
            6 => Ok(Self::Tilling),
            _ => bail!("unknown Starbound TileDamageType {value}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TileDamage {
    pub damage_type: TileDamageType,
    pub amount: f32,
    pub harvest_level: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DamageTileGroup {
    pub positions: Vec<TilePos>,
    pub layer: TileLayer,
    pub source_position: Vec2<f32>,
    pub damage: TileDamage,
    pub source_entity: Option<i32>,
}

impl DamageTileGroup {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        let count = reader.read_length()?;
        if count > MAX_DAMAGE_TILES {
            bail!("DamageTileGroup contains {count} positions, maximum is {MAX_DAMAGE_TILES}");
        }
        let mut positions = Vec::with_capacity(count);
        for _ in 0..count {
            positions.push(Vec2::new(reader.read_i32()?, reader.read_i32()?));
        }
        let layer = TileLayer::from_u8(reader.read_u8()?)?;
        let source_position = Vec2::new(reader.read_f32()?, reader.read_f32()?);
        if !source_position.x.is_finite() || !source_position.y.is_finite() {
            bail!("DamageTileGroup source position must be finite");
        }
        let damage_type = TileDamageType::from_u8(reader.read_u8()?)?;
        let amount = reader.read_f32()?;
        if !amount.is_finite() || amount < 0.0 {
            bail!("DamageTileGroup amount must be finite and non-negative");
        }
        let harvest_level = reader.read_u32()?;
        let source_entity = reader.read_bool()?.then(|| reader.read_i32()).transpose()?;
        Ok(Self {
            positions,
            layer,
            source_position,
            damage: TileDamage { damage_type, amount, harvest_level },
            source_entity,
        })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let value = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(value)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TileDamageResult {
    pub position: TilePos,
    pub layer: TileLayer,
    pub status: TileDamageState,
    pub tile: DenseTile,
    pub liquid: Option<LiquidState>,
    pub protected: bool,
    pub broken: bool,
}

impl TileDamageResult {
    /// Build the same update order used by Vanilla WorldServer: the final tile
    /// state is queued first, followed by the layer damage status. A destroyed
    /// tile has no retained damage entry, so the second packet resets the
    /// client-side cracking overlay to a healthy/protected state.
    pub fn packets(&self) -> Result<Vec<PacketGroup>> {
        if self.broken {
            let reset = TileDamageState {
                damage_percentage: 0.0,
                damage_effect_time_factor: 0.0,
                source_x: 0.0,
                source_y: 0.0,
                damage_type: TileDamageType::Protected as u8,
                harvested: false,
            };
            Ok(vec![
                tile_update(self.position, self.tile, self.liquid)?,
                tile_damage_update(self.position, self.layer, reset),
            ])
        } else {
            Ok(vec![tile_damage_update(self.position, self.layer, self.status)])
        }
    }
}

pub fn tile_damage_update(position: TilePos, layer: TileLayer, state: TileDamageState) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_i32(position.x);
    writer.write_i32(position.y);
    writer.write_u8(layer as u8);
    writer.write_f32(state.damage_percentage);
    writer.write_f32(state.damage_effect_time_factor);
    writer.write_bool(state.harvested);
    writer.write_f32(state.source_x);
    writer.write_f32(state.source_y);
    writer.write_u8(state.damage_type);
    PacketGroup { packet_type: PacketType::TileDamageUpdate, payload: writer.into_inner() }
}

pub fn tile_update(position: TilePos, tile: DenseTile, liquid: Option<LiquidState>) -> Result<PacketGroup> {
    let mut writer = DataWriter::new();
    writer.write_vlq_i64(i64::from(position.x));
    writer.write_vlq_i64(i64::from(position.y));
    crate::network::rust_world::write_net_tile_public(&mut writer, tile, liquid)?;
    Ok(PacketGroup { packet_type: PacketType::TileUpdate, payload: writer.into_inner() })
}

/// Exact protocol-747 `TileLiquidUpdatePacket`. Vanilla queues this packet
/// independently from full tile changes and sends the current clamped
/// `LiquidStore::netUpdate()` value when the client sector is active.
pub fn liquid_update(position: TilePos, liquid: Option<LiquidState>) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_vlq_i64(i64::from(position.x));
    writer.write_vlq_i64(i64::from(position.y));
    match liquid.filter(|state| state.liquid_id != 0 && state.level > 0.0) {
        Some(liquid) => {
            writer.write_u8(liquid.liquid_id);
            writer.write_u8((liquid.level.clamp(0.0, 1.0) * 255.0) as u8);
        }
        None => {
            writer.write_u8(0);
            writer.write_u8(0);
        }
    }
    PacketGroup { packet_type: PacketType::TileLiquidUpdate, payload: writer.into_inner() }
}

pub fn update_tile_protection(dungeon_id: u16, protected: bool) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_u16(dungeon_id);
    writer.write_bool(protected);
    PacketGroup { packet_type: PacketType::UpdateTileProtection, payload: writer.into_inner() }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindUniqueEntity {
    pub unique_id: String,
}

impl FindUniqueEntity {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        let unique_id = reader.read_string()?.trim().to_owned();
        if unique_id.len() > 1024 {
            bail!("FindUniqueEntity id exceeds 1024 bytes");
        }
        Ok(Self { unique_id })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let value = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(value)
    }
}

pub fn find_unique_entity_response(unique_id: &str, position: Option<Vec2<f32>>) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_string(unique_id);
    writer.write_bool(position.is_some());
    if let Some(position) = position {
        writer.write_f32(position.x);
        writer.write_f32(position.y);
    }
    PacketGroup { packet_type: PacketType::FindUniqueEntityResponse, payload: writer.into_inner() }
}


const MAX_SPAWN_ENTITY_STORE_BYTES: usize = 16 * 1024 * 1024;
const MAX_SPAWN_ENTITY_STATE_BYTES: usize = 16 * 1024 * 1024;

/// Client request to instantiate a ClientSlaveOnly entity on the server.
/// Vanilla sends Object placement through this packet without an entity id;
/// the World server allocates a positive server-master id after validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnEntityRequest {
    pub entity_type: crate::entity::EntityType,
    pub store_data: Vec<u8>,
    pub first_net_state: Vec<u8>,
}

impl SpawnEntityRequest {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        let entity_type = crate::entity::EntityType::from_u8(reader.read_u8()?)?;
        let store_data = reader.read_bytes_limited(MAX_SPAWN_ENTITY_STORE_BYTES)
            .context("read SpawnEntity store data")?;
        let first_net_state = reader.read_bytes_limited(MAX_SPAWN_ENTITY_STATE_BYTES)
            .context("read SpawnEntity first network state")?;
        Ok(Self { entity_type, store_data, first_net_state })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let value = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EntityInteractRequest {
    pub source_id: i32,
    pub source_position: Vec2<f32>,
    pub target_id: i32,
    pub interact_position: Vec2<f32>,
    pub request_id: [u8; 16],
}

impl EntityInteractRequest {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        let source_id = reader.read_i32()?;
        let source_position = Vec2::new(reader.read_f32()?, reader.read_f32()?);
        let target_id = reader.read_i32()?;
        let interact_position = Vec2::new(reader.read_f32()?, reader.read_f32()?);
        let request_id = reader.read_uuid()?;
        for (field, value) in [
            ("sourcePosition.x", source_position.x),
            ("sourcePosition.y", source_position.y),
            ("interactPosition.x", interact_position.x),
            ("interactPosition.y", interact_position.y),
        ] {
            if !value.is_finite() {
                bail!("EntityInteract {field} is non-finite");
            }
        }
        Ok(Self { source_id, source_position, target_id, interact_position, request_id })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let value = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum InteractActionType {
    None = 0,
    OpenContainer = 1,
    SitDown = 2,
    OpenCraftingInterface = 3,
    OpenSongbookInterface = 4,
    OpenNpcCraftingInterface = 5,
    OpenMerchantInterface = 6,
    OpenAiInterface = 7,
    OpenTeleportDialog = 8,
    ShowPopup = 9,
    ScriptPane = 10,
    Message = 11,
}

impl From<VanillaInteractAction> for InteractActionType {
    fn from(value: VanillaInteractAction) -> Self {
        match value {
            VanillaInteractAction::None => Self::None,
            VanillaInteractAction::OpenContainer => Self::OpenContainer,
            VanillaInteractAction::SitDown => Self::SitDown,
            VanillaInteractAction::OpenCraftingInterface => Self::OpenCraftingInterface,
            VanillaInteractAction::OpenSongbookInterface => Self::OpenSongbookInterface,
            VanillaInteractAction::OpenNpcCraftingInterface => Self::OpenNpcCraftingInterface,
            VanillaInteractAction::OpenMerchantInterface => Self::OpenMerchantInterface,
            VanillaInteractAction::OpenAiInterface => Self::OpenAiInterface,
            VanillaInteractAction::OpenTeleportDialog => Self::OpenTeleportDialog,
            VanillaInteractAction::ShowPopup => Self::ShowPopup,
            VanillaInteractAction::ScriptPane => Self::ScriptPane,
            VanillaInteractAction::Message => Self::Message,
        }
    }
}

pub fn entity_interact_result(
    action: InteractActionType,
    entity_id: i32,
    data: &serde_json::Value,
    request_id: [u8; 16],
    source_entity_id: i32,
) -> Result<PacketGroup> {
    let mut writer = DataWriter::new();
    // InteractActionType is written as `int`.
    writer.write_i32(action as i32);
    writer.write_i32(entity_id);
    writer.write_json(data)?;
    writer.write_uuid(&request_id);
    writer.write_i32(source_entity_id);
    Ok(PacketGroup { packet_type: PacketType::EntityInteractResult, payload: writer.into_inner() })
}

pub fn entity_message_success(request_id: [u8; 16], value: &serde_json::Value) -> Result<PacketGroup> {
    let mut writer = DataWriter::new();
    writer.write_u8(2); // Either right/success
    writer.write_json(value)?;
    writer.write_uuid(&request_id);
    Ok(PacketGroup { packet_type: PacketType::EntityMessageResponse, payload: writer.into_inner() })
}

#[derive(Debug, Clone, PartialEq)]
pub enum EntityMessageTarget {
    Entity(i32),
    Unique(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct EntityMessage {
    pub target: EntityMessageTarget,
    pub message: String,
    pub arguments: serde_json::Value,
    pub request_id: [u8; 16],
    pub from_connection: u16,
}

impl EntityMessage {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        let target = match reader.read_u8()? {
            0 => EntityMessageTarget::Entity(reader.read_i32()?),
            1 => EntityMessageTarget::Unique(reader.read_string()?),
            value => bail!("unknown EntityMessage target variant {value}"),
        };
        let message = reader.read_string()?;
        let arguments = reader.read_json_array().context("decode EntityMessage JsonArray arguments")?;
        if !arguments.is_array() {
            bail!("EntityMessage arguments must be a JSON array");
        }
        let request_id = reader.read_uuid()?;
        let from_connection = reader.read_u16()?;
        Ok(Self { target, message, arguments, request_id, from_connection })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let value = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(value)
    }

    pub fn encode(&self) -> Result<PacketGroup> {
        let mut writer = DataWriter::new();
        match &self.target {
            EntityMessageTarget::Entity(entity_id) => {
                writer.write_u8(0);
                writer.write_i32(*entity_id);
            }
            EntityMessageTarget::Unique(unique_id) => {
                writer.write_u8(1);
                writer.write_string(unique_id);
            }
        }
        writer.write_string(&self.message);
        let arguments = self.arguments.as_array().context("EntityMessage arguments must be a JSON array")?;
        writer.write_json_array(arguments)?;
        writer.write_uuid(&self.request_id);
        writer.write_u16(self.from_connection);
        Ok(PacketGroup { packet_type: PacketType::EntityMessage, payload: writer.into_inner() })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EntityMessageResponse {
    /// `Either<String, Json>`: Left is the error, Right the result.
    pub result: std::result::Result<serde_json::Value, String>,
    pub request_id: [u8; 16],
}

impl EntityMessageResponse {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        let result = match reader.read_u8()? {
            0 => Err(String::new()),
            1 => Err(reader.read_string()?),
            2 => Ok(reader.read_json()?),
            value => bail!("unknown EntityMessageResponse Either variant {value}"),
        };
        let request_id = reader.read_uuid()?;
        Ok(Self { result, request_id })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let value = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(value)
    }
}

pub fn entity_message_error(request_id: [u8; 16], error: &str) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_u8(1); // Either left/error
    writer.write_string(error);
    writer.write_uuid(&request_id);
    PacketGroup { packet_type: PacketType::EntityMessageResponse, payload: writer.into_inner() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_unique_entity_decodes_concatenated_packet_bodies() {
        let mut writer = DataWriter::new();
        writer.write_string("first");
        writer.write_string("second");
        let bytes = writer.into_inner();
        let mut reader = DataReader::new(&bytes);
        assert_eq!(FindUniqueEntity::decode_from(&mut reader).unwrap().unique_id, "first");
        assert_eq!(FindUniqueEntity::decode_from(&mut reader).unwrap().unique_id, "second");
        reader.finish().unwrap();
    }

    #[test]
    fn entity_interact_result_matches_vanilla_field_order() {
        let request_id = [0x22; 16];
        let packet = entity_interact_result(
            InteractActionType::OpenContainer,
            1234,
            &serde_json::Value::Null,
            request_id,
            -65_536,
        ).unwrap();
        let mut reader = DataReader::new(&packet.payload);
        assert_eq!(reader.read_i32().unwrap(), InteractActionType::OpenContainer as i32);
        assert_eq!(reader.read_i32().unwrap(), 1234);
        assert_eq!(reader.read_json().unwrap(), serde_json::Value::Null);
        assert_eq!(reader.read_uuid().unwrap(), request_id);
        assert_eq!(reader.read_i32().unwrap(), -65_536);
        reader.finish().unwrap();
    }

    #[test]
    fn entity_message_round_trip_preserves_variant_and_rewritten_source() {
        let message = EntityMessage {
            target: EntityMessageTarget::Entity(-65_536),
            message: "test".to_owned(),
            arguments: serde_json::json!([1, {"ok": true}]),
            request_id: [0x44; 16],
            from_connection: 7,
        };
        let packet = message.encode().unwrap();
        assert_eq!(packet.packet_type, PacketType::EntityMessage);
        assert_eq!(EntityMessage::decode(&packet.payload).unwrap(), message);
    }

    #[test]
    fn entity_message_response_matches_vanilla_either_layout() {
        let request_id = [0x33; 16];
        let success = entity_message_success(request_id, &serde_json::json!({"ok": true})).unwrap();
        let mut reader = DataReader::new(&success.payload);
        assert_eq!(reader.read_u8().unwrap(), 2);
        assert_eq!(reader.read_json().unwrap(), serde_json::json!({"ok": true}));
        assert_eq!(reader.read_uuid().unwrap(), request_id);
        reader.finish().unwrap();

        let error = entity_message_error(request_id, "denied");
        let mut reader = DataReader::new(&error.payload);
        assert_eq!(reader.read_u8().unwrap(), 1);
        assert_eq!(reader.read_string().unwrap(), "denied");
        assert_eq!(reader.read_uuid().unwrap(), request_id);
        reader.finish().unwrap();
    }

    #[test]
    fn entity_message_reads_direct_json_array() {
        let mut writer = DataWriter::new();
        writer.write_u8(0);
        writer.write_i32(-65536);
        writer.write_string("test");
        writer.write_json_array(&[]).unwrap();
        writer.write_uuid(&[0x11; 16]);
        writer.write_u16(1);
        let message = EntityMessage::decode(&writer.into_inner()).unwrap();
        assert_eq!(message.arguments, serde_json::json!([]));
    }

    #[test]
    fn damage_tile_group_decodes_reference_layout() {
        let mut writer = DataWriter::new();
        writer.write_vlq_u64(2);
        writer.write_i32(10);
        writer.write_i32(20);
        writer.write_i32(11);
        writer.write_i32(20);
        writer.write_u8(TileLayer::Foreground as u8);
        writer.write_f32(10.5);
        writer.write_f32(20.5);
        writer.write_u8(TileDamageType::Blockish as u8);
        writer.write_f32(0.25);
        writer.write_u32(2);
        writer.write_bool(true);
        writer.write_i32(-65_536);
        let decoded = DamageTileGroup::decode(&writer.into_inner()).unwrap();
        assert_eq!(decoded.positions.len(), 2);
        assert_eq!(decoded.damage.damage_type, TileDamageType::Blockish);
        assert_eq!(decoded.source_entity, Some(-65_536));
    }

    #[test]
    fn liquid_update_matches_protocol_747_layout_and_clamping() {
        let packet = liquid_update(
            Vec2::new(17, 23),
            Some(LiquidState { liquid_id: 3, source: true, level: 1.25, pressure: 8.0 }),
        );
        assert_eq!(packet.packet_type, PacketType::TileLiquidUpdate);
        let mut reader = DataReader::new(&packet.payload);
        assert_eq!(reader.read_vlq_i64().unwrap(), 17);
        assert_eq!(reader.read_vlq_i64().unwrap(), 23);
        assert_eq!(reader.read_u8().unwrap(), 3);
        assert_eq!(reader.read_u8().unwrap(), 255);
        reader.finish().unwrap();

        let empty = liquid_update(Vec2::new(-2, 5), None);
        let mut reader = DataReader::new(&empty.payload);
        assert_eq!(reader.read_vlq_i64().unwrap(), -2);
        assert_eq!(reader.read_vlq_i64().unwrap(), 5);
        assert_eq!(reader.read_u8().unwrap(), 0);
        assert_eq!(reader.read_u8().unwrap(), 0);
        reader.finish().unwrap();
    }

    #[test]
    fn broken_tile_sends_tile_state_then_resets_damage_overlay() {
        let result = TileDamageResult {
            position: Vec2::new(4, 5),
            layer: TileLayer::Foreground,
            status: TileDamageState {
                damage_percentage: 1.0,
                damage_effect_time_factor: 1.5,
                source_x: 4.5,
                source_y: 5.5,
                damage_type: TileDamageType::Blockish as u8,
                harvested: true,
            },
            tile: DenseTile::default(),
            liquid: None,
            protected: false,
            broken: true,
        };
        let packets = result.packets().unwrap();
        assert_eq!(packets.len(), 2);
        assert_eq!(packets[0].packet_type, PacketType::TileUpdate);
        assert_eq!(packets[1].packet_type, PacketType::TileDamageUpdate);

        let mut reader = DataReader::new(&packets[1].payload);
        assert_eq!(reader.read_i32().unwrap(), 4);
        assert_eq!(reader.read_i32().unwrap(), 5);
        assert_eq!(reader.read_u8().unwrap(), TileLayer::Foreground as u8);
        assert_eq!(reader.read_f32().unwrap(), 0.0);
        assert_eq!(reader.read_f32().unwrap(), 0.0);
        assert!(!reader.read_bool().unwrap());
        assert_eq!(reader.read_f32().unwrap(), 0.0);
        assert_eq!(reader.read_f32().unwrap(), 0.0);
        assert_eq!(reader.read_u8().unwrap(), TileDamageType::Protected as u8);
        reader.finish().unwrap();
    }
}
