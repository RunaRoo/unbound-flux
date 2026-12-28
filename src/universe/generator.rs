use super::coordinates::UniversePosition128;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UniverseLayout {
    VanillaScatter,
    SpiralGalaxies,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UniverseGeneratorConfig {
    pub layout: UniverseLayout,
    pub universe_seed: String,
    pub cell_size: String,
    pub maximum_systems_per_cell: u16,
    pub density: f64,
    pub galaxy_radius: String,
    pub galaxy_arm_count: u8,
    pub galaxy_core_density: f64,
    pub galaxy_arm_density: f64,
    pub galaxy_spacing: String,
}

impl Default for UniverseGeneratorConfig {
    fn default() -> Self {
        Self {
            layout: UniverseLayout::VanillaScatter,
            universe_seed: "0".into(),
            cell_size: "4096".into(),
            maximum_systems_per_cell: 64,
            density: 0.08,
            galaxy_radius: "250000".into(),
            galaxy_arm_count: 4,
            galaxy_core_density: 0.9,
            galaxy_arm_density: 0.6,
            galaxy_spacing: "2000000".into(),
        }
    }
}

impl UniverseGeneratorConfig {
    pub fn validate(&self) -> Result<()> {
        parse_i128(&self.universe_seed, "universeSeed")?;
        if parse_i128(&self.cell_size, "cellSize")? <= 0 {
            bail!("Universe cellSize must be positive");
        }
        if parse_i128(&self.galaxy_radius, "galaxyRadius")? <= 0 {
            bail!("Universe galaxyRadius must be positive");
        }
        if parse_i128(&self.galaxy_spacing, "galaxySpacing")? <= 0 {
            bail!("Universe galaxySpacing must be positive");
        }
        if self.maximum_systems_per_cell == 0 || self.maximum_systems_per_cell > 4096 {
            bail!("Universe maximumSystemsPerCell must be between 1 and 4096");
        }
        for (name, value) in [
            ("density", self.density),
            ("galaxyCoreDensity", self.galaxy_core_density),
            ("galaxyArmDensity", self.galaxy_arm_density),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                bail!("Universe {name} must be finite and between 0 and 1");
            }
        }
        if self.galaxy_arm_count == 0 || self.galaxy_arm_count > 32 {
            bail!("Universe galaxyArmCount must be between 1 and 32");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniverseCell {
    pub x: i128,
    pub y: i128,
    pub z: i128,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedSystem {
    pub coordinate: UniversePositionDocument,
    pub system_seed: String,
    pub spectral_class: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniversePositionDocument {
    pub x: String,
    pub y: String,
    pub z: String,
}

impl From<UniversePosition128> for UniversePositionDocument {
    fn from(value: UniversePosition128) -> Self {
        Self {
            x: value.location.x.to_string(),
            y: value.location.y.to_string(),
            z: value.location.z.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct UniverseGenerator {
    config: UniverseGeneratorConfig,
    seed: i128,
    cell_size: i128,
}

impl UniverseGenerator {
    pub fn new(config: UniverseGeneratorConfig) -> Result<Self> {
        config.validate()?;
        let seed = parse_i128(&config.universe_seed, "universeSeed")?;
        let cell_size = parse_i128(&config.cell_size, "cellSize")?;
        Ok(Self { config, seed, cell_size })
    }

    pub fn config(&self) -> &UniverseGeneratorConfig { &self.config }

    /// Generates only one requested Universe cell. The address-space size has
    /// no effect on RAM use because no global star catalogue is materialised.
    pub fn systems_in_cell(&self, cell: UniverseCell) -> Vec<GeneratedSystem> {
        let mut state = hash_cell(self.seed, cell);
        let occupancy = match self.config.layout {
            UniverseLayout::VanillaScatter => self.config.density,
            UniverseLayout::SpiralGalaxies => self.spiral_density(cell),
        };
        let expected = occupancy * f64::from(self.config.maximum_systems_per_cell);
        let floor = expected.floor() as u16;
        let fractional = expected - f64::from(floor);
        let extra = if unit_f64(next_u64(&mut state)) < fractional { 1 } else { 0 };
        let count = floor.saturating_add(extra).min(self.config.maximum_systems_per_cell);

        let mut systems = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let offset_x = bounded_i128(next_u64(&mut state), self.cell_size);
            let offset_y = bounded_i128(next_u64(&mut state), self.cell_size);
            let offset_z = bounded_i128(next_u64(&mut state), self.cell_size);
            let coordinate = UniversePosition128::new(
                cell.x.saturating_mul(self.cell_size).saturating_add(offset_x),
                cell.y.saturating_mul(self.cell_size).saturating_add(offset_y),
                cell.z.saturating_mul(self.cell_size).saturating_add(offset_z),
            );
            systems.push(GeneratedSystem {
                coordinate: coordinate.into(),
                system_seed: i128::from(next_u64(&mut state)).to_string(),
                spectral_class: (next_u64(&mut state) % 8) as u8,
            });
        }
        systems.sort_by(|left, right| {
            (&left.coordinate.x, &left.coordinate.y, &left.coordinate.z)
                .cmp(&(&right.coordinate.x, &right.coordinate.y, &right.coordinate.z))
        });
        systems
    }

    fn spiral_density(&self, cell: UniverseCell) -> f64 {
        // Density is evaluated from the cell centre using local f64 values.
        // We intentionally do not cast arbitrary i128 world coordinates directly:
        // modulo folding keeps the calculation bounded and deterministic.
        let fold = |value: i128| -> f64 {
            let folded = value.rem_euclid(1_000_000_000i128) as i64;
            folded as f64
        };
        let x = fold(cell.x);
        let y = fold(cell.y);
        let radius = (x * x + y * y).sqrt().max(1.0);
        let angle = y.atan2(x);
        let arms = f64::from(self.config.galaxy_arm_count);
        let arm_wave = ((angle * arms - radius.ln() * 1.7).cos() * 0.5 + 0.5).powf(3.0);
        let core = 1.0 / (1.0 + radius / 120_000.0);
        let combined = self.config.density
            + core * self.config.galaxy_core_density
            + arm_wave * self.config.galaxy_arm_density;
        combined.clamp(0.0, 1.0)
    }
}

fn parse_i128(value: &str, name: &str) -> Result<i128> {
    value.parse::<i128>().map_err(|_| anyhow::anyhow!("invalid {name} '{value}'"))
}

fn hash_cell(seed: i128, cell: UniverseCell) -> u64 {
    let mut state = fold_i128(seed) ^ 0x9e3779b97f4a7c15;
    state = mix64(state ^ fold_i128(cell.x));
    state = mix64(state ^ fold_i128(cell.y).rotate_left(21));
    mix64(state ^ fold_i128(cell.z).rotate_left(42))
}

fn fold_i128(value: i128) -> u64 {
    let bits = value as u128;
    (bits as u64) ^ ((bits >> 64) as u64)
}

fn mix64(mut value: u64) -> u64 {
    value ^= value >> 30;
    value = value.wrapping_mul(0xbf58476d1ce4e5b9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94d049bb133111eb);
    value ^ (value >> 31)
}

fn next_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    mix64(*state)
}

fn unit_f64(value: u64) -> f64 {
    ((value >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
}

fn bounded_i128(value: u64, upper: i128) -> i128 {
    if upper <= 1 { 0 } else { i128::from(value) % upper }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_generation_is_repeatable() {
        let generator = UniverseGenerator::new(UniverseGeneratorConfig::default()).unwrap();
        let cell = UniverseCell { x: 12, y: -5, z: 1 };
        assert_eq!(generator.systems_in_cell(cell), generator.systems_in_cell(cell));
    }
}
