use super::{
    damage::{RemoteDamageNotification, RemoteDamageRequest, RemoteHitRequest},
    data_stream::{DataReader, DataWriter},
    packets::{
        ByteArrayPacket,
        ChatSend as ChatSendPacket,
        ClientConnect as ClientConnectPacket,
        ProtocolRequest as ProtocolRequestPacket,
        ProtocolResponse as ProtocolResponsePacket,
        StringPacket,
    },
    PacketType,
};
use crate::{
    entity::{
        EntityCreate as EntityCreateBody, EntityDestroy as EntityDestroyBody,
        EntityUpdateSet as EntityUpdateSetBody,
    },
    root::ItemDescriptor,
};
use anyhow::{bail, Result};

/// Rust-side view of a Starbound packet body.
///
/// Bodies marked `Opaque` are still framed, size-limited and direction-checked
/// by Rust, but their gameplay schema remains owned by Vanilla. Keeping this
/// distinction explicit prevents an opaque bridge from being mistaken for a
/// completed Rust codec.
#[derive(Debug, Clone, PartialEq)]
pub enum PacketBody {
    ProtocolRequest(ProtocolRequestPacket),
    ProtocolResponse(ProtocolResponsePacket),
    ClientConnect(ClientConnectPacket),
    ChatSend(ChatSendPacket),
    String(String),
    Bytes(Vec<u8>),
    Bool(bool),
    U16Pair(u16, u16),

    /// Starbound serializes `UniverseTimeUpdate` with
    /// `DataStream::vfwrite(universeTime, 0.05)`: a signed VLQ containing
    /// `round(universeTime / 0.05)`, not an IEEE-754 f64.
    UniverseTimeTicks(i64),

    /// Vanilla uses a one-byte ignored value for packet types that would
    /// otherwise have an empty body. Preserve the byte exactly.
    PaddingByte(u8),
    WorldClientStateDelta(Vec<u8>),
    EntityCreate(EntityCreateBody),
    EntityUpdateSet(EntityUpdateSetBody),
    EntityDestroy(EntityDestroyBody),
    HitRequest(RemoteHitRequest),
    DamageRequest(RemoteDamageRequest),
    DamageNotification(RemoteDamageNotification),
    GiveItem(ItemDescriptor),
    RequestDrop(i32),

    Opaque,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecOwnership {
    RustTyped,
    VanillaOpaque,
}

impl PacketBody {
    pub fn decode(packet_type: PacketType, payload: &[u8]) -> Result<Self> {
        use PacketType::*;
        let body = match packet_type {
            ProtocolRequest => Self::ProtocolRequest(ProtocolRequestPacket::decode(payload)?),
            ProtocolResponse => Self::ProtocolResponse(ProtocolResponsePacket::decode(payload)?),
            ClientConnect => Self::ClientConnect(ClientConnectPacket::decode(payload)?),
            ChatSend => Self::ChatSend(ChatSendPacket::decode(payload)?),

            ClientDisconnectRequest | WorldStartAcknowledge => {
                let mut reader = DataReader::new(payload);
                let value = reader.read_u8()?;
                reader.finish()?;
                Self::PaddingByte(value)
            }

            ServerDisconnect | ConnectFailure => {
                Self::String(StringPacket::decode(payload)?.value)
            }
            HandshakeChallenge | HandshakeResponse => {
                Self::Bytes(ByteArrayPacket::decode(payload)?.bytes)
            }

            Pause => {
                let mut reader = DataReader::new(payload);
                let value = reader.read_bool()?;
                reader.finish()?;
                Self::Bool(value)
            }
            ServerInfo => {
                let mut reader = DataReader::new(payload);
                let players = reader.read_u16()?;
                let maximum = reader.read_u16()?;
                reader.finish()?;
                Self::U16Pair(players, maximum)
            }
            UniverseTimeUpdate => {
                let mut reader = DataReader::new(payload);
                let ticks = reader.read_vlq_i64()?;
                reader.finish()?;
                Self::UniverseTimeTicks(ticks)
            }
            WorldClientStateUpdate => {
                let mut reader = DataReader::new(payload);
                let delta = reader.read_bytes_limited(16 * 1024 * 1024)?;
                reader.finish()?;
                Self::WorldClientStateDelta(delta)
            }
            EntityCreate => Self::EntityCreate(crate::entity::EntityCreate::decode(payload)?),
            EntityUpdateSet => Self::EntityUpdateSet(crate::entity::EntityUpdateSet::decode(payload)?),
            EntityDestroy => Self::EntityDestroy(crate::entity::EntityDestroy::decode(payload)?),
            HitRequest => Self::HitRequest(RemoteHitRequest::decode(payload)?),
            DamageRequest => Self::DamageRequest(RemoteDamageRequest::decode(payload)?),
            DamageNotification => Self::DamageNotification(RemoteDamageNotification::decode(payload)?),
            GiveItem => {
                let mut reader = DataReader::new(payload);
                let descriptor = ItemDescriptor::read(&mut reader)?;
                reader.finish()?;
                Self::GiveItem(descriptor)
            }
            RequestDrop => {
                let mut reader = DataReader::new(payload);
                let entity_id = i32::try_from(reader.read_vlq_i64()?)
                    .map_err(|_| anyhow::anyhow!("RequestDrop entity id does not fit i32"))?;
                reader.finish()?;
                Self::RequestDrop(entity_id)
            }

            // Complex gameplay schemas remain explicitly opaque until their
            // dependent world/entity types have exact Rust representations.
            _ => Self::Opaque,
        };
        Ok(body)
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut writer = DataWriter::new();
        match self {
            Self::ProtocolRequest(value) => writer.write_u32(value.version),
            Self::ProtocolResponse(value) => writer.write_bool(value.allowed),
            Self::ChatSend(value) => {
                writer.write_string(&value.text);
                writer.write_u8(value.mode);
            }
            Self::String(value) => writer.write_string(value),
            Self::Bytes(value) => writer.write_bytes(value),
            Self::Bool(value) => writer.write_bool(*value),
            Self::U16Pair(first, second) => {
                writer.write_u16(*first);
                writer.write_u16(*second);
            }
            Self::UniverseTimeTicks(ticks) => writer.write_vlq_i64(*ticks),
            Self::PaddingByte(value) => writer.write_u8(*value),
            Self::WorldClientStateDelta(value) => writer.write_bytes(value),
            Self::EntityCreate(value) => return Ok(value.encode().payload),
            Self::EntityUpdateSet(value) => return Ok(value.encode().payload),
            Self::EntityDestroy(value) => return Ok(value.encode().payload),
            Self::HitRequest(value) => return Ok(value.encode()?.payload),
            Self::DamageRequest(value) => return Ok(value.encode()?.payload),
            Self::DamageNotification(value) => return Ok(value.encode()?.payload),
            Self::GiveItem(value) => value.write(&mut writer)?,
            Self::RequestDrop(entity_id) => writer.write_vlq_i64(i64::from(*entity_id)),
            Self::ClientConnect(_) => bail!(
                "ClientConnect re-encoding is unavailable until ship chunks are represented losslessly in Rust"
            ),
            Self::Opaque => bail!("opaque Vanilla packet body cannot be encoded by Rust"),
        }
        Ok(writer.into_inner())
    }

    pub fn universe_time(&self) -> Option<f64> {
        match self {
            Self::UniverseTimeTicks(ticks) => Some(*ticks as f64 * 0.05),
            _ => None,
        }
    }
}

pub const fn ownership(packet_type: PacketType) -> CodecOwnership {
    use PacketType::*;
    match packet_type {
        ProtocolRequest
        | ProtocolResponse
        | ServerDisconnect
        | ConnectFailure
        | HandshakeChallenge
        | UniverseTimeUpdate
        | Pause
        | ServerInfo
        | ClientConnect
        | ClientDisconnectRequest
        | HandshakeResponse
        | ChatSend
        | WorldStartAcknowledge
        | WorldClientStateUpdate
        | EntityCreate
        | EntityUpdateSet
        | EntityDestroy
        | HitRequest
        | DamageRequest
        | DamageNotification
        | GiveItem
        | RequestDrop => CodecOwnership::RustTyped,
        _ => CodecOwnership::VanillaOpaque,
    }
}

pub fn coverage() -> (usize, usize) {
    let mut typed = 0usize;
    let mut opaque = 0usize;
    let mut value = 0u8;
    while value < PacketType::COUNT {
        let packet_type = PacketType::from_u8(value).expect("packet type range is complete");
        match ownership(packet_type) {
            CodecOwnership::RustTyped => typed += 1,
            CodecOwnership::VanillaOpaque => opaque += 1,
        }
        value += 1;
    }
    (typed, opaque)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_accounts_for_every_packet() {
        let (typed, opaque) = coverage();
        assert_eq!(typed + opaque, PacketType::COUNT as usize);
    }

    #[test]
    fn universe_time_uses_scaled_signed_vlq() {
        let positive = PacketBody::decode(PacketType::UniverseTimeUpdate, &[0x02]).unwrap();
        assert_eq!(positive, PacketBody::UniverseTimeTicks(1));
        assert_eq!(positive.universe_time(), Some(0.05));
        assert_eq!(positive.encode().unwrap(), vec![0x02]);

        let negative = PacketBody::decode(PacketType::UniverseTimeUpdate, &[0x01]).unwrap();
        assert_eq!(negative, PacketBody::UniverseTimeTicks(-1));
        assert_eq!(negative.universe_time(), Some(-0.05));
        assert_eq!(negative.encode().unwrap(), vec![0x01]);
    }

    #[test]
    fn entity_packet_bodies_are_rust_typed_and_round_trip() {
        let create = EntityCreateBody {
            entity_type: crate::entity::EntityType::Player,
            store_data: vec![1],
            first_net_state: vec![2, 3],
            entity_id: -65_536,
        };
        let packet = create.encode();
        let body = PacketBody::decode(PacketType::EntityCreate, &packet.payload).unwrap();
        assert_eq!(body, PacketBody::EntityCreate(create));
        assert_eq!(body.encode().unwrap(), packet.payload);
    }

    #[test]
    fn item_packets_are_typed_and_round_trip() {
        let descriptor = ItemDescriptor::new("money", 42, serde_json::json!({"level": 3})).unwrap();
        let body = PacketBody::GiveItem(descriptor.clone());
        let payload = body.encode().unwrap();
        assert_eq!(PacketBody::decode(PacketType::GiveItem, &payload).unwrap(), body);

        let drop = PacketBody::RequestDrop(-65_536);
        let payload = drop.encode().unwrap();
        assert_eq!(PacketBody::decode(PacketType::RequestDrop, &payload).unwrap(), drop);
    }

    #[test]
    fn vanilla_nonempty_placeholder_packets_require_one_byte() {
        assert_eq!(
            PacketBody::decode(PacketType::ClientDisconnectRequest, &[0]).unwrap(),
            PacketBody::PaddingByte(0)
        );
        assert_eq!(
            PacketBody::decode(PacketType::WorldStartAcknowledge, &[1]).unwrap(),
            PacketBody::PaddingByte(1)
        );
        assert!(PacketBody::decode(PacketType::ClientDisconnectRequest, &[]).is_err());
        assert!(PacketBody::decode(PacketType::WorldStartAcknowledge, &[]).is_err());
        assert!(PacketBody::decode(PacketType::WorldStartAcknowledge, &[0, 0]).is_err());
    }
}
