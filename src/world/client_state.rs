use crate::{
    game::{SectorPos, Vec2, WorldGeometry, WORLD_SECTOR_SIZE},
    network::protocol::data_stream::DataReader,
    world::w2::types::WorldTopology,
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const ELEMENT_COUNT: u64 = 6;
const MAX_PRESENCE_ENTITIES: usize = 4_096;
const MAX_WINDOW_EXTENT: i32 = 1_000_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientWindow {
    pub x_min: i32,
    pub y_min: i32,
    pub width: i32,
    pub height: i32,
}

impl ClientWindow {
    pub fn is_empty(self) -> bool { self.width <= 0 || self.height <= 0 }

    pub fn validate(self) -> Result<()> {
        if self.width < 0 || self.height < 0 {
            bail!("WorldClientState window dimensions cannot be negative");
        }
        if self.width > MAX_WINDOW_EXTENT || self.height > MAX_WINDOW_EXTENT {
            bail!(
                "WorldClientState window exceeds safety limit: {}x{}",
                self.width,
                self.height
            );
        }
        self.x_min.checked_add(self.width).context("WorldClientState window x overflow")?;
        self.y_min.checked_add(self.height).context("WorldClientState window y overflow")?;
        Ok(())
    }

    pub fn center(self) -> Vec2<f32> {
        Vec2::new(
            self.x_min as f32 + self.width as f32 * 0.5,
            self.y_min as f32 + self.height as f32 * 0.5,
        )
    }
}

/// Exact Rust decoder for Starbound's `WorldClientState` NetElement group.
///
/// Vanilla registers six fields in a fixed order: window x/y/width/height,
/// Player entity id, and presence entity ids. The first byte selects a full
/// store or a sparse NetElementGroup delta.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldClientState {
    pub initialized: bool,
    pub window: ClientWindow,
    pub player_entity_id: i32,
    pub presence_entities: Vec<i32>,
    pub updates: u64,
}

impl WorldClientState {
    pub fn apply_delta(&mut self, delta: &[u8]) -> Result<()> {
        if delta.is_empty() {
            return Ok(());
        }
        let mut reader = DataReader::new(delta);
        let full = reader.read_bool()?;
        if full {
            self.window.x_min = read_net_int_i32(&mut reader, "window x")?;
            self.window.y_min = read_net_int_i32(&mut reader, "window y")?;
            self.window.width = read_net_int_i32(&mut reader, "window width")?;
            self.window.height = read_net_int_i32(&mut reader, "window height")?;
            self.player_entity_id = read_net_int_i32(&mut reader, "Player entity id")?;
            self.presence_entities = read_entity_list(&mut reader)?;
            self.initialized = true;
        } else {
            if !self.initialized {
                bail!("received WorldClientState delta before initial full state");
            }
            let mut previous = 0u64;
            loop {
                let index = reader.read_vlq_u64()?;
                if index == 0 {
                    break;
                }
                if index <= previous || index > ELEMENT_COUNT {
                    bail!("invalid WorldClientState element index {index}");
                }
                previous = index;
                match index - 1 {
                    0 => self.window.x_min = read_net_int_i32(&mut reader, "window x")?,
                    1 => self.window.y_min = read_net_int_i32(&mut reader, "window y")?,
                    2 => self.window.width = read_net_int_i32(&mut reader, "window width")?,
                    3 => self.window.height = read_net_int_i32(&mut reader, "window height")?,
                    4 => self.player_entity_id = read_net_int_i32(&mut reader, "Player entity id")?,
                    5 => self.presence_entities = read_entity_list(&mut reader)?,
                    _ => unreachable!(),
                }
            }
        }
        reader.finish()?;
        self.window.validate()?;
        self.updates = self.updates.saturating_add(1);
        Ok(())
    }

    pub fn camera_center(&self, geometry: WorldGeometry, topology: WorldTopology) -> Option<Vec2<f32>> {
        if !self.initialized || self.window.is_empty() {
            return None;
        }
        let mut center = self.window.center();
        if topology == WorldTopology::Cyclic {
            center.x = geometry.xwrap_f32(center.x);
        } else {
            center.x = center.x.clamp(0.0, geometry.width().saturating_sub(1) as f32);
        }
        center.y = geometry.yclamp_f32(center.y);
        Some(center)
    }

    /// Compute the bounded sector subscription implied by the camera window.
    /// Cyclic Worlds wrap only the horizontal sector coordinate; vertical
    /// coordinates are always clamped because stock clients cannot address
    /// tiles below zero or above the World height.
    pub fn monitored_sectors(
        &self,
        geometry: WorldGeometry,
        topology: WorldTopology,
        window_monitoring_border: i32,
    ) -> Result<BTreeSet<SectorPos>> {
        let mut sectors = BTreeSet::new();
        if !self.initialized || self.window.is_empty() {
            return Ok(sectors);
        }
        if window_monitoring_border < 0 {
            bail!("WorldClientState monitoring border cannot be negative");
        }
        let sector_count = geometry.sector_count()?;
        let sectors_x = sector_count.x;
        let sectors_y = sector_count.y;
        if sectors_x <= 0 || sectors_y <= 0 {
            return Ok(sectors);
        }

        // Vanilla pads the client window in tile coordinates before asking
        // TileSectorArray::validSectorsFor() to split it across the cyclic X
        // seam. Do not approximate this as an arbitrary number of sectors.
        let x_min = self
            .window
            .x_min
            .checked_sub(window_monitoring_border)
            .context("WorldClientState padded window x underflow")?;
        let x_max_inclusive = self
            .window
            .x_min
            .checked_add(self.window.width.saturating_sub(1))
            .and_then(|value| value.checked_add(window_monitoring_border))
            .context("WorldClientState padded window x overflow")?;
        let y_min = self
            .window
            .y_min
            .checked_sub(window_monitoring_border)
            .context("WorldClientState padded window y underflow")?;
        let y_max_inclusive = self
            .window
            .y_min
            .checked_add(self.window.height.saturating_sub(1))
            .and_then(|value| value.checked_add(window_monitoring_border))
            .context("WorldClientState padded window y overflow")?;
        let columns = match topology {
            WorldTopology::Cyclic => geometry.sector_columns(x_min, x_max_inclusive),
            WorldTopology::Barriered => (x_min.div_euclid(WORLD_SECTOR_SIZE)..=x_max_inclusive.div_euclid(WORLD_SECTOR_SIZE))
                .filter(|sx| (0..sectors_x).contains(sx)).collect(),
        };
        let y0 = y_min.div_euclid(WORLD_SECTOR_SIZE);
        let y1 = y_max_inclusive.div_euclid(WORLD_SECTOR_SIZE);

        for sy in y0.max(0)..=y1.min(sectors_y - 1) {
            sectors.extend(columns.iter().map(|sx| SectorPos::new(*sx, sy)));
        }
        Ok(sectors)
    }
}

fn read_net_int_i32(reader: &mut DataReader<'_>, label: &str) -> Result<i32> {
    i32::try_from(reader.read_vlq_i64()?).with_context(|| format!("{label} does not fit i32"))
}

fn read_entity_list(reader: &mut DataReader<'_>) -> Result<Vec<i32>> {
    let length = reader.read_length()?;
    if length > MAX_PRESENCE_ENTITIES {
        bail!("WorldClientState presence entity list exceeds {MAX_PRESENCE_ENTITIES}");
    }
    let mut entities = Vec::with_capacity(length);
    for _ in 0..length {
        // `NetElementData<List<EntityId>>` uses ordinary DataStream int32,
        // unlike packets that explicitly call `viread`.
        entities.push(reader.read_i32()?);
    }
    Ok(entities)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::protocol::data_stream::DataWriter;

    #[test]
    fn decodes_full_and_sparse_world_client_state() {
        let mut full = DataWriter::new();
        full.write_bool(true);
        for value in [10i64, 20, 80, 50, -65_535] {
            full.write_vlq_i64(value);
        }
        full.write_vlq_u64(2);
        full.write_i32(-65_535);
        full.write_i32(42);

        let mut state = WorldClientState::default();
        state.apply_delta(&full.into_inner()).unwrap();
        assert_eq!(state.window, ClientWindow { x_min: 10, y_min: 20, width: 80, height: 50 });
        assert_eq!(state.player_entity_id, -65_535);
        assert_eq!(state.presence_entities, [-65_535, 42]);

        let mut delta = DataWriter::new();
        delta.write_bool(false);
        delta.write_vlq_u64(1);
        delta.write_vlq_i64(15);
        delta.write_vlq_u64(3);
        delta.write_vlq_i64(96);
        delta.write_vlq_u64(0);
        state.apply_delta(&delta.into_inner()).unwrap();
        assert_eq!(state.window.x_min, 15);
        assert_eq!(state.window.width, 96);
    }

    #[test]
    fn cyclic_sector_subscription_wraps_the_seam() {
        let state = WorldClientState {
            initialized: true,
            window: ClientWindow { x_min: 500, y_min: 64, width: 40, height: 40 },
            ..WorldClientState::default()
        };
        let sectors = state
            .monitored_sectors(WorldGeometry::new(512, 256), WorldTopology::Cyclic, 32)
            .unwrap();
        assert!(sectors.contains(&SectorPos::new(15, 2)));
        assert!(sectors.contains(&SectorPos::new(0, 2)));
    }

    #[test]
    fn monitoring_uses_asset_tile_border_and_partial_last_sector() {
        let state = WorldClientState {
            initialized: true,
            window: ClientWindow { x_min: 2984, y_min: 640, width: 48, height: 36 },
            ..WorldClientState::default()
        };
        let sectors = state
            .monitored_sectors(WorldGeometry::new(3000, 2000), WorldTopology::Cyclic, 16)
            .unwrap();
        assert!(sectors.contains(&SectorPos::new(93, 20)));
        assert!(sectors.contains(&SectorPos::new(0, 20)));
        assert!(sectors.contains(&SectorPos::new(1, 20)));
    }

    #[test]
    fn a_seam_inside_a_sector_is_split_in_tiles() {
        // The protectorate is 2000 tiles wide: 62.5 sectors.
        let columns = |x_min, width| WorldClientState {
            initialized: true,
            window: ClientWindow { x_min, y_min: 64, width, height: 1 },
            ..WorldClientState::default()
        }.monitored_sectors(WorldGeometry::new(2000, 2000), WorldTopology::Cyclic, 0).unwrap()
            .into_iter().map(|sector| sector.x).collect::<Vec<_>>();
        assert_eq!(columns(-20, 30), [0, 61, 62]);
        assert_eq!(columns(1990, 50), [0, 1, 62]);
        assert_eq!(columns(0, 2000), (0..=62).collect::<Vec<_>>());
    }
}
