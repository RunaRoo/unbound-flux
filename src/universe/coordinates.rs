use crate::game::math::{Vec2, Vec3};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

/// Coordinate contract selected when a generated World is created.
///
/// Vanilla32 is the exact stock-client storage/wire domain. Extended128 is an
/// Unbound-family format and must never be sent through Vanilla packet codecs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum WorldCoordinateModel {
    Vanilla32,
    Extended128,
}

impl Default for WorldCoordinateModel {
    fn default() -> Self { Self::Vanilla32 }
}

impl WorldCoordinateModel {
    pub const fn is_vanilla_compatible(self) -> bool {
        matches!(self, Self::Vanilla32)
    }

    pub const fn coordinate_bits(self) -> u32 {
        match self {
            Self::Vanilla32 => 32,
            Self::Extended128 => 128,
        }
    }
}

/// Stable storage representation for Universe-system coordinates.
/// Decimal strings are used in JSON so browser tooling never loses precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UniversePosition128 {
    pub location: Vec3<i128>,
}

impl UniversePosition128 {
    pub const fn new(x: i128, y: i128, z: i128) -> Self {
        Self { location: Vec3::new(x, y, z) }
    }

    pub fn try_vanilla(self) -> Result<Vec3<i32>> {
        Ok(Vec3::new(
            i32::try_from(self.location.x).map_err(|_| anyhow::anyhow!("Universe x is outside Vanilla32"))?,
            i32::try_from(self.location.y).map_err(|_| anyhow::anyhow!("Universe y is outside Vanilla32"))?,
            i32::try_from(self.location.z).map_err(|_| anyhow::anyhow!("Universe z is outside Vanilla32"))?,
        ))
    }
}

/// Hierarchical position for an effectively enormous planet.
///
/// i128 is used only for cold macro-region addressing. Collision, entities and
/// tile simulation stay in the compact i32 local domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalWorldPosition {
    pub region: Vec2<i128>,
    pub local: Vec2<i32>,
}

impl GlobalWorldPosition {
    pub const fn new(region: Vec2<i128>, local: Vec2<i32>) -> Self {
        Self { region, local }
    }

    pub fn canonicalize(self, region_size: i32) -> Result<Self> {
        if region_size <= 0 {
            bail!("region size must be positive");
        }
        let size = i128::from(region_size);
        let x = i128::from(self.local.x);
        let y = i128::from(self.local.y);
        let region_delta_x = x.div_euclid(size);
        let region_delta_y = y.div_euclid(size);
        let local_x = x.rem_euclid(size);
        let local_y = y.rem_euclid(size);
        Ok(Self {
            region: Vec2::new(
                self.region.x.checked_add(region_delta_x).ok_or_else(|| anyhow::anyhow!("World region x overflow"))?,
                self.region.y.checked_add(region_delta_y).ok_or_else(|| anyhow::anyhow!("World region y overflow"))?,
            ),
            local: Vec2::new(
                i32::try_from(local_x).expect("remainder fits i32"),
                i32::try_from(local_y).expect("remainder fits i32"),
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_position_canonicalizes_without_putting_i128_in_hot_path() {
        let position = GlobalWorldPosition::new(Vec2::new(10, -5), Vec2::new(-1, 4097));
        let canonical = position.canonicalize(4096).unwrap();
        assert_eq!(canonical.region, Vec2::new(9, -4));
        assert_eq!(canonical.local, Vec2::new(4095, 1));
    }
}
