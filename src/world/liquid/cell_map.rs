//! One `u32` per tile position in 32x32 pages, for the liquid engine: it
//! looks up every cell and its neighbours several times per update.

use crate::game::TilePos;
use std::{cell::Cell, collections::HashMap};

const PAGE: usize = 32 * 32;

/// Positions never set read as 0.
#[derive(Debug, Clone, Default)]
pub(super) struct CellMap {
    pages: HashMap<(i32, i32), usize>,
    cells: Vec<Box<[u32; PAGE]>>,
    /// The page of the previous lookup; neighbours mostly share it.
    last: Cell<Option<((i32, i32), usize)>>,
}

impl CellMap {
    fn page(&self, key: (i32, i32)) -> Option<usize> {
        if let Some((last, page)) = self.last.get() {
            if last == key { return Some(page); }
        }
        let page = *self.pages.get(&key)?;
        self.last.set(Some((key, page)));
        Some(page)
    }

    fn split(position: TilePos) -> ((i32, i32), usize) {
        ((position.x >> 5, position.y >> 5), ((position.x & 31) as usize) << 5 | (position.y & 31) as usize)
    }

    pub(super) fn get(&self, position: TilePos) -> u32 {
        let (key, index) = Self::split(position);
        self.page(key).map_or(0, |page| self.cells[page][index])
    }

    pub(super) fn set(&mut self, position: TilePos, value: u32) {
        let (key, index) = Self::split(position);
        let page = self.page(key).unwrap_or_else(|| {
            let page = self.pages.len();
            // Pages left over from before `clear` are reused.
            match self.cells.get_mut(page) {
                Some(cells) => cells.fill(0),
                None => self.cells.push(Box::new([0; PAGE])),
            }
            self.pages.insert(key, page);
            self.last.set(Some((key, page)));
            page
        });
        self.cells[page][index] = value;
    }

    pub(super) fn clear(&mut self) {
        // Keep the pages of a normal update, not those of a whole arrival.
        self.cells.truncate(256);
        self.pages.clear();
        self.last.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_survive_page_changes_and_not_a_clear() {
        let mut map = CellMap::default();
        let positions = [TilePos::new(-1, -1), TilePos::new(0, 0), TilePos::new(31, 32), TilePos::new(-33, 700)];
        for (value, position) in positions.iter().enumerate() { map.set(*position, value as u32 + 1); }
        for (value, position) in positions.iter().enumerate() { assert_eq!(map.get(*position), value as u32 + 1); }
        assert_eq!(map.get(TilePos::new(1, 0)), 0);
        map.clear();
        assert!(positions.iter().all(|position| map.get(*position) == 0));
        map.set(positions[3], 9);
        assert_eq!(map.get(TilePos::new(-1, -1)), 0);
        assert_eq!(map.get(positions[3]), 9);
    }
}
