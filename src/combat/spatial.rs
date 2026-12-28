//! Bucketed spatial lookup for damage queries.
//!
//! Vanilla asks the World for the entities near a damage area
//! (`World::forEachEntity(boundBox)`), so its cost follows how many entities
//! are near, not how many are in the World. This grid gives Flux the same:
//! boxes are filed into square cells, and a query returns, in insertion
//! order, every box filed in a cell the query box covers. Callers still run
//! their exact test on each candidate, so results equal a full scan.

use crate::game::math::WorldGeometry;
use std::collections::HashMap;

const CELL: f32 = 32.0;

pub struct SpatialGrid {
    width: f32,
    cells: HashMap<(i32, i32), Vec<u32>>,
    /// Boxes too wide to file (or not finite): always candidates.
    everywhere: Vec<u32>,
    len: usize,
}

impl SpatialGrid {
    /// File `boxes` ([x0, y0, x1, y1] world rectangles, None = matches
    /// nothing) by index.
    pub fn new(g: WorldGeometry, boxes: impl IntoIterator<Item = Option<[f32; 4]>>) -> Self {
        let mut grid = Self { width: g.width() as f32, cells: HashMap::new(), everywhere: Vec::new(), len: 0 };
        for (index, rect) in boxes.into_iter().enumerate() {
            grid.len = index + 1;
            let Some(rect) = rect else { continue; };
            let index = index as u32;
            match grid.cell_keys(rect) {
                Some(keys) => for key in keys { grid.cells.entry(key).or_default().push(index); },
                None => grid.everywhere.push(index),
            }
        }
        grid
    }

    /// Indices (ascending) of the filed boxes that may touch `rect`.
    pub fn query(&self, rect: [f32; 4]) -> Vec<usize> {
        let mut found = match self.cell_keys(rect) {
            Some(keys) => keys.into_iter()
                .filter_map(|key| self.cells.get(&key))
                .flatten()
                .chain(self.everywhere.iter())
                .map(|index| *index as usize)
                .collect::<Vec<_>>(),
            None => (0..self.len).collect(),
        };
        found.sort_unstable();
        found.dedup();
        found
    }

    /// The cells a rectangle covers (x wrapped), or None when the rectangle
    /// is not finite or spans more than half the World.
    fn cell_keys(&self, rect: [f32; 4]) -> Option<Vec<(i32, i32)>> {
        if !rect.iter().all(|value| value.is_finite()) { return None; }
        let (x0, x1) = (rect[0].min(rect[2]) - 1.0, rect[0].max(rect[2]) + 1.0);
        let (y0, y1) = (rect[1].min(rect[3]) - 1.0, rect[1].max(rect[3]) + 1.0);
        let span = x1 - x0;
        let mut ranges = Vec::with_capacity(2);
        if self.width > 0.0 {
            if span >= self.width / 2.0 { return None; }
            let start = x0.rem_euclid(self.width);
            let end = start + span;
            if end > self.width {
                ranges.push((start, self.width));
                ranges.push((0.0, end - self.width));
            } else {
                ranges.push((start, end));
            }
        } else {
            ranges.push((x0, x1));
        }
        let (cy0, cy1) = ((y0 / CELL).floor() as i32, (y1 / CELL).floor() as i32);
        if (cy1 - cy0) > 4096 { return None; }
        let mut keys = Vec::new();
        for (a, b) in ranges {
            for cx in (a / CELL).floor() as i32..=(b / CELL).floor() as i32 {
                for cy in cy0..=cy1 { keys.push((cx, cy)); }
            }
        }
        Some(keys)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_finds_nearby_boxes_across_the_wrap_seam() {
        let g = WorldGeometry::new(1000, 500);
        let grid = SpatialGrid::new(g, [
            Some([10.0, 10.0, 12.0, 12.0]),
            Some([500.0, 10.0, 502.0, 12.0]),
            Some([995.0, 10.0, 999.0, 12.0]),
            None,
        ]);
        // Candidates may include extra nearby boxes; never miss a near one.
        let near_origin = grid.query([8.0, 8.0, 14.0, 14.0]);
        assert!(near_origin.contains(&0) && !near_origin.contains(&1));
        // A query box over the seam (x 990..1005 = 990..1000 and 0..5).
        assert!(grid.query([990.0, 8.0, 1005.0, 14.0]).contains(&2));
        assert!(grid.query([-8.0, 8.0, 3.0, 14.0]).contains(&2));
        assert!(!grid.query([480.0, 8.0, 490.0, 14.0]).contains(&2));
        assert!(grid.query([300.0, 300.0, 310.0, 310.0]).is_empty());
    }
}
