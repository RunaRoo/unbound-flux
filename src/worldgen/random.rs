use anyhow::{bail, Result};
use serde_json::Value as JsonValue;
use std::{
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

/// Starbound's fixed seeds from `StaticRandom`.
const STATIC_SEED_32: u32 = 2_938_728_349;
const STATIC_SEED_64: u64 = 1_997_293_021_376_312_589;

const XXH32_PRIME1: u32 = 0x9E37_79B1;
const XXH32_PRIME2: u32 = 0x85EB_CA77;
const XXH32_PRIME3: u32 = 0xC2B2_AE3D;
const XXH32_PRIME4: u32 = 0x27D4_EB2F;
const XXH32_PRIME5: u32 = 0x1656_67B1;

const XXH64_PRIME1: u64 = 0x9E37_79B1_85EB_CA87;
const XXH64_PRIME2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const XXH64_PRIME3: u64 = 0x1656_67B1_9E37_79F9;
const XXH64_PRIME4: u64 = 0x85EB_CA77_C2B2_AE63;
const XXH64_PRIME5: u64 = 0x27D4_EB2F_1656_67C5;

/// Primitive argument representation used by Starbound's `xxHash*Push`.
/// Strings are pushed as their UTF-8 bytes with no terminator or length prefix.
#[derive(Debug, Clone, Copy)]
pub enum StaticPart<'a> {
    Bool(bool),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F32(f32),
    F64(f64),
    Str(&'a str),
    Bytes(&'a [u8]),
}

impl StaticPart<'_> {
    fn append(self, output: &mut Vec<u8>) {
        match self {
            Self::Bool(value) => output.push(u8::from(value)),
            Self::I32(value) => output.extend_from_slice(&value.to_le_bytes()),
            Self::U32(value) => output.extend_from_slice(&value.to_le_bytes()),
            Self::I64(value) => output.extend_from_slice(&value.to_le_bytes()),
            Self::U64(value) => output.extend_from_slice(&value.to_le_bytes()),
            Self::F32(value) => output.extend_from_slice(&value.to_le_bytes()),
            Self::F64(value) => output.extend_from_slice(&value.to_le_bytes()),
            Self::Str(value) => output.extend_from_slice(value.as_bytes()),
            Self::Bytes(value) => output.extend_from_slice(value),
        }
    }
}

pub fn static_hash32(parts: &[StaticPart<'_>]) -> u32 {
    let bytes = static_bytes(parts);
    xxh32(&bytes, STATIC_SEED_32)
}

pub fn static_hash64(parts: &[StaticPart<'_>]) -> u64 {
    let bytes = static_bytes(parts);
    xxh64(&bytes, STATIC_SEED_64)
}

/// Hash Lua utility callback arguments with Vanilla `XXHash64`'s default
/// zero seed. This is intentionally distinct from `staticRandom*`, whose
/// Vanilla uses Starbound's fixed static seed.
pub fn utility_hash64(parts: &[StaticPart<'_>]) -> u64 {
    let bytes = static_bytes(parts);
    xxh64(&bytes, 0)
}

pub fn utility_f64(parts: &[StaticPart<'_>]) -> f64 {
    (utility_hash64(parts) & 0x7fff_ffff_ffff_ffff) as f64 / 9_223_372_036_854_775_808.0
}

pub fn static_u32(parts: &[StaticPart<'_>]) -> u32 {
    static_hash32(parts)
}

pub fn static_u64(parts: &[StaticPart<'_>]) -> u64 {
    static_hash64(parts)
}

pub fn static_i32(parts: &[StaticPart<'_>]) -> i32 {
    static_u32(parts) as i32
}

pub fn static_i32_range(min: i32, max: i32, parts: &[StaticPart<'_>]) -> i32 {
    if max <= min {
        return min;
    }
    let width = (i64::from(max) - i64::from(min) + 1) as u64;
    let denom = u64::MAX / width;
    (static_u64(parts) / denom) as i32 + min
}

pub fn static_u32_range(min: u32, max: u32, parts: &[StaticPart<'_>]) -> u32 {
    if max <= min {
        return min;
    }
    let width = u64::from(max - min) + 1;
    let denom = u64::MAX / width;
    (static_u64(parts) / denom) as u32 + min
}

pub fn static_f32(parts: &[StaticPart<'_>]) -> f32 {
    (static_u32(parts) & 0x7fff_ffff) as f32 / 2_147_483_648.0
}

pub fn static_f32_range(min: f32, max: f32, parts: &[StaticPart<'_>]) -> f32 {
    static_f32(parts) * (max - min) + min
}

pub fn static_f64(parts: &[StaticPart<'_>]) -> f64 {
    (static_u64(parts) & 0x7fff_ffff_ffff_ffff) as f64 / 9_223_372_036_854_775_808.0
}

pub fn static_f64_range(min: f64, max: f64, parts: &[StaticPart<'_>]) -> f64 {
    static_f64(parts) * (max - min) + min
}

fn static_bytes(parts: &[StaticPart<'_>]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(parts.len() * 8);
    for part in parts {
        part.append(&mut bytes);
    }
    bytes
}

static PROCESS_RANDOM: OnceLock<Mutex<RandomSource>> = OnceLock::new();

/// Process-global entropy source matching the role of `Star::Random`. Dungeon
/// `RandomBrush` instances consume one signed 64-bit seed when their asset
/// definition is parsed, then use `staticRandomI32(seed, x, y)` while painting.
fn process_source() -> &'static Mutex<RandomSource> {
    PROCESS_RANDOM.get_or_init(|| {
        let time_seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let seed = time_seed
            ^ u64::from(crate::runtime::process_id()).rotate_left(17)
            ^ STATIC_SEED_64.rotate_left(31);
        Mutex::new(RandomSource::new(seed))
    })
}

pub fn process_u64() -> u64 {
    process_source()
        .lock()
        .expect("process random source lock poisoned")
        .u64()
}

pub fn process_i64() -> i64 {
    process_u64() as i64
}

pub fn process_f64() -> f64 {
    process_source()
        .lock()
        .expect("process random source lock poisoned")
        .f64()
}

pub fn process_nrand(stdev: f64, mean: f64) -> f64 {
    process_source()
        .lock()
        .expect("process random source lock poisoned")
        .nrand(stdev, mean)
}

pub fn process_index(length: usize) -> Option<usize> {
    if length == 0 {
        return None;
    }
    Some(
        process_source()
            .lock()
            .expect("process random source lock poisoned")
            .u64_range(0, length.saturating_sub(1) as u64) as usize,
    )
}

/// Vanilla's multiply-with-carry `RandomSource`.
#[derive(Debug, Clone)]
pub struct RandomSource {
    data: [u32; 256],
    carry: u32,
    index: u8,
}

impl RandomSource {
    pub fn new(seed: u64) -> Self {
        let mut output = Self {
            data: [0; 256],
            carry: (seed % 809_430_660) as u32,
            index: 255,
        };
        output.data[0] = seed as u32;
        output.data[1] = (seed >> 32) as u32;
        for index in 2..256 {
            output.data[index] = 69_069u32
                .wrapping_mul(output.data[index - 2])
                .wrapping_add(362_437);
        }
        for _ in 0..32 {
            output.gen32();
        }
        output
    }

    fn gen32(&mut self) -> u32 {
        self.index = self.index.wrapping_add(1);
        let index = usize::from(self.index);
        let value = 809_430_660u64
            .wrapping_mul(u64::from(self.data[index]))
            .wrapping_add(u64::from(self.carry));
        self.carry = (value >> 32) as u32;
        self.data[index] = value as u32;
        value as u32
    }

    pub fn u32(&mut self) -> u32 {
        self.gen32()
    }

    pub fn u64(&mut self) -> u64 {
        (u64::from(self.u32()) << 32) | u64::from(self.u32())
    }

    pub fn reseed(&mut self, seed: u64) {
        *self = Self::new(seed);
    }

    pub fn add_entropy(&mut self, mut seed: u64) {
        // Literal `RandomSource::addEntropy`: mix one value from the current
        // stream first, then xor the same recurrence into the existing state.
        seed ^= self.u64();
        self.carry = ((u64::from(self.carry) ^ seed) % 809_430_660) as u32;
        self.data[0] ^= seed as u32;
        self.data[1] ^= ((seed >> 32) as u32) ^ seed as u32;
        for index in 2..256 {
            self.data[index] ^= 69_069u32
                .wrapping_mul(self.data[index - 2])
                .wrapping_add(362_437);
        }
    }

    pub fn i32(&mut self) -> i32 {
        self.u32() as i32
    }

    pub fn i64(&mut self) -> i64 {
        self.u64() as i64
    }

    pub fn f32(&mut self) -> f32 {
        (self.u32() & 0x7fff_ffff) as f32 / 2_147_483_648.0
    }

    pub fn f64(&mut self) -> f64 {
        (self.u64() & 0x7fff_ffff_ffff_ffff) as f64 / 9_223_372_036_854_775_808.0
    }

    pub fn bool(&mut self) -> bool {
        self.u32().count_ones() % 2 == 1
    }

    pub fn nrand(&mut self, stdev: f64, mean: f64) -> f64 {
        // Literal Vanilla polar Box-Muller implementation.
        let (rand1, distance_squared) = loop {
            let rand1 = 2.0 * self.f64() - 1.0;
            let rand2 = 2.0 * self.f64() - 1.0;
            let distance_squared = rand1 * rand1 + rand2 * rand2;
            if distance_squared < 1.0 {
                break (rand1, distance_squared);
            }
        };
        let mapping = (-2.0 * distance_squared.ln() / distance_squared).sqrt();
        rand1 * mapping * stdev + mean
    }

    /// `RandomSource::randUInt(max)` for bounds a script chose. Vanilla divides
    /// by `max + 1`, which crashes the process at the largest value.
    pub fn vanilla_uint(&mut self, max: u64) -> anyhow::Result<u64> {
        let denom = u64::MAX.checked_div(max.wrapping_add(1))
            .ok_or_else(|| anyhow::anyhow!("RandomSource bound is too large"))?;
        Ok(self.u64() / denom)
    }

    pub fn u64_range(&mut self, min: u64, max: u64) -> u64 {
        assert!(max >= min, "maximum RandomSource bound must be >= minimum bound");
        let width = max - min;
        let denom = u64::MAX / (width + 1);
        self.u64() / denom + min
    }

    pub fn i64_range(&mut self, min: i64, max: i64) -> i64 {
        assert!(max >= min, "maximum RandomSource bound must be >= minimum bound");
        self.u64_range(0, (max - min) as u64) as i64 + min
    }

    pub fn f32_range(&mut self, min: f32, max: f32) -> f32 {
        self.f32() * (max - min) + min
    }

    pub fn f64_range(&mut self, min: f64, max: f64) -> f64 {
        self.f64() * (max - min) + min
    }

    pub fn shuffle<T>(&mut self, values: &mut [T]) {
        if values.len() < 2 {
            return;
        }
        for index in (1..values.len()).rev() {
            let selected = self.u64_range(0, index as u64) as usize;
            values.swap(index, selected);
        }
    }
}

/// Generator-local stable hash retained for persistence fingerprints and
/// Flux-only systems. VanillaCompat selection uses the `static_*` functions.
const HASH_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const HASH_PRIME: u64 = 0x0000_0100_0000_01b3;

pub fn stable_hash(parts: &[SeedPart<'_>]) -> u64 {
    let mut state = HASH_OFFSET;
    for part in parts {
        match part {
            SeedPart::U64(value) => push(&mut state, &value.to_le_bytes()),
            SeedPart::I64(value) => push(&mut state, &value.to_le_bytes()),
            SeedPart::Str(value) => {
                push(&mut state, &(value.len() as u64).to_le_bytes());
                push(&mut state, value.as_bytes());
            }
            SeedPart::Bytes(value) => {
                push(&mut state, &(value.len() as u64).to_le_bytes());
                push(&mut state, value);
            }
        }
        state ^= 0xff;
        state = state.wrapping_mul(HASH_PRIME);
    }
    avalanche(state)
}

fn push(state: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *state ^= u64::from(*byte);
        *state = state.wrapping_mul(HASH_PRIME);
    }
}

fn avalanche(mut value: u64) -> u64 {
    value ^= value >> 30;
    value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

#[derive(Debug, Clone, Copy)]
pub enum SeedPart<'a> {
    U64(u64),
    I64(i64),
    Str(&'a str),
    Bytes(&'a [u8]),
}

pub fn derived_seed(root: u64, label: &str) -> u64 {
    static_u64(&[StaticPart::U64(root), StaticPart::Str(label)])
}

pub fn unit_f64(seed: u64, label: &str) -> f64 {
    static_f64(&[StaticPart::U64(seed), StaticPart::Str(label)])
}

pub fn range_f32(seed: u64, label: &str, range: [f32; 2]) -> f32 {
    static_f32_range(
        range[0],
        range[1],
        &[StaticPart::U64(seed), StaticPart::Str(label)],
    )
}

pub fn range_u32(seed: u64, label: &str, range: [u32; 2]) -> u32 {
    static_u32_range(
        range[0],
        range[1],
        &[StaticPart::U64(seed), StaticPart::Str(label)],
    )
}

pub fn choose_index(seed: u64, label: &str, len: usize) -> Result<usize> {
    if len == 0 {
        bail!("cannot choose from an empty generation list for '{label}'");
    }
    Ok(static_i32_range(
        0,
        len.saturating_sub(1) as i32,
        &[StaticPart::U64(seed), StaticPart::Str(label)],
    ) as usize)
}

pub fn choose_string(values: &[JsonValue], seed: u64, label: &str) -> Result<String> {
    let index = choose_index(seed, label, values.len())?;
    let value = values[index]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("generation choice '{label}' entry {index} must be a string"))?
        .trim();
    if value.is_empty() {
        bail!("generation choice '{label}' entry {index} cannot be empty");
    }
    Ok(value.to_owned())
}

pub fn deterministic_shuffle<T>(values: &mut [T], seed: u64, label: &str) {
    if values.len() < 2 {
        return;
    }
    // `std::random_shuffle` asks the callback for a value in [0, max).
    let mut mix = 0i32;
    for max in (2..=values.len()).rev() {
        mix += 1;
        let selected = static_u32_range(
            0,
            (max - 1) as u32,
            &[
                StaticPart::I32(mix),
                StaticPart::U64(seed),
                StaticPart::Str(label),
            ],
        ) as usize;
        values.swap(max - 1, selected.min(max - 1));
    }
}

pub fn hash_coordinate(seed: u64, x: i32, y: i32, label: &str) -> u64 {
    static_u64(&[
        StaticPart::U64(seed),
        StaticPart::I32(x),
        StaticPart::I32(y),
        StaticPart::Str(label),
    ])
}

fn read_u32(input: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(input[offset..offset + 4].try_into().expect("four bytes"))
}

fn read_u64(input: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(input[offset..offset + 8].try_into().expect("eight bytes"))
}

fn xxh32_round(accumulator: u32, input: u32) -> u32 {
    accumulator
        .wrapping_add(input.wrapping_mul(XXH32_PRIME2))
        .rotate_left(13)
        .wrapping_mul(XXH32_PRIME1)
}

pub(crate) fn xxh32(input: &[u8], seed: u32) -> u32 {
    let mut offset = 0usize;
    let mut hash;
    if input.len() >= 16 {
        let mut v1 = seed.wrapping_add(XXH32_PRIME1).wrapping_add(XXH32_PRIME2);
        let mut v2 = seed.wrapping_add(XXH32_PRIME2);
        let mut v3 = seed;
        let mut v4 = seed.wrapping_sub(XXH32_PRIME1);
        while offset + 16 <= input.len() {
            v1 = xxh32_round(v1, read_u32(input, offset));
            v2 = xxh32_round(v2, read_u32(input, offset + 4));
            v3 = xxh32_round(v3, read_u32(input, offset + 8));
            v4 = xxh32_round(v4, read_u32(input, offset + 12));
            offset += 16;
        }
        hash = v1
            .rotate_left(1)
            .wrapping_add(v2.rotate_left(7))
            .wrapping_add(v3.rotate_left(12))
            .wrapping_add(v4.rotate_left(18));
    } else {
        hash = seed.wrapping_add(XXH32_PRIME5);
    }
    hash = hash.wrapping_add(input.len() as u32);
    while offset + 4 <= input.len() {
        hash = hash
            .wrapping_add(read_u32(input, offset).wrapping_mul(XXH32_PRIME3))
            .rotate_left(17)
            .wrapping_mul(XXH32_PRIME4);
        offset += 4;
    }
    while offset < input.len() {
        hash = hash
            .wrapping_add(u32::from(input[offset]).wrapping_mul(XXH32_PRIME5))
            .rotate_left(11)
            .wrapping_mul(XXH32_PRIME1);
        offset += 1;
    }
    hash ^= hash >> 15;
    hash = hash.wrapping_mul(XXH32_PRIME2);
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(XXH32_PRIME3);
    hash ^ (hash >> 16)
}

fn xxh64_round(accumulator: u64, input: u64) -> u64 {
    accumulator
        .wrapping_add(input.wrapping_mul(XXH64_PRIME2))
        .rotate_left(31)
        .wrapping_mul(XXH64_PRIME1)
}

fn xxh64_merge_round(accumulator: u64, value: u64) -> u64 {
    (accumulator ^ xxh64_round(0, value))
        .wrapping_mul(XXH64_PRIME1)
        .wrapping_add(XXH64_PRIME4)
}

fn xxh64(input: &[u8], seed: u64) -> u64 {
    let mut offset = 0usize;
    let mut hash;
    if input.len() >= 32 {
        let mut v1 = seed.wrapping_add(XXH64_PRIME1).wrapping_add(XXH64_PRIME2);
        let mut v2 = seed.wrapping_add(XXH64_PRIME2);
        let mut v3 = seed;
        let mut v4 = seed.wrapping_sub(XXH64_PRIME1);
        while offset + 32 <= input.len() {
            v1 = xxh64_round(v1, read_u64(input, offset));
            v2 = xxh64_round(v2, read_u64(input, offset + 8));
            v3 = xxh64_round(v3, read_u64(input, offset + 16));
            v4 = xxh64_round(v4, read_u64(input, offset + 24));
            offset += 32;
        }
        hash = v1
            .rotate_left(1)
            .wrapping_add(v2.rotate_left(7))
            .wrapping_add(v3.rotate_left(12))
            .wrapping_add(v4.rotate_left(18));
        hash = xxh64_merge_round(hash, v1);
        hash = xxh64_merge_round(hash, v2);
        hash = xxh64_merge_round(hash, v3);
        hash = xxh64_merge_round(hash, v4);
    } else {
        hash = seed.wrapping_add(XXH64_PRIME5);
    }
    hash = hash.wrapping_add(input.len() as u64);
    while offset + 8 <= input.len() {
        let lane = xxh64_round(0, read_u64(input, offset));
        hash ^= lane;
        hash = hash
            .rotate_left(27)
            .wrapping_mul(XXH64_PRIME1)
            .wrapping_add(XXH64_PRIME4);
        offset += 8;
    }
    if offset + 4 <= input.len() {
        hash ^= u64::from(read_u32(input, offset)).wrapping_mul(XXH64_PRIME1);
        hash = hash
            .rotate_left(23)
            .wrapping_mul(XXH64_PRIME2)
            .wrapping_add(XXH64_PRIME3);
        offset += 4;
    }
    while offset < input.len() {
        hash ^= u64::from(input[offset]).wrapping_mul(XXH64_PRIME5);
        hash = hash.rotate_left(11).wrapping_mul(XXH64_PRIME1);
        offset += 1;
    }
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(XXH64_PRIME2);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(XXH64_PRIME3);
    hash ^ (hash >> 32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ani_static_random_vectors() {
        let seed = 4_704_108_147_901_732_113u64;
        assert_eq!(
            static_u64(&[StaticPart::U64(seed), StaticPart::Str("SurfaceBiomeSeed")]),
            17_791_631_547_699_573_148
        );
        assert_eq!(
            static_u64(&[StaticPart::U64(seed), StaticPart::Str("SkySeed")]),
            18_288_002_442_672_432_728
        );
    }

    #[test]
    fn random_source_is_repeatable() {
        let mut a = RandomSource::new(42);
        let mut b = RandomSource::new(42);
        for _ in 0..1024 {
            assert_eq!(a.u32(), b.u32());
        }
    }

    #[test]
    fn random_source_matches_vanilla_reference_vector() {
        let mut source = RandomSource::new(4_704_108_147_901_732_113);
        assert_eq!(
            (0..8).map(|_| source.u32()).collect::<Vec<_>>(),
            vec![
                2_460_123_494,
                57_787_403,
                1_235_100_172,
                1_446_304_747,
                2_648_621_579,
                2_874_228_032,
                2_498_323_274,
                2_990_631_473,
            ]
        );
    }

    #[test]
    fn zero_width_range_still_consumes_vanilla_random_state() {
        let mut source = RandomSource::new(42);
        assert_eq!(source.u64_range(0, 0), 0);
        let mut reference = RandomSource::new(42);
        let _ = reference.u32();
        let _ = reference.u32(); // Vanilla randUInt always consumes randu64.
        assert_eq!(source.u32(), reference.u32());
    }
}
