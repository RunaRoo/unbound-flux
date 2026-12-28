//! Vanilla `CellularLightIntensityCalculator` (CellularLighting over
//! `CellularLightArray<ScalarLightTraits>`): the scalar light model behind
//! `world.lightLevel`. Cells are stored column-major like Vanilla.

use serde_json::Value as JsonValue;

/// `/lighting.config:intensity`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightParameters {
    pub spread_passes: u32,
    pub spread_max_air: f32,
    pub spread_max_obstacle: f32,
    pub point_max_air: f32,
    pub point_max_obstacle: f32,
    pub point_obstacle_boost: f32,
}

impl LightParameters {
    pub fn from_json(config: &JsonValue) -> Option<Self> {
        let number = |key: &str| config.get(key).and_then(JsonValue::as_f64).map(|value| value as f32);
        Some(Self {
            spread_passes: config.get("spreadPasses")?.as_u64()? as u32,
            spread_max_air: number("spreadMaxAir")?,
            spread_max_obstacle: number("spreadMaxObstacle")?,
            point_max_air: number("pointMaxAir")?,
            point_max_obstacle: number("pointMaxObstacle")?,
            point_obstacle_boost: number("pointObstacleBoost")?,
        })
    }

    /// `CellularLightArray::borderCells`.
    fn border_cells(&self) -> i32 { self.spread_max_air.max(self.point_max_air).max(0.0).ceil() as i32 }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LightCell {
    pub light: f32,
    pub obstacle: bool,
}

#[derive(Debug, Clone, Copy)]
struct PointLight { position: [f32; 2], value: f32, beam: f32, beam_angle: f32, beam_ambience: f32 }

/// One `world.lightLevel` query.
pub struct LightIntensityCalculator {
    parameters: LightParameters,
    query_position: [f32; 2],
    query_min: [i32; 2],
    /// `calculationRegion`: [xMin, yMin, xMax, yMax).
    region: [i32; 4],
    width: usize,
    height: usize,
    cells: Vec<LightCell>,
    spread_lights: Vec<([f32; 2], f32)>,
    point_lights: Vec<PointLight>,
}

impl LightIntensityCalculator {
    /// `CellularLightIntensityCalculator::begin`.
    pub fn begin(parameters: LightParameters, query_position: [f32; 2]) -> Self {
        let query_min = [(query_position[0] - 0.5).floor() as i32, (query_position[1] - 0.5).floor() as i32];
        let border = parameters.border_cells();
        let region = [query_min[0] - border, query_min[1] - border, query_min[0] + 2 + border, query_min[1] + 2 + border];
        let (width, height) = ((region[2] - region[0]) as usize, (region[3] - region[1]) as usize);
        Self {
            parameters, query_position, query_min, region, width, height,
            cells: vec![LightCell::default(); width * height],
            spread_lights: Vec::new(), point_lights: Vec::new(),
        }
    }

    pub fn calculation_region(&self) -> [i32; 4] { self.region }

    pub fn set_cell(&mut self, x: i32, y: i32, cell: LightCell) {
        let index = (x - self.region[0]) as usize * self.height + (y - self.region[1]) as usize;
        if let Some(slot) = self.cells.get_mut(index) { *slot = cell; }
    }

    pub fn add_spread_light(&mut self, position: [f32; 2], light: f32) {
        self.spread_lights.push(([position[0] - self.region[0] as f32, position[1] - self.region[1] as f32], light));
    }

    pub fn add_point_light(&mut self, position: [f32; 2], light: f32, beam: f32, beam_angle: f32, beam_ambience: f32) {
        self.point_lights.push(PointLight {
            position: [position[0] - self.region[0] as f32, position[1] - self.region[1] as f32],
            value: light, beam, beam_angle, beam_ambience,
        });
    }

    fn in_bounds(&self, x: i32, y: i32) -> bool { x >= 0 && (x as usize) < self.width && y >= 0 && (y as usize) < self.height }
    fn light(&self, x: usize, y: usize) -> f32 { self.cells[x * self.height + y].light }
    /// Vanilla reads out of bounds here in release builds; Flux treats cells
    /// outside the array as free of obstacles.
    fn obstacle(&self, x: i32, y: i32) -> bool { self.in_bounds(x, y) && self.cells[x as usize * self.height + y as usize].obstacle }

    /// `CellularLightIntensityCalculator::calculate`.
    pub fn calculate(mut self) -> f32 {
        let min = [(self.query_min[0] - self.region[0]) as usize, (self.query_min[1] - self.region[1]) as usize];
        let max = [min[0] + 2, min[1] + 2];
        self.set_spread_lighting_points();
        self.calculate_light_spread(min, max);
        self.calculate_point_lighting(min, max);
        let ll = self.light(min[0], min[1]);
        let lr = self.light(min[0] + 1, min[1]);
        let ul = self.light(min[0], min[1] + 1);
        let ur = self.light(min[0] + 1, min[1] + 1);
        let xl = self.query_position[0] - 0.5 - self.query_min[0] as f32;
        let yl = self.query_position[1] - 0.5 - self.query_min[1] as f32;
        let lerp = |t: f32, a: f32, b: f32| a + (b - a) * t;
        lerp(yl, lerp(xl, ll, lr), lerp(xl, ul, ur))
    }

    fn set_spread_lighting_points(&mut self) {
        for index in 0..self.spread_lights.len() {
            let (position, value) = self.spread_lights[index];
            // - 0.5 to correct for lights being on the grid corners.
            let min_x = (position[0] - 0.5).floor() as i32;
            let min_y = (position[1] - 0.5).floor() as i32;
            let xdist = position[0] - min_x as f32 - 0.5;
            let ydist = position[1] - min_y as f32 - 0.5;
            let one_block = if self.obstacle(position[0].floor() as i32, position[1].floor() as i32) {
                1.0 / self.parameters.spread_max_obstacle
            } else {
                1.0 / self.parameters.spread_max_air
            };
            // "pre fall-off" a 2x2 area to smooth out floating point positions.
            for (x, y, drop) in [
                (min_x, min_y, 2.0 - (1.0 - xdist) - (1.0 - ydist)),
                (min_x, min_y + 1, 2.0 - (1.0 - xdist) - ydist),
                (min_x + 1, min_y, 2.0 - xdist - (1.0 - ydist)),
                (min_x + 1, min_y + 1, 2.0 - xdist - ydist),
            ] {
                if !self.in_bounds(x, y) { continue; }
                let cell = &mut self.cells[x as usize * self.height + y as usize];
                cell.light = cell.light.max((value - one_block * drop).max(0.0));
            }
        }
    }

    fn calculate_light_spread(&mut self, min: [usize; 2], max: [usize; 2]) {
        let p = self.parameters;
        let (air, obstacle) = (1.0 / p.spread_max_air, 1.0 / p.spread_max_obstacle);
        let (air_diag, obstacle_diag) = (air * std::f32::consts::SQRT_2, obstacle * std::f32::consts::SQRT_2);
        let reach = p.spread_max_air.ceil() as usize;
        let (x_min, y_min) = (min[0] - min[0].min(reach), min[1] - min[1].min(reach));
        let (x_max, y_max) = (self.width.min(max[0] + reach), self.height.min(max[1] + reach));
        if x_max < x_min + 3 || y_max < y_min + 3 { return; }
        let h = self.height;
        let spread = |cells: &mut [LightCell], source: f32, index: usize, drop: f32| {
            cells[index].light = (source - drop).max(cells[index].light);
        };
        for _ in 0..p.spread_passes {
            // Right, up, diag up right, diag down right.
            for x in x_min + 1..x_max - 1 {
                for y in y_min + 1..y_max - 1 {
                    let cell = self.cells[x * h + y];
                    let (straight, diag) = if cell.obstacle { (obstacle, obstacle_diag) } else { (air, air_diag) };
                    spread(&mut self.cells, cell.light, (x + 1) * h + y, straight);
                    spread(&mut self.cells, cell.light, x * h + y + 1, straight);
                    spread(&mut self.cells, cell.light, (x + 1) * h + y + 1, diag);
                    spread(&mut self.cells, cell.light, (x + 1) * h + y - 1, diag);
                }
            }
            // Left, down, diag up left, diag down left.
            for x in (x_min + 1..=x_max - 2).rev() {
                for y in (y_min + 1..=y_max - 2).rev() {
                    let cell = self.cells[x * h + y];
                    let (straight, diag) = if cell.obstacle { (obstacle, obstacle_diag) } else { (air, air_diag) };
                    spread(&mut self.cells, cell.light, (x - 1) * h + y, straight);
                    spread(&mut self.cells, cell.light, x * h + y - 1, straight);
                    spread(&mut self.cells, cell.light, (x - 1) * h + y + 1, diag);
                    spread(&mut self.cells, cell.light, (x - 1) * h + y - 1, diag);
                }
            }
        }
    }

    fn calculate_point_lighting(&mut self, min: [usize; 2], max: [usize; 2]) {
        let p = self.parameters;
        let (per_obstacle, per_air) = (1.0 / p.point_max_obstacle, 1.0 / p.point_max_air);
        for index in 0..self.point_lights.len() {
            let light = self.point_lights[index];
            if light.position[0] < 0.0 || light.position[0] > (self.width - 1) as f32
                || light.position[1] < 0.0 || light.position[1] > (self.height - 1) as f32 { continue; }
            let beam_direction = [light.beam_angle.cos(), light.beam_angle.sin()];
            let max_range = light.value * p.point_max_air;
            let lx_min = (min[0] as f32).max(light.position[0] - max_range).floor() as usize;
            let ly_min = (min[1] as f32).max(light.position[1] - max_range).floor() as usize;
            let lx_max = (max[0] as f32).min(light.position[0] + max_range).ceil().max(0.0) as usize;
            let ly_max = (max[1] as f32).min(light.position[1] + max_range).ceil().max(0.0) as usize;
            for x in lx_min..lx_max.min(self.width) {
                for y in ly_min..ly_max.min(self.height) {
                    let current = self.light(x, y);
                    // + 0.5 to correct block position to center.
                    let block = [x as f32 + 0.5, y as f32 + 0.5];
                    let relative = [block[0] - light.position[0], block[1] - light.position[1]];
                    let distance = (relative[0] * relative[0] + relative[1] * relative[1]).sqrt();
                    if distance == 0.0 {
                        self.cells[x * self.height + y].light = light.value.max(current);
                        continue;
                    }
                    let mut attenuation = distance * per_air;
                    if attenuation >= 1.0 { continue; }
                    let direction = [relative[0] / distance, relative[1] / distance];
                    if light.beam > 0.0 {
                        let along = direction[0] * beam_direction[0] + direction[1] * beam_direction[1];
                        attenuation += (1.0 - light.beam_ambience) * (light.beam * (1.0 - along)).clamp(0.0, 1.0);
                        if attenuation >= 1.0 { continue; }
                    }
                    let remaining = light.value - current - attenuation;
                    if remaining <= 0.0 { continue; }
                    // Circularize the manhattan attenuation.
                    let circular = per_obstacle / direction[0].abs().max(direction[1].abs());
                    let blocked = self.line_attenuation(block, light.position, circular, remaining);
                    attenuation += blocked + blocked.min(circular) * p.point_obstacle_boost;
                    if attenuation < 1.0 {
                        self.cells[x * self.height + y].light = (light.value - attenuation).max(0.0).max(current);
                    }
                }
            }
        }
    }

    /// Xiaolin Wu's line from `start` to `end`, summing obstacle cells.
    fn line_attenuation(&self, start: [f32; 2], end: [f32; 2], per_obstacle: f32, max_attenuation: f32) -> f32 {
        let (x1, y1, x2, y2) = (start[0] - 0.5, start[1] - 0.5, end[0] - 0.5, end[1] - 0.5);
        // The steep case is the shallow one with the axes exchanged.
        let steep = (x2 - x1).abs() < (y2 - y1).abs();
        let (mut a1, mut b1, mut a2, mut b2) = if steep { (y1, x1, y2, x2) } else { (x1, y1, x2, y2) };
        if a2 < a1 { std::mem::swap(&mut a1, &mut a2); std::mem::swap(&mut b1, &mut b2); }
        let obstacle = |a: i32, b: i32| if steep { self.obstacle(b, a) } else { self.obstacle(a, b) };
        let ipart = |value: f32| value.floor() as i32;
        let fpart = |value: f32| value - value.floor();
        let gradient = (b2 - b1) / (a2 - a1);
        let mut total = 0.0f32;

        // First end point.
        let a_end = a1.round();
        let b_end = b1 + gradient * (a_end - a1);
        let gap = (1.0 - fpart64(f64::from(a1) + 0.5)) as f32;
        let a_pixel1 = a_end as i32;
        if obstacle(a_pixel1, ipart(b_end)) { total += (1.0 - fpart(b_end)) * gap * per_obstacle; }
        if obstacle(a_pixel1, ipart(b_end) + 1) { total += fpart(b_end) * gap * per_obstacle; }
        if total >= max_attenuation { return max_attenuation; }
        let mut inter = b_end + gradient;

        // Second end point.
        let a_end = a2.round();
        let b_end = b2 + gradient * (a_end - a2);
        let gap = fpart64(f64::from(a2) + 0.5) as f32;
        let a_pixel2 = a_end as i32;
        if obstacle(a_pixel2, ipart(b_end)) { total += (1.0 - fpart(b_end)) * gap * per_obstacle; }
        if obstacle(a_pixel2, ipart(b_end) + 1) { total += fpart(b_end) * gap * per_obstacle; }
        if total >= max_attenuation { return max_attenuation; }

        for a in a_pixel1 + 1..a_pixel2 {
            let whole = ipart(inter);
            let fraction = inter - whole as f32;
            if obstacle(a, whole) { total += (1.0 - fraction) * per_obstacle; }
            if obstacle(a, whole + 1) { total += fraction * per_obstacle; }
            if total >= max_attenuation { return max_attenuation; }
            inter += gradient;
        }
        total.min(max_attenuation)
    }
}

fn fpart64(value: f64) -> f64 { value - value.floor() }

/// `Sky::dayCycle` for a sky with a day/night cycle: 0 mid-morning, 1 mid-day,
/// 2 mid-evening, 3 mid-night. `transition_time` is `/sky.config:dayTransitionTime`.
pub fn day_cycle(epoch_time: f64, day_length: Option<f32>, transition_time: f32) -> f32 {
    let length = day_length.unwrap_or(1000.0);
    let transition = transition_time / 2.0;
    let time_of_day = if day_length.is_some() { (epoch_time % f64::from(length)) as f32 } else { 0.0 };
    let shifted = (time_of_day + transition / 2.0).rem_euclid(length);
    let positions = [0.0, transition, length / 2.0, length / 2.0 + transition, length];
    let values = [-1.0f32, 1.0, 1.0, 3.0, 3.0];
    // parametricInterpolate2(..., SinWeightOperator, BoundMode::Clamp).
    let mut segment = 0;
    while segment < 3 && shifted >= positions[segment + 1] { segment += 1; }
    let span = positions[segment + 1] - positions[segment];
    let offset = if span > 0.0 { ((shifted - positions[segment]) / span).clamp(0.0, 1.0) } else { 0.0 };
    let weight = ((offset * std::f32::consts::PI - std::f32::consts::FRAC_PI_2).sin() + 1.0) / 2.0;
    (values[segment] * (1.0 - weight) + values[segment + 1] * weight).rem_euclid(4.0)
}

/// `Sky::environmentLight().toRgbF().sum() / 3` of a World.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum SkyLight {
    /// Orbital / Warp skies, or no ambient light.
    #[default]
    Black,
    /// `SkyParameters::skyColoring` right: a fixed `ambientLightLevel`.
    Ambient(f32),
    /// Morning, day, evening and night light of a `SkyColoring`.
    Cycle { levels: [f32; 4], transition_time: f32 },
}

impl SkyLight {
    /// From persisted `SkyParameters` JSON.
    pub fn from_sky_parameters(sky: &JsonValue, transition_time: f32) -> Self {
        let level = |color: &JsonValue| color.as_array().map(|channels| {
            channels.iter().take(3).map(|channel| channel.as_f64().unwrap_or(0.0) as f32 / 255.0).sum::<f32>() / 3.0
        });
        let sky_type = sky.get("skyType").and_then(JsonValue::as_str).unwrap_or("barren");
        if sky_type.eq_ignore_ascii_case("orbital") || sky_type.eq_ignore_ascii_case("warp") { return Self::Black; }
        if let Some(coloring) = sky.get("skyColoring").filter(|value| value.is_object()) {
            let levels = ["morningLightColor", "dayLightColor", "eveningLightColor", "nightLightColor"]
                .map(|key| coloring.get(key).and_then(level).unwrap_or(0.0));
            return Self::Cycle { levels, transition_time };
        }
        sky.get("ambientLightLevel").and_then(level).map_or(Self::Black, Self::Ambient)
    }

    pub fn level(&self, epoch_time: f64, day_length: Option<f32>) -> f32 {
        match *self {
            Self::Black => 0.0,
            Self::Ambient(level) => level,
            Self::Cycle { levels, transition_time } => {
                // listInterpolate2(colors, dayCycle, SinWeightOperator, BoundMode::Wrap).
                let cycle = day_cycle(epoch_time, day_length, transition_time);
                let index = cycle.floor() as usize % 4;
                let offset = cycle - cycle.floor();
                let weight = ((offset * std::f32::consts::PI - std::f32::consts::FRAC_PI_2).sin() + 1.0) / 2.0;
                levels[index] * (1.0 - weight) + levels[(index + 1) % 4] * weight
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARAMETERS: LightParameters = LightParameters {
        spread_passes: 3, spread_max_air: 8.0, spread_max_obstacle: 2.0,
        point_max_air: 8.0, point_max_obstacle: 2.0, point_obstacle_boost: 1.0,
    };

    #[test]
    fn light_level_follows_the_cellular_model() {
        // Uniform ambient light stays what it is.
        let mut lit = LightIntensityCalculator::begin(PARAMETERS, [10.5, 10.5]);
        let region = lit.calculation_region();
        assert_eq!(region, [2, 2, 20, 20]);
        for x in region[0]..region[2] { for y in region[1]..region[3] { lit.set_cell(x, y, LightCell { light: 0.6, obstacle: false }); } }
        assert!((lit.calculate() - 0.6).abs() < 1e-6);

        // A spread light two tiles to the left drops 1/8 per air tile.
        let mut spread = LightIntensityCalculator::begin(PARAMETERS, [10.5, 10.5]);
        spread.add_spread_light([8.5, 10.5], 1.0);
        assert!((spread.calculate() - 0.75).abs() < 1e-5);

        // A point light at the same distance: 1 - 2/8 in the open, and less
        // (obstacle attenuation plus boost) behind a wall.
        let mut open = LightIntensityCalculator::begin(PARAMETERS, [10.5, 10.5]);
        open.add_point_light([8.5, 10.5], 1.0, 0.0, 0.0, 0.0);
        let open = open.calculate();
        assert!((open - 0.75).abs() < 1e-5);
        let mut walled = LightIntensityCalculator::begin(PARAMETERS, [10.5, 10.5]);
        for y in region[1]..region[3] { walled.set_cell(9, y, LightCell { light: 0.0, obstacle: true }); }
        walled.add_point_light([8.5, 10.5], 1.0, 0.0, 0.0, 0.0);
        assert_eq!(walled.calculate(), 0.0);

        // Sky: mid-day is 1, mid-night 3; orbit is always black.
        assert!((day_cycle(250.0, Some(1000.0), 200.0) - 1.0).abs() < 1e-6);
        assert!((day_cycle(750.0, Some(1000.0), 200.0) - 3.0).abs() < 1e-6);
        let cycle = SkyLight::Cycle { levels: [0.5, 1.0, 0.5, 0.1], transition_time: 200.0 };
        assert!((cycle.level(250.0, Some(1000.0)) - 1.0).abs() < 1e-6);
        assert!((cycle.level(750.0, Some(1000.0)) - 0.1).abs() < 1e-6);
        let sky = serde_json::json!({"skyType": "orbital", "ambientLightLevel": [255, 255, 255]});
        assert_eq!(SkyLight::from_sky_parameters(&sky, 200.0), SkyLight::Black);
    }
}
