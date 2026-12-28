//! Port of `CollisionBlock` and `CollisionGenerator`.
//!
//! Tile collision is data-driven: every tile stores the `collisionKind` of
//! its foreground material (or meta material / object material space) as a
//! byte with Vanilla's enum order. The generator turns that cell grid into
//! the smoothed polygons (slopes, ramps, platform diagonals) that
//! MovementController collides against.

use super::poly::{PolyF, RectF, RectI, V2};
use anyhow::{Result, bail};

/// Vanilla `CollisionKind` (ordering matters: `maxCollision` is `max`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u8)]
pub enum CollisionKind {
    /// Unloaded / ungenerated tiles; collides like Block but does not tile.
    Null = 0,
    #[default]
    None = 1,
    Platform = 2,
    Dynamic = 3,
    Slippery = 4,
    Block = 5,
}

impl CollisionKind {
    pub fn from_byte(value: u8) -> Result<Self> {
        Ok(match value {
            0 => Self::Null,
            1 => Self::None,
            2 => Self::Platform,
            3 => Self::Dynamic,
            4 => Self::Slippery,
            5 => Self::Block,
            other => bail!("invalid tile collision kind byte {other}"),
        })
    }

    /// `CollisionKindNames`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Null => "Null",
            Self::None => "None",
            Self::Platform => "Platform",
            Self::Dynamic => "Dynamic",
            Self::Slippery => "Slippery",
            Self::Block => "Block",
        }
    }

    /// `CollisionKindNames.getLeft` (case-insensitive like Vanilla EnumMap
    /// lookups used by Lua `CollisionSet` conversion).
    pub fn parse(name: &str) -> Result<Self> {
        Ok(match name.to_ascii_lowercase().as_str() {
            "null" => Self::Null,
            "none" => Self::None,
            "platform" => Self::Platform,
            "dynamic" => Self::Dynamic,
            "slippery" => Self::Slippery,
            "block" => Self::Block,
            other => bail!("unknown collision kind '{other}'"),
        })
    }
}

/// Vanilla `CollisionSet` (bit `kind + 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CollisionSet(u8);

impl CollisionSet {
    pub const fn empty() -> Self { Self(0) }
    pub const fn of(kinds: &[CollisionKind]) -> Self {
        let mut bits = 0u8;
        let mut i = 0;
        while i < kinds.len() {
            bits |= 1 << (kinds[i] as u8 + 1);
            i += 1;
        }
        Self(bits)
    }
    pub fn insert(&mut self, kind: CollisionKind) { self.0 |= 1 << (kind as u8 + 1); }
    pub fn remove(&mut self, kind: CollisionKind) { self.0 &= !(1 << (kind as u8 + 1)); }
    pub fn contains(self, kind: CollisionKind) -> bool { self.0 & (1 << (kind as u8 + 1)) != 0 }
}

/// `DefaultCollisionSet`: Null, Slippery, Dynamic, Block.
pub const DEFAULT_COLLISION_SET: CollisionSet = CollisionSet::of(&[
    CollisionKind::Null, CollisionKind::Slippery, CollisionKind::Dynamic, CollisionKind::Block,
]);
/// `BlockCollisionSet`: Block, Slippery.
pub const BLOCK_COLLISION_SET: CollisionSet = CollisionSet::of(&[CollisionKind::Block, CollisionKind::Slippery]);

/// `isSolidColliding`.
pub fn is_solid_colliding(kind: CollisionKind) -> bool { DEFAULT_COLLISION_SET.contains(kind) }

/// Vanilla `CollisionBlock`.
#[derive(Debug, Clone, PartialEq)]
pub struct CollisionBlock {
    pub kind: CollisionKind,
    pub space: [i32; 2],
    pub poly: PolyF,
    pub poly_bounds: RectF,
}

impl CollisionBlock {
    /// `CollisionBlock::nullBlock`.
    pub fn null_block(space: [i32; 2]) -> Self {
        let (x, y) = (space[0] as f32, space[1] as f32);
        Self {
            kind: CollisionKind::Null,
            space,
            poly: PolyF::new(vec![[x, y], [x + 1.0, y], [x + 1.0, y + 1.0], [x, y + 1.0]]),
            poly_bounds: RectF::with_size([x, y], [1.0, 1.0]),
        }
    }
}

/// `CollisionGenerator::BlockInfluenceRadius`.
pub const BLOCK_INFLUENCE_RADIUS: i32 = 2;

/// Vanilla `CollisionGenerator`. The collision buffer is owned by the value,
/// so a World can keep one generator and reuse its allocation.
#[derive(Debug, Default)]
pub struct CollisionGenerator {
    corner: [i32; 2],
    width: i32,
    buffer: Vec<CollisionKind>,
}

// Marching-squares tables, `getBlocksMarchingSquares` verbatim.
const MSV: [V2; 9] = [
    [0.5, 0.5], [0.5, 1.0], [0.5, 1.5], [1.0, 1.5], [1.5, 1.5],
    [1.5, 1.0], [1.5, 0.5], [1.0, 0.5], [1.0, 1.0],
];
const MSP: [[u8; 6]; 22] = [
    [9, 9, 9, 9, 9, 9],
    [1, 2, 3, 9, 9, 9],
    [3, 4, 5, 9, 9, 9],
    [1, 2, 4, 5, 9, 9],
    [7, 5, 6, 9, 9, 9],
    [1, 2, 3, 5, 6, 7],
    [7, 3, 4, 6, 9, 9],
    [1, 2, 4, 6, 7, 9],
    [0, 1, 7, 9, 9, 9],
    [0, 2, 3, 7, 9, 9],
    [0, 1, 3, 4, 5, 7],
    [0, 2, 4, 5, 7, 9],
    [0, 1, 5, 6, 9, 9],
    [0, 2, 3, 5, 6, 9],
    [0, 1, 3, 4, 6, 9],
    [0, 2, 4, 6, 9, 9],
    [5, 6, 7, 8, 9, 9],
    [0, 1, 8, 7, 9, 9],
    [0, 2, 3, 8, 9, 9],
    [0, 8, 5, 6, 9, 9],
    [0, 1, 8, 6, 9, 9],
    [6, 8, 3, 4, 9, 9],
];

impl CollisionGenerator {
    /// `CollisionGenerator::getBlocks`. `accessor(x, y)` returns the tile
    /// collision kind; it is called up to `BLOCK_INFLUENCE_RADIUS` outside
    /// `region` (x is unwrapped; the accessor wraps).
    pub fn get_blocks<F>(&mut self, region: RectI, mut accessor: F, out: &mut Vec<CollisionBlock>) -> Result<()>
    where
        F: FnMut(i32, i32) -> Result<CollisionKind>,
    {
        if region.is_empty() { return Ok(()); }
        self.populate(region, &mut accessor)?;
        self.marching_squares(out, region, CollisionKind::Dynamic);
        self.platforms(out, region, CollisionKind::Platform);
        Ok(())
    }

    /// `populateCollisionBuffer`.
    fn populate<F>(&mut self, region: RectI, accessor: &mut F) -> Result<()>
    where
        F: FnMut(i32, i32) -> Result<CollisionKind>,
    {
        let xmin = region.min[0] - BLOCK_INFLUENCE_RADIUS;
        let ymin = region.min[1] - BLOCK_INFLUENCE_RADIUS;
        let xmax = region.max[0] + BLOCK_INFLUENCE_RADIUS;
        let ymax = region.max[1] + BLOCK_INFLUENCE_RADIUS;
        self.corner = [xmin, ymin];
        self.width = xmax - xmin;
        let height = ymax - ymin;
        self.buffer.clear();
        self.buffer.reserve((self.width * height) as usize);
        for y in ymin..ymax {
            for x in xmin..xmax {
                self.buffer.push(accessor(x, y)?);
            }
        }
        Ok(())
    }

    /// Collision kind of a tile inside the last populated buffer (region
    /// plus `BLOCK_INFLUENCE_RADIUS`).
    pub fn buffered_kind(&self, x: i32, y: i32) -> CollisionKind { self.kind(x, y) }

    #[inline]
    fn kind(&self, x: i32, y: i32) -> CollisionKind {
        let lx = x - self.corner[0];
        let ly = y - self.corner[1];
        self.buffer[(ly * self.width + lx) as usize]
    }

    /// `getBlocksPlatforms`.
    fn platforms(&self, list: &mut Vec<CollisionBlock>, region: RectI, kind: CollisionKind) {
        for x in region.min[0]..region.max[0] {
            for y in region.min[1]..region.max[1] {
                if self.kind(x, y) != kind { continue; }
                let (fx, fy) = (x as f32, y as f32);
                let mut add_block = |a: V2, b: V2| {
                    let poly = PolyF::new(vec![a, b]);
                    let poly_bounds = poly.bound_box();
                    list.push(CollisionBlock { kind, space: [x, y], poly, poly_bounds });
                };
                let k = |dx: i32, dy: i32| self.kind(x + dx, y + dy) == kind;
                let right = k(1, 0);
                let left = k(-1, 0);
                let down_right = k(1, -1) && !k(1, 0);
                let down_left = k(-1, -1) && !k(-1, 0);
                let up_right = k(1, 1) && !left && !right;
                let up_left = k(-1, 1) && !left && !right;
                let above = k(0, 1);
                let below = k(0, -1);

                if down_right && down_left && up_right && up_left {
                    add_block([fx, fy], [fx + 1.0, fy + 1.0]);
                    add_block([fx + 1.0, fy], [fx, fy + 1.0]);
                } else if above && below {
                    add_block([fx, fy + 1.0], [fx + 1.0, fy + 1.0]);
                } else if up_left && down_left && !up_right && !down_right {
                    add_block([fx + 1.0, fy], [fx, fy + 1.0]);
                // Vanilla quirk kept: `!upLeft && !upRight` (not !downLeft).
                } else if up_right && down_right && !up_left && !up_right {
                    add_block([fx, fy], [fx + 1.0, fy + 1.0]);
                } else if up_right && down_left {
                    add_block([fx, fy], [fx + 1.0, fy + 1.0]);
                    if above && k(1, 1) {
                        add_block([fx + 1.0, fy + 1.0], [fx + 2.0, fy + 2.0]);
                    }
                } else if up_left && down_right {
                    add_block([fx + 1.0, fy], [fx, fy + 1.0]);
                    if above && k(-1, 1) {
                        add_block([fx, fy + 1.0], [fx - 1.0, fy + 2.0]);
                    }
                } else if above && !down_right && !down_left {
                    add_block([fx, fy + 1.0], [fx + 1.0, fy + 1.0]);
                } else if up_left && !up_right {
                    add_block([fx + 1.0, fy], [fx, fy + 1.0]);
                } else if up_right && !up_left {
                    add_block([fx, fy], [fx + 1.0, fy + 1.0]);
                } else if down_right && (left || !below) {
                    add_block([fx + 1.0, fy], [fx, fy + 1.0]);
                } else if down_left && (right || !below) {
                    add_block([fx, fy], [fx + 1.0, fy + 1.0]);
                } else {
                    add_block([fx, fy + 1.0], [fx + 1.0, fy + 1.0]);
                }
            }
        }
    }

    /// `getBlocksMarchingSquares`.
    fn marching_squares(&self, list: &mut Vec<CollisionBlock>, region: RectI, kind: CollisionKind) {
        let add_block = |list: &mut Vec<CollisionBlock>, x: i32, y: i32, svi: usize| {
            let base = [x as f32, y as f32];
            let mut vertexes = Vec::with_capacity(6);
            for &i in &MSP[svi] {
                if i == 9 { break; }
                let m = MSV[i as usize];
                vertexes.push([base[0] + m[0], base[1] + m[1]]);
            }
            let poly = PolyF::new(vertexes);
            let poly_bounds = poly.bound_box();
            let block_kind = self.kind(x, y).max(self.kind(x + 1, y)).max(self.kind(x, y + 1)).max(self.kind(x + 1, y + 1));
            list.push(CollisionBlock { kind: block_kind, space: [x, y], poly, poly_bounds });
        };

        for x in region.min[0]..region.max[0] {
            for y in region.min[1]..region.max[1] {
                let ge = |dx: i32, dy: i32| self.kind(x + dx, y + dy) >= kind;
                let mut mask = 0u8;
                if ge(0, 1) { mask |= 1; }
                if ge(1, 1) { mask |= 2; }
                if ge(1, 0) { mask |= 4; }
                if ge(0, 0) { mask |= 8; }

                match mask {
                    4 if ge(2, 0) && !ge(2, 1) && !ge(0, -1) => {
                        add_block(&mut *list, x, y, 16);
                        continue;
                    }
                    8 if ge(-1, 0) && !ge(-1, 1) && !ge(1, -1) => {
                        add_block(&mut *list, x, y, 17);
                        continue;
                    }
                    13 if ge(0, 2) && !ge(1, 2) && ge(2, 0) => {
                        add_block(&mut *list, x, y, 18);
                        add_block(&mut *list, x, y, 19);
                        continue;
                    }
                    14 if !ge(0, 2) && ge(1, 2) && ge(-1, 0) => {
                        add_block(&mut *list, x, y, 20);
                        add_block(&mut *list, x, y, 21);
                        continue;
                    }
                    _ => {}
                }
                if mask != 0 {
                    add_block(&mut *list, x, y, mask as usize);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_floor_produces_full_squares_and_a_slope_at_a_step() {
        // Floor at y < 10, one extra block at (5, 10): marching squares put a
        // ramp on its sides instead of a vertical wall.
        let mut generator = CollisionGenerator::default();
        let mut blocks = Vec::new();
        generator.get_blocks(RectI::new(2, 8, 9, 12), |x, y| {
            Ok(if y < 10 || (x == 5 && y == 10) { CollisionKind::Block } else { CollisionKind::None })
        }, &mut blocks).unwrap();
        assert!(blocks.iter().all(|b| b.kind == CollisionKind::Block));
        // Solid interior: a full 1x1 square offset by half a tile.
        assert!(blocks.iter().any(|b| b.space == [2, 8] && b.poly.sides() == 4));
        // Next to the step the square becomes a 5-vertex ramp.
        assert!(blocks.iter().any(|b| b.space == [4, 9] && b.poly.sides() == 5));
    }
}
