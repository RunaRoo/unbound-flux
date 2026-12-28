use crate::game::{TilePos, WorldGeometry};
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub trait NavigationGrid {
    fn solid(&mut self, position: TilePos) -> Result<bool>;
    fn platform(&mut self, position: TilePos) -> Result<bool>;
}

#[derive(Debug, Clone, Copy)]
pub struct PlatformPathConfig {
    pub horizontal_radius: i32,
    pub vertical_radius: i32,
    pub maximum_nodes: usize,
    pub actor_height: i32,
    pub maximum_jump_height: i32,
    pub maximum_jump_distance: i32,
    pub maximum_drop: i32,
}

impl Default for PlatformPathConfig {
    fn default() -> Self {
        Self {
            horizontal_radius: 32,
            vertical_radius: 16,
            maximum_nodes: 512,
            actor_height: 2,
            maximum_jump_height: 4,
            maximum_jump_distance: 4,
            maximum_drop: 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformAction {
    Walk(i8),
    Jump(i8),
    Drop(i8),
    Hold,
}

#[derive(Debug, Clone)]
pub struct PlatformPath {
    pub nodes: Vec<TilePos>,
    pub first_action: PlatformAction,
    pub visited_nodes: usize,
}

/// Bounded local platform path search. It intentionally models the simple
/// Starbound actor vocabulary: walk, jump and drop. It is not a general navmesh
/// and never scans an entire planet.
pub fn find_platform_path<G: NavigationGrid>(
    grid: &mut G,
    geometry: WorldGeometry,
    start: TilePos,
    goal: TilePos,
    config: PlatformPathConfig,
) -> Result<Option<PlatformPath>> {
    let start = nearest_standable(grid, geometry, start, config.actor_height, config.maximum_drop)?;
    let goal = nearest_standable(grid, geometry, goal, config.actor_height, config.maximum_drop)?;
    let (Some(start), Some(goal)) = (start, goal) else { return Ok(None); };
    if start == goal {
        return Ok(Some(PlatformPath {
            nodes: vec![start],
            first_action: PlatformAction::Hold,
            visited_nodes: 1,
        }));
    }

    let mut open = VecDeque::from([start]);
    let mut seen = BTreeSet::from([start]);
    let mut parent = BTreeMap::<TilePos, (TilePos, PlatformAction)>::new();
    let mut visited = 0usize;

    while let Some(current) = open.pop_front() {
        visited += 1;
        if visited > config.maximum_nodes {
            break;
        }
        for (next, action) in neighbours(grid, geometry, current, config)? {
            let dx = geometry.diff_i32(next.x, start.x).abs();
            let dy = (next.y - start.y).abs();
            if dx > config.horizontal_radius || dy > config.vertical_radius || !seen.insert(next) {
                continue;
            }
            parent.insert(next, (current, action));
            if next == goal {
                return Ok(Some(reconstruct(start, goal, parent, visited)));
            }
            open.push_back(next);
        }
    }
    Ok(None)
}

fn reconstruct(
    start: TilePos,
    goal: TilePos,
    parent: BTreeMap<TilePos, (TilePos, PlatformAction)>,
    visited_nodes: usize,
) -> PlatformPath {
    let mut nodes = vec![goal];
    let mut cursor = goal;
    let mut first_action = PlatformAction::Hold;
    while cursor != start {
        let (previous, action) = parent[&cursor];
        first_action = action;
        cursor = previous;
        nodes.push(cursor);
    }
    nodes.reverse();
    PlatformPath { nodes, first_action, visited_nodes }
}

fn neighbours<G: NavigationGrid>(
    grid: &mut G,
    geometry: WorldGeometry,
    current: TilePos,
    config: PlatformPathConfig,
) -> Result<Vec<(TilePos, PlatformAction)>> {
    let mut result = Vec::with_capacity(12);
    for direction in [-1, 1] {
        let walk = TilePos::new(geometry.xwrap_i32(current.x + direction), current.y);
        if standable(grid, geometry, walk, config.actor_height)? {
            result.push((walk, PlatformAction::Walk(direction as i8)));
        }
    }

    for direction in [-1, 1] {
        for dx in 0..=config.maximum_jump_distance {
            let signed_dx = direction * dx;
            for dy in 1..=config.maximum_jump_height {
                let candidate = TilePos::new(
                    geometry.xwrap_i32(current.x + signed_dx),
                    current.y + dy,
                );
                if standable(grid, geometry, candidate, config.actor_height)?
                    && arc_clear(grid, geometry, current, candidate, config.actor_height)?
                {
                    result.push((candidate, PlatformAction::Jump(direction as i8)));
                    break;
                }
            }
        }
    }

    for direction in [-1, 0, 1] {
        let x = geometry.xwrap_i32(current.x + direction);
        for drop in 1..=config.maximum_drop {
            let candidate = TilePos::new(x, current.y - drop);
            if candidate.y < 0 {
                break;
            }
            if standable(grid, geometry, candidate, config.actor_height)? {
                result.push((candidate, PlatformAction::Drop(direction as i8)));
                break;
            }
        }
    }
    Ok(result)
}

fn nearest_standable<G: NavigationGrid>(
    grid: &mut G,
    geometry: WorldGeometry,
    position: TilePos,
    actor_height: i32,
    vertical_search: i32,
) -> Result<Option<TilePos>> {
    for delta in 0..=vertical_search {
        for y in [position.y - delta, position.y + delta] {
            if y < 0 || y >= geometry.height() as i32 {
                continue;
            }
            let candidate = TilePos::new(geometry.xwrap_i32(position.x), y);
            if standable(grid, geometry, candidate, actor_height)? {
                return Ok(Some(candidate));
            }
        }
    }
    Ok(None)
}

fn standable<G: NavigationGrid>(
    grid: &mut G,
    geometry: WorldGeometry,
    feet: TilePos,
    actor_height: i32,
) -> Result<bool> {
    if feet.y <= 0 || feet.y + actor_height >= geometry.height() as i32 {
        return Ok(false);
    }
    for offset in 0..actor_height {
        if grid.solid(TilePos::new(geometry.xwrap_i32(feet.x), feet.y + offset))? {
            return Ok(false);
        }
    }
    let below = TilePos::new(geometry.xwrap_i32(feet.x), feet.y - 1);
    Ok(grid.solid(below)? || grid.platform(below)?)
}

fn arc_clear<G: NavigationGrid>(
    grid: &mut G,
    geometry: WorldGeometry,
    start: TilePos,
    end: TilePos,
    actor_height: i32,
) -> Result<bool> {
    let dx = geometry.diff_i32(end.x, start.x);
    let dy = end.y - start.y;
    let steps = dx.abs().max(dy.abs()).max(1);
    for step in 1..steps {
        let t = step as f32 / steps as f32;
        let x = geometry.xwrap_i32((start.x as f32 + dx as f32 * t).round() as i32);
        let arc = 4.0 * t * (1.0 - t) * (dy.abs().max(2) as f32);
        let y = (start.y as f32 + dy as f32 * t + arc).round() as i32;
        for body in 0..actor_height {
            if grid.solid(TilePos::new(x, y + body))? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
