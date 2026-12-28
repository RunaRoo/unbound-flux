//! Exact protocol-747 tile modification and liquid collection requests.
//!
//! These layouts mirror `TileModification` and the corresponding
//! `ModifyTileListPacket`, `TileModificationFailurePacket`, and
//! `CollectLiquidPacket` implementations in Vanilla.

use crate::{
    game::{TilePos, Vec2},
    network::protocol::{
        data_stream::{DataReader, DataWriter},
        PacketGroup, PacketType,
    },
    world::tile_protocol::TileLayer,
};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

const MAX_TILE_MODIFICATIONS: usize = 16_384;
const MAX_LIQUID_COLLECTION_TILES: usize = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TileModification {
    PlaceMaterial {
        layer: TileLayer,
        material: u16,
        hue_shift: Option<u8>,
    },
    PlaceMod {
        layer: TileLayer,
        tile_mod: u16,
        hue_shift: Option<u8>,
    },
    PlaceMaterialColor {
        layer: TileLayer,
        color: u8,
    },
    PlaceLiquid {
        liquid: u8,
        level: f32,
    },
}

impl TileModification {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        match reader.read_u8()? {
            1 => Ok(Self::PlaceMaterial {
                layer: TileLayer::from_u8(reader.read_u8()?)?,
                material: reader.read_u16()?,
                hue_shift: read_maybe_u8(reader)?,
            }),
            2 => Ok(Self::PlaceMod {
                layer: TileLayer::from_u8(reader.read_u8()?)?,
                tile_mod: reader.read_u16()?,
                hue_shift: read_maybe_u8(reader)?,
            }),
            3 => Ok(Self::PlaceMaterialColor {
                layer: TileLayer::from_u8(reader.read_u8()?)?,
                color: reader.read_u8()?,
            }),
            4 => {
                let liquid = reader.read_u8()?;
                let level = reader.read_f32()?;
                if !level.is_finite() || level < 0.0 {
                    bail!("PlaceLiquid level must be finite and non-negative");
                }
                Ok(Self::PlaceLiquid { liquid, level })
            }
            index => bail!("unknown Starbound TileModification variant index {index}"),
        }
    }

    pub fn encode_into(&self, writer: &mut DataWriter) {
        match *self {
            Self::PlaceMaterial { layer, material, hue_shift } => {
                writer.write_u8(1);
                writer.write_u8(layer as u8);
                writer.write_u16(material);
                write_maybe_u8(writer, hue_shift);
            }
            Self::PlaceMod { layer, tile_mod, hue_shift } => {
                writer.write_u8(2);
                writer.write_u8(layer as u8);
                writer.write_u16(tile_mod);
                write_maybe_u8(writer, hue_shift);
            }
            Self::PlaceMaterialColor { layer, color } => {
                writer.write_u8(3);
                writer.write_u8(layer as u8);
                writer.write_u8(color);
            }
            Self::PlaceLiquid { liquid, level } => {
                writer.write_u8(4);
                writer.write_u8(liquid);
                writer.write_f32(level);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PositionedTileModification {
    pub position: TilePos,
    pub modification: TileModification,
}

impl PositionedTileModification {
    fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        Ok(Self {
            position: Vec2::new(reader.read_i32()?, reader.read_i32()?),
            modification: TileModification::decode_from(reader)?,
        })
    }

    fn encode_into(&self, writer: &mut DataWriter) {
        writer.write_i32(self.position.x);
        writer.write_i32(self.position.y);
        self.modification.encode_into(writer);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModifyTileList {
    pub modifications: Vec<PositionedTileModification>,
    pub allow_entity_overlap: bool,
}

impl ModifyTileList {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        let count = reader.read_length()?;
        if count > MAX_TILE_MODIFICATIONS {
            bail!(
                "ModifyTileList contains {count} modifications, maximum is {MAX_TILE_MODIFICATIONS}"
            );
        }
        let mut modifications = Vec::with_capacity(count);
        for _ in 0..count {
            modifications.push(PositionedTileModification::decode_from(reader)?);
        }
        Ok(Self {
            modifications,
            allow_entity_overlap: reader.read_bool()?,
        })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let packet = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(packet)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectLiquid {
    pub positions: Vec<TilePos>,
    pub liquid_id: u8,
}

impl CollectLiquid {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        let count = reader.read_length()?;
        if count > MAX_LIQUID_COLLECTION_TILES {
            bail!(
                "CollectLiquid contains {count} positions, maximum is {MAX_LIQUID_COLLECTION_TILES}"
            );
        }
        let mut positions = Vec::with_capacity(count);
        for _ in 0..count {
            positions.push(Vec2::new(reader.read_i32()?, reader.read_i32()?));
        }
        Ok(Self {
            positions,
            liquid_id: reader.read_u8()?,
        })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let packet = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(packet)
    }
}

pub fn tile_modification_failure(
    modifications: &[PositionedTileModification],
) -> PacketGroup {
    let mut writer = DataWriter::new();
    writer.write_vlq_u64(modifications.len() as u64);
    for modification in modifications {
        modification.encode_into(&mut writer);
    }
    PacketGroup {
        packet_type: PacketType::TileModificationFailure,
        payload: writer.into_inner(),
    }
}

fn read_maybe_u8(reader: &mut DataReader<'_>) -> Result<Option<u8>> {
    Ok(reader.read_bool()?.then(|| reader.read_u8()).transpose()?)
}

fn write_maybe_u8(writer: &mut DataWriter, value: Option<u8>) {
    writer.write_bool(value.is_some());
    if let Some(value) = value {
        writer.write_u8(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modify_tile_list_round_trips_all_vanilla_variants() {
        let expected = ModifyTileList {
            modifications: vec![
                PositionedTileModification {
                    position: Vec2::new(10, -5),
                    modification: TileModification::PlaceMaterial {
                        layer: TileLayer::Foreground,
                        material: 42,
                        hue_shift: Some(7),
                    },
                },
                PositionedTileModification {
                    position: Vec2::new(11, -5),
                    modification: TileModification::PlaceMod {
                        layer: TileLayer::Background,
                        tile_mod: 9,
                        hue_shift: None,
                    },
                },
                PositionedTileModification {
                    position: Vec2::new(12, -5),
                    modification: TileModification::PlaceMaterialColor {
                        layer: TileLayer::Foreground,
                        color: 3,
                    },
                },
                PositionedTileModification {
                    position: Vec2::new(13, -5),
                    modification: TileModification::PlaceLiquid {
                        liquid: 1,
                        level: 0.75,
                    },
                },
            ],
            allow_entity_overlap: true,
        };
        let mut writer = DataWriter::new();
        writer.write_vlq_u64(expected.modifications.len() as u64);
        for modification in &expected.modifications {
            modification.encode_into(&mut writer);
        }
        writer.write_bool(expected.allow_entity_overlap);
        assert_eq!(ModifyTileList::decode(&writer.into_inner()).unwrap(), expected);
    }

    #[test]
    fn variant_tags_match_vanilla_mvariant_indices() {
        let variants = [
            (
                TileModification::PlaceMaterial {
                    layer: TileLayer::Foreground,
                    material: 1,
                    hue_shift: None,
                },
                1,
            ),
            (
                TileModification::PlaceMod {
                    layer: TileLayer::Foreground,
                    tile_mod: 1,
                    hue_shift: None,
                },
                2,
            ),
            (
                TileModification::PlaceMaterialColor {
                    layer: TileLayer::Foreground,
                    color: 1,
                },
                3,
            ),
            (
                TileModification::PlaceLiquid {
                    liquid: 1,
                    level: 1.0,
                },
                4,
            ),
        ];

        for (modification, expected_tag) in variants {
            let mut writer = DataWriter::new();
            modification.encode_into(&mut writer);
            assert_eq!(writer.into_inner()[0], expected_tag);
        }
    }

    #[test]
    fn modification_failure_is_the_vanilla_list_without_overlap_flag() {
        let modifications = vec![PositionedTileModification {
            position: Vec2::new(1, 2),
            modification: TileModification::PlaceLiquid {
                liquid: 3,
                level: 1.0,
            },
        }];
        let packet = tile_modification_failure(&modifications);
        assert_eq!(packet.packet_type, PacketType::TileModificationFailure);
        let mut reader = DataReader::new(&packet.payload);
        assert_eq!(reader.read_length().unwrap(), 1);
        assert_eq!(PositionedTileModification::decode_from(&mut reader).unwrap(), modifications[0]);
        reader.finish().unwrap();
    }
}

// Bare Vanilla TileModificationList (without packet allowEntityOverlap).
pub fn decode_tile_modification_list(bytes: &[u8]) -> Result<Vec<PositionedTileModification>> {
    let mut reader = DataReader::new(bytes);
    let count = reader.read_length()?;
    if count > MAX_TILE_MODIFICATIONS { bail!("tile modification list exceeds safety limit"); }
    let result = (0..count).map(|_| PositionedTileModification::decode_from(&mut reader)).collect::<Result<Vec<_>>>()?;
    reader.finish()?;
    Ok(result)
}
pub fn encode_tile_modification_list(values: &[PositionedTileModification]) -> Vec<u8> {
    let mut writer = DataWriter::new();
    writer.write_vlq_u64(values.len() as u64);
    for value in values { value.encode_into(&mut writer); }
    writer.into_inner()
}
