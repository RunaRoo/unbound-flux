use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const WORLD_SECTOR_SIZE: i32 = 32;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Vec2<T> {
    pub x: T,
    pub y: T,
}

impl<T> Vec2<T> {
    pub const fn new(x: T, y: T) -> Self { Self { x, y } }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Vec3<T> {
    pub x: T,
    pub y: T,
    pub z: T,
}

impl<T> Vec3<T> {
    pub const fn new(x: T, y: T, z: T) -> Self { Self { x, y, z } }
}

pub type TilePos = Vec2<i32>;
pub type SectorPos = Vec2<i32>;

/// Starbound-compatible local world geometry.
///
/// Local worlds remain bounded even when the experimental `128bit` feature is
/// enabled.  That feature expands celestial/universe coordinates, not every
/// tile and entity coordinate in a loaded world.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldGeometry {
    width: u32,
    height: u32,
}

impl WorldGeometry {
    pub const fn new(width: u32, height: u32) -> Self { Self { width, height } }
    pub const fn width(self) -> u32 { self.width }
    pub const fn height(self) -> u32 { self.height }
    pub const fn is_null(self) -> bool { self.width == 0 && self.height == 0 }

    pub fn validate(self) -> Result<()> {
        if self.width > i32::MAX as u32 {
            bail!("world width {} exceeds Starbound i32 geometry range", self.width);
        }
        if self.height > i32::MAX as u32 {
            bail!("world height {} exceeds Starbound i32 geometry range", self.height);
        }
        Ok(())
    }

    pub fn xwrap_i32(self, x: i32) -> i32 {
        if self.width == 0 {
            x
        } else {
            pmod_i32(x, self.width as i32)
        }
    }

    pub fn xwrap_f32(self, x: f32) -> f32 {
        if self.width == 0 {
            x
        } else {
            positive_fmod(x, self.width as f32)
        }
    }

    pub fn yclamp_f32(self, y: f32) -> f32 {
        if self.height == 0 {
            return 0.0;
        }
        let upper = next_down_f32(self.height as f32);
        y.max(0.0).min(upper)
    }

    pub fn limit_f32(self, position: Vec2<f32>) -> Vec2<f32> {
        Vec2::new(self.xwrap_f32(position.x), self.yclamp_f32(position.y))
    }

    pub fn index_x(self, x: i32) -> u32 { self.xwrap_i32(x) as u32 }

    pub fn index(self, tile: TilePos) -> Vec2<u32> {
        Vec2::new(self.index_x(tile.x), tile.y as u32)
    }

    pub fn crosses_wrap(self, x_min: f32, x_max: f32) -> bool {
        self.xwrap_f32(x_max) < self.xwrap_f32(x_min)
    }

    /// Positive/right-only distance from `x2` to `x1`.
    pub fn pdiff_i32(self, x1: i32, x2: i32) -> i32 {
        if self.width == 0 {
            x1.wrapping_sub(x2)
        } else {
            pmod_i32(x1.wrapping_sub(x2), self.width as i32)
        }
    }

    /// Shortest wrapped difference `x1 - x2`.
    pub fn diff_i32(self, x1: i32, x2: i32) -> i32 {
        if self.width == 0 {
            x1.wrapping_sub(x2)
        } else {
            wrap_diff_i32(x1, x2, self.width as i32)
        }
    }

    /// TileSectorArray::validSectorsFor along x: the sector columns that
    /// the tiles `x_min..=x_max` fall into. The range is split at the seam
    /// in tiles: the last column is narrower when the width is not a
    /// multiple of the sector size.
    pub fn sector_columns(self, x_min: i32, x_max: i32) -> BTreeSet<i32> {
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        if width <= 0 || x_max < x_min { return BTreeSet::new(); }
        let mut columns = BTreeSet::new();
        if i64::from(x_max) - i64::from(x_min) + 1 >= i64::from(width) {
            columns.extend(0..=(width - 1) / WORLD_SECTOR_SIZE);
            return columns;
        }
        let (first, last) = (x_min.rem_euclid(width), x_max.rem_euclid(width));
        if first <= last {
            columns.extend(first / WORLD_SECTOR_SIZE..=last / WORLD_SECTOR_SIZE);
        } else {
            columns.extend(first / WORLD_SECTOR_SIZE..=(width - 1) / WORLD_SECTOR_SIZE);
            columns.extend(0..=last / WORLD_SECTOR_SIZE);
        }
        columns
    }

    pub fn diff_f32(self, x1: f32, x2: f32) -> f32 {
        if self.width == 0 {
            x1 - x2
        } else {
            wrap_diff_f32(x1, x2, self.width as f32)
        }
    }

    pub fn nearest_to_i32(self, source: i32, target: i32) -> i32 {
        if self.width == 0 {
            return target;
        }
        let direct = i64::from(target) - i64::from(source);
        if direct.abs() < i64::from(self.width / 2) {
            target
        } else {
            self.diff_i32(target, source).wrapping_add(source)
        }
    }

    pub fn nearest_to_f32(self, source: f32, target: f32) -> f32 {
        if self.width == 0 || (target - source).abs() < self.width as f32 / 2.0 {
            target
        } else {
            self.diff_f32(target, source) + source
        }
    }

    pub fn sector_count(self) -> Result<Vec2<i32>> {
        self.validate()?;
        let size = WORLD_SECTOR_SIZE as u32;
        Ok(Vec2::new(
            i32::try_from(self.width.div_ceil(size))?,
            i32::try_from(self.height.div_ceil(size))?,
        ))
    }

    /// Return the exact client-visible rectangle for a canonical sector.
    ///
    /// Vanilla's final sector on each axis may be smaller than 32 tiles. This
    /// matters critically on cyclic Worlds: serialising the unused tail of the
    /// final X sector would wrap those out-of-range columns onto x=0 and
    /// overwrite real terrain with default tiles on the stock client.
    pub fn sector_region(self, sector: SectorPos) -> Result<(TilePos, Vec2<u32>)> {
        let counts = self.sector_count()?;
        if sector.x < 0 || sector.x >= counts.x || sector.y < 0 || sector.y >= counts.y {
            bail!(
                "sector ({}, {}) is outside World sector geometry {}x{}",
                sector.x,
                sector.y,
                counts.x,
                counts.y
            );
        }
        let origin = TilePos::new(
            sector.x.checked_mul(WORLD_SECTOR_SIZE).context("sector x origin overflow")?,
            sector.y.checked_mul(WORLD_SECTOR_SIZE).context("sector y origin overflow")?,
        );
        let remaining_x = self.width - u32::try_from(origin.x)?;
        let remaining_y = self.height - u32::try_from(origin.y)?;
        Ok((
            origin,
            Vec2::new(
                remaining_x.min(WORLD_SECTOR_SIZE as u32),
                remaining_y.min(WORLD_SECTOR_SIZE as u32),
            ),
        ))
    }

    pub fn tile_to_sector(tile: TilePos) -> SectorPos {
        Vec2::new(tile.x.div_euclid(WORLD_SECTOR_SIZE), tile.y.div_euclid(WORLD_SECTOR_SIZE))
    }

    pub fn tile_offset_in_sector(tile: TilePos) -> Vec2<u8> {
        Vec2::new(
            tile.x.rem_euclid(WORLD_SECTOR_SIZE) as u8,
            tile.y.rem_euclid(WORLD_SECTOR_SIZE) as u8,
        )
    }
}

fn pmod_i32(value: i32, modulus: i32) -> i32 {
    let remainder = value % modulus;
    if remainder < 0 { remainder + modulus } else { remainder }
}

fn positive_fmod(value: f32, modulus: f32) -> f32 {
    if modulus == 0.0 { value } else { value - modulus * (value / modulus).floor() }
}

fn wrap_diff_i32(a: i32, b: i32, size: i32) -> i32 {
    let a = pmod_i32(a, size);
    let b = pmod_i32(b, size);
    let mut difference = a - b;
    if difference > size / 2 {
        difference -= size;
    } else if difference < -size / 2 {
        difference += size;
    }
    difference
}

fn wrap_diff_f32(a: f32, b: f32, size: f32) -> f32 {
    let a = positive_fmod(a, size);
    let b = positive_fmod(b, size);
    let mut difference = a - b;
    if difference > size / 2.0 {
        difference -= size;
    } else if difference < -size / 2.0 {
        difference += size;
    }
    difference
}

fn next_down_f32(value: f32) -> f32 {
    if value.is_nan() || value == f32::NEG_INFINITY {
        return value;
    }
    if value == 0.0 {
        return -f32::from_bits(1);
    }
    let bits = value.to_bits();
    if value > 0.0 {
        f32::from_bits(bits - 1)
    } else {
        f32::from_bits(bits + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_like_starbound() {
        let geometry = WorldGeometry::new(100, 50);
        assert_eq!(geometry.xwrap_i32(-1), 99);
        assert_eq!(geometry.xwrap_i32(101), 1);
        assert_eq!(geometry.diff_i32(10, 109), 1);
        assert_eq!(geometry.diff_i32(10, 111), -1);
        assert_eq!(geometry.pdiff_i32(10, 111), 99);
    }

    #[test]
    fn sector_math_handles_negative_tiles() {
        assert_eq!(WorldGeometry::tile_to_sector(Vec2::new(-1, -33)), Vec2::new(-1, -2));
        assert_eq!(WorldGeometry::tile_offset_in_sector(Vec2::new(-1, -33)), Vec2::new(31, 31));
    }

    #[test]
    fn final_sector_region_is_clipped_to_world_geometry() {
        let geometry = WorldGeometry::new(3000, 2000);
        assert_eq!(geometry.sector_count().unwrap(), Vec2::new(94, 63));
        assert_eq!(
            geometry.sector_region(Vec2::new(93, 62)).unwrap(),
            (Vec2::new(2976, 1984), Vec2::new(24, 16))
        );
        assert!(geometry.sector_region(Vec2::new(94, 62)).is_err());
    }
}
