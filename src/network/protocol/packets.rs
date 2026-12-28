use super::data_stream::DataReader;
use anyhow::{bail, Context, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolRequest {
    pub version: u32,
}

impl ProtocolRequest {
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let packet = Self { version: reader.read_u32()? };
        reader.finish()?;
        Ok(packet)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolResponse {
    pub allowed: bool,
}

impl ProtocolResponse {
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let packet = Self { allowed: reader.read_bool()? };
        reader.finish()?;
        Ok(packet)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ShipUpgrades {
    pub ship_level: u32,
    pub max_fuel: u32,
    pub crew_size: u32,
    pub fuel_efficiency: f32,
    pub ship_speed: f32,
    pub capabilities: Vec<String>,
}

impl ShipUpgrades {
    /// `operator<<(DataStream&, ShipUpgrades const&)`.
    pub fn write(&self, writer: &mut super::data_stream::DataWriter) {
        writer.write_u32(self.ship_level);
        writer.write_u32(self.max_fuel);
        writer.write_u32(self.crew_size);
        writer.write_f32(self.fuel_efficiency);
        writer.write_f32(self.ship_speed);
        // StringSet: VLQ count, then each string (sorted, like a std::set).
        let mut sorted = self.capabilities.clone();
        sorted.sort();
        sorted.dedup();
        writer.write_vlq_u64(sorted.len() as u64);
        for capability in &sorted { writer.write_string(capability); }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShipChunk {
    pub key: Vec<u8>,
    pub value: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClientConnect {
    pub assets_digest: Vec<u8>,
    pub allow_assets_mismatch: bool,
    pub player_uuid: [u8; 16],
    pub player_name: String,
    pub player_species: String,
    pub ship_chunks: Vec<ShipChunk>,
    pub ship_chunk_count: usize,
    pub ship_chunk_bytes: usize,
    pub ship_upgrades: ShipUpgrades,
    pub intro_complete: bool,
    pub account: String,
}

impl ClientConnect {
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let assets_digest = reader.read_bytes().context("read assets digest")?;
        let allow_assets_mismatch = reader.read_bool()?;
        let player_uuid = reader.read_uuid()?;
        let player_name = reader.read_string().context("read player name")?;
        let player_species = reader.read_string().context("read player species")?;

        let ship_chunk_count = reader.read_length().context("read ship chunk count")?;
        if ship_chunk_count > 65_536 {
            bail!("unreasonable ship chunk count {ship_chunk_count}");
        }
        let mut ship_chunks = Vec::with_capacity(ship_chunk_count);
        let mut ship_chunk_bytes = 0usize;
        for _ in 0..ship_chunk_count {
            let key = reader.read_bytes_limited(1024 * 1024).context("read ship chunk key")?;
            let value = if reader.read_bool()? {
                Some(reader.read_bytes_limited(64 * 1024 * 1024).context("read ship chunk value")?)
            } else {
                None
            };
            ship_chunk_bytes = ship_chunk_bytes
                .checked_add(key.len())
                .and_then(|total| total.checked_add(value.as_ref().map_or(0, Vec::len)))
                .context("ship chunk byte count overflow")?;
            if ship_chunk_bytes > 256 * 1024 * 1024 {
                bail!("ClientConnect ship chunk payload exceeds 256 MiB safety limit");
            }
            ship_chunks.push(ShipChunk { key, value });
        }

        let ship_level = reader.read_u32()?;
        let max_fuel = reader.read_u32()?;
        let crew_size = reader.read_u32()?;
        let fuel_efficiency = reader.read_f32()?;
        let ship_speed = reader.read_f32()?;
        if !fuel_efficiency.is_finite() || !ship_speed.is_finite() {
            bail!("non-finite ship upgrade value");
        }
        let capability_count = reader.read_length()?;
        if capability_count > 65_536 {
            bail!("unreasonable ship capability count {capability_count}");
        }
        let mut capabilities = Vec::with_capacity(capability_count);
        for _ in 0..capability_count {
            capabilities.push(reader.read_string().context("read ship capability")?);
        }

        let intro_complete = reader.read_bool()?;
        let account = reader.read_string().context("read account")?;
        reader.finish()?;

        Ok(Self {
            assets_digest,
            allow_assets_mismatch,
            player_uuid,
            player_name,
            player_species,
            ship_chunks,
            ship_chunk_count,
            ship_chunk_bytes,
            ship_upgrades: ShipUpgrades {
                ship_level,
                max_fuel,
                crew_size,
                fuel_efficiency,
                ship_speed,
                capabilities,
            },
            intro_complete,
            account,
        })
    }

    pub fn uuid_hex(&self) -> String {
        let mut output = String::with_capacity(32);
        for byte in self.player_uuid {
            use std::fmt::Write;
            let _ = write!(output, "{byte:02x}");
        }
        output
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ByteArrayPacket {
    pub bytes: Vec<u8>,
}

impl ByteArrayPacket {
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let packet = Self { bytes: reader.read_bytes()? };
        reader.finish()?;
        Ok(packet)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringPacket {
    pub value: String,
}

impl StringPacket {
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let packet = Self { value: reader.read_string()? };
        reader.finish()?;
        Ok(packet)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSend {
    pub text: String,
    pub mode: u8,
}

impl ChatSend {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        Ok(Self { text: reader.read_string()?, mode: reader.read_u8()? })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let packet = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(packet)
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::protocol::data_stream::DataWriter;

    #[test]
    fn client_connect_preserves_ship_chunks_losslessly() {
        let mut writer = DataWriter::new();
        writer.write_bytes(&[0xaa, 0xbb, 0xcc]);
        writer.write_bool(true);
        writer.write_uuid(&[0x11; 16]);
        writer.write_string("Flux Tester");
        writer.write_string("human");

        writer.write_vlq_u64(2);
        writer.write_bytes(&[1, 2, 3]);
        writer.write_bool(true);
        writer.write_bytes(&[4, 5, 6, 7]);
        writer.write_bytes(&[8, 9]);
        writer.write_bool(false);

        writer.write_u32(3);
        writer.write_u32(1000);
        writer.write_u32(8);
        writer.write_f32(0.75);
        writer.write_f32(1.25);
        writer.write_vlq_u64(2);
        writer.write_string("teleport");
        writer.write_string("planetTravel");
        writer.write_bool(true);
        writer.write_string("");

        let packet = ClientConnect::decode(&writer.into_inner()).unwrap();
        assert_eq!(packet.ship_chunk_count, 2);
        assert_eq!(packet.ship_chunk_bytes, 9);
        assert_eq!(packet.ship_chunks[0].key, [1, 2, 3]);
        assert_eq!(packet.ship_chunks[0].value.as_deref(), Some(&[4, 5, 6, 7][..]));
        assert_eq!(packet.ship_chunks[1].key, [8, 9]);
        assert!(packet.ship_chunks[1].value.is_none());
        assert_eq!(packet.ship_upgrades.ship_level, 3);
        assert_eq!(packet.ship_upgrades.capabilities, vec!["teleport".to_owned(), "planetTravel".to_owned()]);
    }
}

#[cfg(test)]
mod ship_upgrade_wire_tests {
    use super::*;
    use crate::network::protocol::data_stream::{DataReader, DataWriter};

    #[test]
    fn ship_upgrades_write_matches_client_connect_layout() {
        let upgrades = ShipUpgrades { ship_level: 2, max_fuel: 1000, crew_size: 4, fuel_efficiency: 0.5, ship_speed: 15.0,
            capabilities: vec!["teleport".into(), "planetTravel".into()] };
        let mut writer = DataWriter::new();
        upgrades.write(&mut writer);
        let bytes = writer.into_inner();
        let mut reader = DataReader::new(&bytes);
        assert_eq!(reader.read_u32().unwrap(), 2);
        assert_eq!(reader.read_u32().unwrap(), 1000);
        assert_eq!(reader.read_u32().unwrap(), 4);
        assert_eq!(reader.read_f32().unwrap(), 0.5);
        assert_eq!(reader.read_f32().unwrap(), 15.0);
        assert_eq!(reader.read_length().unwrap(), 2);
        assert_eq!(reader.read_string().unwrap(), "planetTravel", "StringSet order");
        assert_eq!(reader.read_string().unwrap(), "teleport");
        assert!(reader.is_empty());
    }
}
