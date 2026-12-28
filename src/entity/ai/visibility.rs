use crate::game::{TilePos, Vec2, WorldGeometry};
use anyhow::Result;

pub trait VisibilityGrid {
    fn blocks_vision(&mut self, position: TilePos) -> Result<bool>;
}

/// Grid DDA visibility test with cyclic horizontal geometry.
///
/// End-point cells are not treated as occluders, matching the practical
/// Starbound requirement that an actor can see a target standing adjacent to
/// a wall while solid cells between them block acquisition.
pub fn line_of_sight<G: VisibilityGrid>(
    grid: &mut G,
    geometry: WorldGeometry,
    from: Vec2<f32>,
    to: Vec2<f32>,
    maximum_distance: f32,
) -> Result<bool> {
    if maximum_distance < 0.0 || !maximum_distance.is_finite() {
        return Ok(false);
    }
    let dx = geometry.diff_f32(to.x, from.x);
    let dy = to.y - from.y;
    let distance_squared = dx * dx + dy * dy;
    if distance_squared > maximum_distance * maximum_distance {
        return Ok(false);
    }
    if distance_squared <= f32::EPSILON {
        return Ok(true);
    }

    let target_x = from.x + dx;
    let mut x = from.x.floor() as i32;
    let mut y = from.y.floor() as i32;
    let end_x = target_x.floor() as i32;
    let end_y = to.y.floor() as i32;
    let step_x = if dx < 0.0 { -1 } else { 1 };
    let step_y = if dy < 0.0 { -1 } else { 1 };
    let inverse_dx = if dx.abs() <= f32::EPSILON { f32::INFINITY } else { 1.0 / dx.abs() };
    let inverse_dy = if dy.abs() <= f32::EPSILON { f32::INFINITY } else { 1.0 / dy.abs() };
    let next_vertical = if step_x > 0 { x as f32 + 1.0 } else { x as f32 };
    let next_horizontal = if step_y > 0 { y as f32 + 1.0 } else { y as f32 };
    let mut t_max_x = if inverse_dx.is_infinite() {
        f32::INFINITY
    } else {
        (next_vertical - from.x).abs() * inverse_dx
    };
    let mut t_max_y = if inverse_dy.is_infinite() {
        f32::INFINITY
    } else {
        (next_horizontal - from.y).abs() * inverse_dy
    };
    let t_delta_x = inverse_dx;
    let t_delta_y = inverse_dy;

    let maximum_steps = (dx.abs().ceil() + dy.abs().ceil()) as usize + 4;
    for _ in 0..maximum_steps {
        if x == end_x && y == end_y {
            return Ok(true);
        }
        if t_max_x < t_max_y {
            x += step_x;
            t_max_x += t_delta_x;
        } else {
            y += step_y;
            t_max_y += t_delta_y;
        }
        if x == end_x && y == end_y {
            return Ok(true);
        }
        let tile = TilePos::new(geometry.xwrap_i32(x), y);
        if tile.y < 0 || tile.y >= geometry.height() as i32 {
            return Ok(false);
        }
        if grid.blocks_vision(tile)? {
            return Ok(false);
        }
    }
    Ok(false)
}
