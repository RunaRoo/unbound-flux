use super::random::RandomSource;
use crate::assets::star_json::StarJsonExt;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value as JsonValue};

const SAMPLE_SIZE: usize = 512;
const TABLE_SIZE: usize = SAMPLE_SIZE * 2 + 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerlinType {
    Perlin,
    Billow,
    RidgedMulti,
}

impl PerlinType {
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "perlin" | "standard" => Ok(Self::Perlin),
            "billow" => Ok(Self::Billow),
            "ridgedmulti" | "ridged" | "ridge" => Ok(Self::RidgedMulti),
            other => bail!("unknown Starbound Perlin type '{other}'"),
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Perlin => "perlin",
            Self::Billow => "billow",
            Self::RidgedMulti => "ridgedMulti",
        }
    }
}

#[derive(Clone)]
pub struct Perlin {
    kind: PerlinType,
    seed: u64,
    octaves: usize,
    frequency: f32,
    amplitude: f32,
    bias: f32,
    alpha: f32,
    beta: f32,
    offset: f32,
    gain: f32,
    p: Vec<usize>,
    g1: Vec<f32>,
    g2: Vec<[f32; 2]>,
    g3: Vec<[f32; 3]>,
}

impl Perlin {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        kind: PerlinType,
        octaves: usize,
        frequency: f32,
        amplitude: f32,
        bias: f32,
        alpha: f32,
        beta: f32,
        seed: u64,
    ) -> Self {
        Self::new_full(
            kind,
            octaves,
            frequency,
            amplitude,
            bias,
            alpha,
            beta,
            1.0,
            2.0,
            seed,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_full(
        kind: PerlinType,
        octaves: usize,
        frequency: f32,
        amplitude: f32,
        bias: f32,
        alpha: f32,
        beta: f32,
        offset: f32,
        gain: f32,
        seed: u64,
    ) -> Self {
        let mut output = Self {
            kind,
            seed,
            octaves,
            frequency,
            amplitude,
            bias,
            alpha,
            beta,
            offset,
            gain,
            p: vec![0; TABLE_SIZE],
            g1: vec![0.0; TABLE_SIZE],
            g2: vec![[0.0; 2]; TABLE_SIZE],
            g3: vec![[0.0; 3]; TABLE_SIZE],
        };
        output.init();
        output
    }

    pub fn from_json(config: &JsonValue, seed: u64, path: &str) -> Result<Self> {
        let object = config
            .as_object()
            .with_context(|| format!("{path} must be an object"))?;
        // Literal StarPerlin(Json, seed) field semantics. `type` is required;
        // all numeric values use Vanilla Json accessors and truncating integer
        // truncation for octave count.
        let kind = PerlinType::parse(
            object
                .get("type")
                .and_then(JsonValue::as_str)
                .with_context(|| format!("{path}.type must be a string"))?,
        )?;
        let number = |key: &str, default: f32| -> Result<f32> {
            object
                .get(key)
                .map(|value| value.star_f32())
                .transpose()
                .with_context(|| format!("{path}.{key} must use Vanilla numeric semantics"))
                .map(|value| value.unwrap_or(default))
        };
        let octaves = object
            .get("octaves")
            .map(|value| value.star_i32())
            .transpose()
            .with_context(|| format!("{path}.octaves must use Vanilla integer semantics"))?
            .unwrap_or(1)
            .max(0) as usize;
        Ok(Self::new_full(
            kind,
            octaves,
            number("frequency", 1.0)?,
            number("amplitude", 1.0)?,
            number("bias", 0.0)?,
            number("alpha", 2.0)?,
            number("beta", 2.0)?,
            number("offset", 1.0)?,
            number("gain", 2.0)?,
            seed,
        ))
    }

    pub fn to_json(&self) -> JsonValue {
        json!({
            "seed": self.seed,
            "octaves": self.octaves,
            "frequency": self.frequency,
            "amplitude": self.amplitude,
            "bias": self.bias,
            "alpha": self.alpha,
            "beta": self.beta,
            "offset": self.offset,
            "gain": self.gain,
            "type": self.kind.name()
        })
    }

    pub fn get1(&self, x: f32) -> f32 {
        match self.kind {
            PerlinType::Perlin => self.perlin1(x),
            PerlinType::Billow => self.billow1(x),
            PerlinType::RidgedMulti => self.ridged1(x),
        }
    }

    pub fn get2(&self, x: f32, y: f32) -> f32 {
        match self.kind {
            PerlinType::Perlin => self.perlin2(x, y),
            PerlinType::Billow => self.billow2(x, y),
            PerlinType::RidgedMulti => self.ridged2(x, y),
        }
    }

    pub fn get3(&self, x: f32, y: f32, z: f32) -> f32 {
        match self.kind {
            PerlinType::Perlin => self.perlin3(x, y, z),
            PerlinType::Billow => self.billow3(x, y, z),
            PerlinType::RidgedMulti => self.ridged3(x, y, z),
        }
    }

    fn init(&mut self) {
        let mut random = RandomSource::new(self.seed);
        for index in 0..SAMPLE_SIZE {
            self.p[index] = index;
            self.g1[index] = random.i64_range(-(SAMPLE_SIZE as i64), SAMPLE_SIZE as i64) as f32
                / SAMPLE_SIZE as f32;
            let mut g2 = [0.0; 2];
            for value in &mut g2 {
                *value = random.i64_range(-(SAMPLE_SIZE as i64), SAMPLE_SIZE as i64) as f32
                    / SAMPLE_SIZE as f32;
            }
            normalize2(&mut g2);
            self.g2[index] = g2;
            let mut g3 = [0.0; 3];
            for value in &mut g3 {
                *value = random.i64_range(-(SAMPLE_SIZE as i64), SAMPLE_SIZE as i64) as f32
                    / SAMPLE_SIZE as f32;
            }
            normalize3(&mut g3);
            self.g3[index] = g3;
        }
        let mut index = SAMPLE_SIZE;
        while index > 1 {
            index -= 1;
            let selected = random.u64_range(0, (SAMPLE_SIZE - 1) as u64) as usize;
            self.p.swap(index, selected);
        }
        for index in 0..SAMPLE_SIZE + 2 {
            self.p[SAMPLE_SIZE + index] = self.p[index];
            self.g1[SAMPLE_SIZE + index] = self.g1[index];
            self.g2[SAMPLE_SIZE + index] = self.g2[index];
            self.g3[SAMPLE_SIZE + index] = self.g3[index];
        }
    }

    fn noise1(&self, x: f32) -> f32 {
        let (b0, b1, r0, r1) = setup(x);
        let sx = s_curve(r0);
        let u = r0 * self.g1[self.p[b0]];
        let v = r1 * self.g1[self.p[b1]];
        lerp(sx, u, v)
    }

    fn noise2(&self, x: f32, y: f32) -> f32 {
        let (bx0, bx1, rx0, rx1) = setup(x);
        let (by0, by1, ry0, ry1) = setup(y);
        let i = self.p[bx0];
        let j = self.p[bx1];
        let b00 = self.p[i + by0];
        let b10 = self.p[j + by0];
        let b01 = self.p[i + by1];
        let b11 = self.p[j + by1];
        let sx = s_curve(rx0);
        let sy = s_curve(ry0);
        let a = lerp(
            sx,
            dot2(self.g2[b00], rx0, ry0),
            dot2(self.g2[b10], rx1, ry0),
        );
        let b = lerp(
            sx,
            dot2(self.g2[b01], rx0, ry1),
            dot2(self.g2[b11], rx1, ry1),
        );
        lerp(sy, a, b)
    }

    fn noise3(&self, x: f32, y: f32, z: f32) -> f32 {
        let (bx0, bx1, rx0, rx1) = setup(x);
        let (by0, by1, ry0, ry1) = setup(y);
        let (bz0, bz1, rz0, rz1) = setup(z);
        let i = self.p[bx0];
        let j = self.p[bx1];
        let b00 = self.p[i + by0];
        let b10 = self.p[j + by0];
        let b01 = self.p[i + by1];
        let b11 = self.p[j + by1];
        let sx = s_curve(rx0);
        let sy = s_curve(ry0);
        let sz = s_curve(rz0);
        let a = lerp(
            sx,
            dot3(self.g3[b00 + bz0], rx0, ry0, rz0),
            dot3(self.g3[b10 + bz0], rx1, ry0, rz0),
        );
        let b = lerp(
            sx,
            dot3(self.g3[b01 + bz0], rx0, ry1, rz0),
            dot3(self.g3[b11 + bz0], rx1, ry1, rz0),
        );
        let c = lerp(sy, a, b);
        let a = lerp(
            sx,
            dot3(self.g3[b00 + bz1], rx0, ry0, rz1),
            dot3(self.g3[b10 + bz1], rx1, ry0, rz1),
        );
        let b = lerp(
            sx,
            dot3(self.g3[b01 + bz1], rx0, ry1, rz1),
            dot3(self.g3[b11 + bz1], rx1, ry1, rz1),
        );
        lerp(sz, c, lerp(sy, a, b))
    }

    fn perlin1(&self, mut x: f32) -> f32 {
        x *= self.frequency;
        let mut sum = 0.0;
        let mut scale = 1.0;
        for _ in 0..self.octaves {
            sum += self.noise1(x) / scale;
            scale *= self.alpha;
            x *= self.beta;
        }
        sum * self.amplitude + self.bias
    }

    fn perlin2(&self, mut x: f32, mut y: f32) -> f32 {
        x *= self.frequency;
        y *= self.frequency;
        let mut sum = 0.0;
        let mut scale = 1.0;
        for _ in 0..self.octaves {
            sum += self.noise2(x, y) / scale;
            scale *= self.alpha;
            x *= self.beta;
            y *= self.beta;
        }
        sum * self.amplitude + self.bias
    }

    fn perlin3(&self, mut x: f32, mut y: f32, mut z: f32) -> f32 {
        x *= self.frequency;
        y *= self.frequency;
        z *= self.frequency;
        let mut sum = 0.0;
        let mut scale = 1.0;
        for _ in 0..self.octaves {
            sum += self.noise3(x, y, z) / scale;
            scale *= self.alpha;
            x *= self.beta;
            y *= self.beta;
            z *= self.beta;
        }
        sum * self.amplitude + self.bias
    }

    fn billow1(&self, mut x: f32) -> f32 {
        x *= self.frequency;
        let mut sum = 0.0;
        let mut scale = 1.0;
        for _ in 0..self.octaves {
            sum += (2.0 * self.noise1(x).abs() - 1.0) / scale;
            scale *= self.alpha;
            x *= self.beta;
        }
        (sum + 0.5) * self.amplitude + self.bias
    }

    fn billow2(&self, mut x: f32, mut y: f32) -> f32 {
        x *= self.frequency;
        y *= self.frequency;
        let mut sum = 0.0;
        let mut scale = 1.0;
        for _ in 0..self.octaves {
            sum += (2.0 * self.noise2(x, y).abs() - 1.0) / scale;
            scale *= self.alpha;
            x *= self.beta;
            y *= self.beta;
        }
        (sum + 0.5) * self.amplitude + self.bias
    }

    fn billow3(&self, mut x: f32, mut y: f32, mut z: f32) -> f32 {
        x *= self.frequency;
        y *= self.frequency;
        z *= self.frequency;
        let mut sum = 0.0;
        let mut scale = 1.0;
        for _ in 0..self.octaves {
            sum += (2.0 * self.noise3(x, y, z).abs() - 1.0) / scale;
            scale *= self.alpha;
            x *= self.beta;
            y *= self.beta;
            z *= self.beta;
        }
        (sum + 0.5) * self.amplitude + self.bias
    }

    fn ridged1(&self, mut x: f32) -> f32 {
        x *= self.frequency;
        let mut sum = 0.0;
        let mut scale = 1.0;
        let mut weight = 1.0;
        for _ in 0..self.octaves {
            let mut value = self.offset - self.noise1(x).abs();
            value *= value;
            value *= weight;
            weight = (value * self.gain).clamp(0.0, 1.0);
            sum += value / scale;
            scale *= self.alpha;
            x *= self.beta;
        }
        ((sum * 1.25) - 1.0) * self.amplitude + self.bias
    }

    fn ridged2(&self, mut x: f32, mut y: f32) -> f32 {
        x *= self.frequency;
        y *= self.frequency;
        let mut sum = 0.0;
        let mut scale = 1.0;
        let mut weight = 1.0;
        for _ in 0..self.octaves {
            let mut value = self.offset - self.noise2(x, y).abs();
            value *= value;
            value *= weight;
            weight = (value * self.gain).clamp(0.0, 1.0);
            sum += value / scale;
            scale *= self.alpha;
            x *= self.beta;
            y *= self.beta;
        }
        ((sum * 1.25) - 1.0) * self.amplitude + self.bias
    }

    fn ridged3(&self, mut x: f32, mut y: f32, mut z: f32) -> f32 {
        x *= self.frequency;
        y *= self.frequency;
        z *= self.frequency;
        let mut sum = 0.0;
        let mut scale = 1.0;
        let mut weight = 1.0;
        for _ in 0..self.octaves {
            let mut value = self.offset - self.noise3(x, y, z).abs();
            value *= value;
            value *= weight;
            weight = (value * self.gain).clamp(0.0, 1.0);
            sum += value / scale;
            scale *= self.alpha;
            x *= self.beta;
            y *= self.beta;
            z *= self.beta;
        }
        ((sum * 1.25) - 1.0) * self.amplitude + self.bias
    }
}

fn setup(value: f32) -> (usize, usize, f32, f32) {
    let integer = value.floor() as i32;
    let fractional = value - integer as f32;
    (
        (integer & (SAMPLE_SIZE as i32 - 1)) as usize,
        ((integer + 1) & (SAMPLE_SIZE as i32 - 1)) as usize,
        fractional,
        fractional - 1.0,
    )
}

fn s_curve(value: f32) -> f32 {
    value * value * (3.0 - 2.0 * value)
}

fn lerp(factor: f32, a: f32, b: f32) -> f32 {
    a + factor * (b - a)
}

fn dot2(vector: [f32; 2], x: f32, y: f32) -> f32 {
    x * vector[0] + y * vector[1]
}

fn dot3(vector: [f32; 3], x: f32, y: f32, z: f32) -> f32 {
    x * vector[0] + y * vector[1] + z * vector[2]
}

fn normalize2(vector: &mut [f32; 2]) {
    let length = (vector[0] * vector[0] + vector[1] * vector[1]).sqrt();
    if length == 0.0 {
        vector[0] = 1.0;
        vector[1] = 0.0;
    } else {
        vector[0] /= length;
        vector[1] /= length;
    }
}

fn normalize3(vector: &mut [f32; 3]) {
    let length = (vector[0] * vector[0] + vector[1] * vector[1] + vector[2] * vector[2]).sqrt();
    if length == 0.0 {
        vector[0] = 1.0;
        vector[1] = 0.0;
        vector[2] = 0.0;
    } else {
        vector[0] /= length;
        vector[1] /= length;
        vector[2] /= length;
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perlin_matches_vanilla_reference_samples() {
        let source = Perlin::new(
            PerlinType::Perlin,
            4,
            0.03,
            2.5,
            -0.2,
            2.0,
            2.0,
            123_456_789,
        );
        for ((x, y), expected) in [
            ((0.0, 0.0), -0.200_000_003_f32),
            ((1.25, -3.5), -1.044_595_6_f32),
            ((3000.0, 675.0), -0.020_605_102_f32),
            ((-2.75, 999.125), -0.188_307_48_f32),
        ] {
            let actual = source.get2(x, y);
            assert!(
                (actual - expected).abs() <= 1.0e-6,
                "Perlin sample ({x}, {y}) was {actual}, expected {expected}"
            );
        }
    }
}
