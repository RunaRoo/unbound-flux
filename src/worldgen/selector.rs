use super::{perlin::{Perlin, PerlinType}, random::{self, RandomSource, StaticPart}, TerrainDatabase};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value as JsonValue};
use std::{
    f32::consts::{FRAC_PI_2, TAU},
    sync::{Mutex, Arc},
};

const MAX_SELECTOR_DEPTH: usize = 64;

#[derive(Debug, Clone, Copy)]
pub struct TerrainSelectorParameters {
    pub world_width: u32,
    pub base_height: f32,
    pub seed: u64,
    pub commonality: f32,
}

#[derive(Clone)]
pub struct CompiledTerrainSelector {
    root: Arc<SelectorNode>,
    store: Arc<JsonValue>,
}

impl CompiledTerrainSelector {
    pub fn sample(&self, x: i32, y: i32) -> f32 {
        self.root.sample(x, y)
    }

    pub fn store(&self) -> &JsonValue {
        self.store.as_ref()
    }
}

pub struct TerrainSelectorFactory<'a> {
    database: &'a TerrainDatabase,
}

impl<'a> TerrainSelectorFactory<'a> {
    pub fn new(database: &'a TerrainDatabase) -> Self {
        Self { database }
    }

    pub fn compile_named(
        &self,
        name: &str,
        parameters: TerrainSelectorParameters,
    ) -> Result<CompiledTerrainSelector> {
        let definition = self
            .database
            .get(name)
            .with_context(|| format!("unknown terrain selector '{name}'"))?;
        let root = self.compile_type(
            &definition.selector_type,
            &definition.config,
            parameters,
            0,
            &definition.asset_path,
        )?;
        let store = json!({
            "type": definition.selector_type,
            "config": definition.config,
            "parameters": {
                "worldWidth": parameters.world_width,
                "baseHeight": parameters.base_height,
                "seed": parameters.seed,
                "commonality": parameters.commonality
            }
        });
        Ok(CompiledTerrainSelector { root, store: Arc::new(store) })
    }

    fn compile_type(
        &self,
        selector_type: &str,
        config: &JsonValue,
        parameters: TerrainSelectorParameters,
        depth: usize,
        path: &str,
    ) -> Result<Arc<SelectorNode>> {
        if depth >= MAX_SELECTOR_DEPTH {
            bail!("terrain selector nesting exceeds {MAX_SELECTOR_DEPTH} at {path}");
        }
        let object = config
            .as_object()
            .with_context(|| format!("terrain selector {path} must be an object"))?;
        let normalized = selector_type.trim().to_ascii_lowercase();
        let node = match normalized.as_str() {
            "constant" => SelectorNode::Constant(number(object.get("value"), &format!("{path}.value"))?),
            "flatsurface" => SelectorNode::FlatSurface {
                surface_level: parameters.base_height,
                adjustment: number_or(object.get("adjustment"), 0.0, &format!("{path}.adjustment"))?,
                flip: if object.get("flip").and_then(JsonValue::as_bool).unwrap_or(false) {
                    -1.0
                } else {
                    1.0
                },
            },
            "perlin" => SelectorNode::Perlin {
                field: NoiseField::from_selector(config, parameters.seed, parameters.world_width, path)?,
                x_influence: number_or(object.get("xInfluence"), 1.0, &format!("{path}.xInfluence"))?,
                y_influence: number_or(object.get("yInfluence"), 1.0, &format!("{path}.yInfluence"))?,
            },
            "ridgeblocks" => {
                let mut random_source = RandomSource::new(parameters.seed);
                let frequency = number(object.get("frequency"), &format!("{path}.frequency"))?;
                let amplitude = number(object.get("amplitude"), &format!("{path}.amplitude"))?;
                SelectorNode::RidgeBlocks {
                    commonality: parameters.commonality,
                    ridge_a: NoiseField::new(NoiseKind::Ridged, 2.0, frequency, amplitude, 0.0, 2.0, 2.0, random_source.u64(), parameters.world_width),
                    ridge_b: NoiseField::new(NoiseKind::Ridged, 2.0, frequency, amplitude, 0.0, 2.0, 2.0, random_source.u64(), parameters.world_width),
                    displacement: NoiseField::new(
                        NoiseKind::Standard,
                        1.0,
                        number(object.get("noiseFrequency"), &format!("{path}.noiseFrequency"))?,
                        number(object.get("noiseAmplitude"), &format!("{path}.noiseAmplitude"))?,
                        0.0,
                        1.0,
                        2.0,
                        random_source.u64(),
                        parameters.world_width,
                    ),
                    bias: number(object.get("bias"), &format!("{path}.bias"))?,
                }
            },
            "max" | "minmax" => {
                let values = object
                    .get("sources")
                    .and_then(JsonValue::as_array)
                    .with_context(|| format!("{path}.sources must be an array"))?;
                let mut sources = Vec::with_capacity(values.len());
                for (index, value) in values.iter().enumerate() {
                    let source_type = value
                        .get("type")
                        .and_then(JsonValue::as_str)
                        .with_context(|| format!("{path}.sources[{index}].type must be a string"))?;
                    let seed_bias = value.get("seedBias").and_then(JsonValue::as_u64).unwrap_or(0);
                    let mut source_parameters = parameters;
                    source_parameters.seed = source_parameters.seed.wrapping_add(seed_bias);
                    sources.push(self.compile_type(
                        source_type,
                        value,
                        source_parameters,
                        depth + 1,
                        &format!("{path}.sources[{index}]"),
                    )?);
                }
                if normalized == "max" {
                    SelectorNode::Max(sources.into())
                } else {
                    SelectorNode::MinMax(sources.into())
                }
            }
            "mix" => SelectorNode::Mix {
                mix: self.compile_child(object.get("mixSource"), parameters, depth, path, "mixSource", false)?,
                a: self.compile_child(object.get("aSource"), parameters, depth, path, "aSource", false)?,
                b: self.compile_child(object.get("bSource"), parameters, depth, path, "bSource", false)?,
            },
            "rotate" => SelectorNode::Rotate {
                rotation: number(object.get("rotation"), &format!("{path}.rotation"))?,
                // Vanilla performs integer division before constructing Vec2F.
                center_x: (parameters.world_width / 2) as f32,
                source: self.compile_child(object.get("source"), parameters, depth, path, "source", false)?,
            },
            "displacement" => {
                let y_clamp = object
                    .get("yClamp")
                    .map(|value| pair(value, &format!("{path}.yClamp")))
                    .transpose()?;
                SelectorNode::Displacement {
                    x_field: { let mut source = RandomSource::new(parameters.seed); NoiseField::from_prefix(config, "x", source.u64(), parameters.world_width, path)? },
                    y_field: { let mut source = RandomSource::new(parameters.seed); let _ = source.u64(); NoiseField::from_prefix(config, "y", source.u64(), parameters.world_width, path)? },
                    x_x_influence: number_or(object.get("xXInfluence"), 1.0, &format!("{path}.xXInfluence"))?,
                    x_y_influence: number_or(object.get("xYInfluence"), 1.0, &format!("{path}.xYInfluence"))?,
                    y_x_influence: number_or(object.get("yXInfluence"), 1.0, &format!("{path}.yXInfluence"))?,
                    y_y_influence: number_or(object.get("yYInfluence"), 1.0, &format!("{path}.yYInfluence"))?,
                    y_clamp,
                    y_clamp_smoothing: number_or(
                        object.get("yClampSmoothing"),
                        0.0,
                        &format!("{path}.yClampSmoothing"),
                    )?,
                    source: self.compile_child(object.get("source"), parameters, depth, path, "source", false)?,
                }
            }
            "cache" => {
                let requested = object
                    .get("lruCacheSize")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(20_000);
                let capacity = usize::try_from(requested)
                    .with_context(|| format!("{path}.lruCacheSize does not fit usize"))?;
                SelectorNode::Cache {
                    source: self.compile_child(
                        object.get("source"),
                        parameters,
                        depth,
                        path,
                        "source",
                        true,
                    )?,
                    cache: PerThread::new(|| CoordinateCache::new(capacity)),
                }
            },
            "islandsurface" => SelectorNode::IslandSurface {
                base_height: parameters.base_height,
                world_width: parameters.world_width,
                elevation: number(object.get("islandElevation"), &format!("{path}.islandElevation"))?,
                taper_point: number(object.get("islandTaperPoint"), &format!("{path}.islandTaperPoint"))?,
                height: NoiseField::from_object(
                    object.get("islandHeight"),
                    random::static_u64(&[StaticPart::U64(parameters.seed), StaticPart::F32(parameters.base_height), StaticPart::Str("islandHeight")]),
                    parameters.world_width,
                    &format!("{path}.islandHeight"),
                )?,
                depth: NoiseField::from_object(
                    object.get("islandDepth"),
                    random::static_u64(&[StaticPart::U64(parameters.seed), StaticPart::F32(parameters.base_height), StaticPart::Str("islandDepth")]),
                    parameters.world_width,
                    &format!("{path}.islandDepth"),
                )?,
                decision: NoiseField::from_object(
                    object.get("islandDecision"),
                    random::static_u64(&[StaticPart::U64(parameters.seed), StaticPart::F32(parameters.base_height), StaticPart::Str("islandDecision")]),
                    parameters.world_width,
                    &format!("{path}.islandDecision"),
                )?,
            },
            "wormcave" => {
                let config = WormConfig::parse(config, parameters, path)?;
                let cache = PerThread::new(|| SectorCache::new(config.cache_size));
                SelectorNode::WormCave { config, cache }
            },
            "karstcave" => {
                let config = KarstConfig::parse(config, parameters, path)?;
                let sector_cache = PerThread::new(|| SectorCache::new(config.sector_cache_size));
                let layer_cache = Mutex::new(KarstLayerCache::new(config.layer_cache_size));
                SelectorNode::KarstCave {
                    config,
                    sector_cache,
                    layer_cache,
                }
            },
            other => bail!("unsupported terrain selector type '{other}' at {path}"),
        };
        Ok(Arc::new(node))
    }

    fn compile_child(
        &self,
        child: Option<&JsonValue>,
        parameters: TerrainSelectorParameters,
        depth: usize,
        path: &str,
        name: &str,
        apply_seed_bias: bool,
    ) -> Result<Arc<SelectorNode>> {
        let child = child.with_context(|| format!("{path}.{name} is required"))?;
        let child_type = child
            .get("type")
            .and_then(JsonValue::as_str)
            .with_context(|| format!("{path}.{name}.type must be a string"))?;
        let mut child_parameters = parameters;
        if apply_seed_bias {
            let seed_bias = child.get("seedBias").and_then(JsonValue::as_u64).unwrap_or(0);
            child_parameters.seed = child_parameters.seed.wrapping_add(seed_bias);
        }
        self.compile_type(
            child_type,
            child,
            child_parameters,
            depth + 1,
            &format!("{path}.{name}"),
        )
    }
}

enum SelectorNode {
    Constant(f32),
    FlatSurface {
        surface_level: f32,
        adjustment: f32,
        flip: f32,
    },
    Perlin {
        field: NoiseField,
        x_influence: f32,
        y_influence: f32,
    },
    RidgeBlocks {
        commonality: f32,
        ridge_a: NoiseField,
        ridge_b: NoiseField,
        displacement: NoiseField,
        bias: f32,
    },
    Max(Arc<[Arc<SelectorNode>]>),
    MinMax(Arc<[Arc<SelectorNode>]>),
    Mix {
        mix: Arc<SelectorNode>,
        a: Arc<SelectorNode>,
        b: Arc<SelectorNode>,
    },
    Rotate {
        rotation: f32,
        center_x: f32,
        source: Arc<SelectorNode>,
    },
    Displacement {
        x_field: NoiseField,
        y_field: NoiseField,
        x_x_influence: f32,
        x_y_influence: f32,
        y_x_influence: f32,
        y_y_influence: f32,
        y_clamp: Option<[f32; 2]>,
        y_clamp_smoothing: f32,
        source: Arc<SelectorNode>,
    },
    Cache {
        source: Arc<SelectorNode>,
        cache: PerThread<CoordinateCache>,
    },
    IslandSurface {
        base_height: f32,
        world_width: u32,
        elevation: f32,
        taper_point: f32,
        height: NoiseField,
        depth: NoiseField,
        decision: NoiseField,
    },
    WormCave {
        config: WormConfig,
        cache: PerThread<SectorCache>,
    },
    KarstCave {
        config: KarstConfig,
        sector_cache: PerThread<SectorCache>,
        layer_cache: Mutex<KarstLayerCache>,
    },
}

impl SelectorNode {
    fn sample(&self, x: i32, y: i32) -> f32 {
        match self {
            Self::Constant(value) => *value,
            Self::FlatSurface {
                surface_level,
                adjustment,
                flip,
            } => flip * (surface_level - (y as f32 - adjustment)),
            Self::Perlin {
                field,
                x_influence,
                y_influence,
            } => field.sample(x as f32 * x_influence, y as f32 * y_influence),
            Self::RidgeBlocks {
                commonality,
                ridge_a,
                ridge_b,
                displacement,
                bias,
            } => {
                if *commonality <= 0.0 {
                    0.0
                } else {
                    // Vanilla's compound assignment converts each displacement back
                    // to int immediately. The second sample therefore consumes
                    // the already-displaced integer x.
                    let displaced_x = (x as f32 + displacement.sample(x as f32, y as f32)) as i32;
                    let displaced_y = (y as f32
                        + displacement.sample(y as f32, displaced_x as f32)) as i32;
                    (ridge_a.sample(displaced_x as f32, displaced_y as f32)
                        - ridge_b.sample(displaced_x as f32, displaced_y as f32))
                        * commonality
                        + bias
                }
            }
            Self::Max(sources) => sources
                .iter()
                .map(|source| source.sample(x, y))
                .fold(f32::MIN, f32::max),
            Self::MinMax(sources) => {
                let mut value: f32 = 0.0;
                for source in sources.iter() {
                    let candidate = source.sample(x, y);
                    if value > 0.0 || candidate > 0.0 {
                        value = value.max(candidate);
                    } else {
                        value = value.min(candidate);
                    }
                }
                value
            }
            Self::Mix { mix, a, b } => {
                let factor = mix.sample(x, y).clamp(-1.0, 1.0);
                if factor == -1.0 {
                    return a.sample(x, y);
                }
                if factor == 1.0 {
                    return b.sample(x, y);
                }
                let left = a.sample(x, y);
                let right = b.sample(x, y);
                left + (right - left) * (factor * 0.5 + 0.5)
            }
            Self::Rotate {
                rotation,
                center_x,
                source,
            } => {
                let dx = x as f32 - center_x;
                let dy = y as f32;
                let (sin, cos) = rotation.sin_cos();
                let rotated_x = dx * cos - dy * sin + center_x;
                let rotated_y = dx * sin + dy * cos;
                source.sample(rotated_x as i32, rotated_y as i32)
            }
            Self::Displacement {
                x_field,
                y_field,
                x_x_influence,
                x_y_influence,
                y_x_influence,
                y_y_influence,
                y_clamp,
                y_clamp_smoothing,
                source,
            } => {
                let displaced_x = x as f32
                    + x_field.sample(x as f32 * x_x_influence, y as f32 * x_y_influence);
                let raw_y = y_field.sample(x as f32 * y_x_influence, y as f32 * y_y_influence);
                let displaced_y = y as f32
                    + clamp_smoothed(raw_y, *y_clamp, *y_clamp_smoothing);
                source.sample(displaced_x as i32, displaced_y as i32)
            }
            Self::Cache { source, cache } => {
                // The lock is not held while the source is sampled.
                if let Some(value) = cache.with(|cache| cache.get((x, y))) { return value; }
                let value = source.sample(x, y);
                cache.with(|cache| cache.insert((x, y), value));
                value
            }
            Self::IslandSurface {
                base_height,
                world_width,
                elevation,
                taper_point,
                height,
                depth,
                decision,
            } => {
                let angle = TAU * x as f32 / *world_width as f32;
                let radius = *world_width as f32 / TAU;
                let noise_x = angle.cos() * radius;
                let noise_y = angle.sin() * radius;
                let choice = decision.sample(noise_x, noise_y);
                let (top, bottom) = if choice > 0.0 {
                    let taper = if choice < *taper_point {
                        (FRAC_PI_2 * choice / taper_point).sin()
                    } else {
                        1.0
                    };
                    (
                        elevation + base_height + taper * height.sample(noise_x, noise_y),
                        elevation + base_height - taper * depth.sample(noise_x, noise_y),
                    )
                } else {
                    (*base_height, *base_height)
                };
                (top - bottom) * 0.5 - (((top + bottom) * 0.5) - y as f32).abs()
            }
            Self::WormCave { config, cache } => {
                sample_cached_sector(cache, config.sector_size, x, y, |origin| {
                    config.generate_sector(origin)
                })
            }
            Self::KarstCave {
                config,
                sector_cache,
                layer_cache,
            } => {
                sample_cached_sector(sector_cache, config.sector_size, x, y, |origin| {
                    config.generate_sector(origin, layer_cache)
                })
            }
        }
    }
}

fn sample_cached_sector<F>(
    cache: &PerThread<SectorCache>,
    sector_size: i32,
    x: i32,
    y: i32,
    build: F,
) -> f32
where
    F: FnOnce((i32, i32)) -> SectorValues,
{
    let origin = (
        x - x.rem_euclid(sector_size),
        y - y.rem_euclid(sector_size),
    );
    cache.with(|cache| cache.get_or_insert(origin, || build(origin), |values| values.sample(x, y)))
}

#[derive(Clone)]
struct NoiseField {
    perlin: Perlin,
}

#[derive(Clone)]
struct NoiseConfig {
    kind: NoiseKind,
    octaves: f32,
    frequency: f32,
    amplitude: f32,
    bias: f32,
    alpha: f32,
    beta: f32,
}

#[derive(Clone, Copy)]
enum NoiseKind {
    Standard,
    Billow,
    Ridged,
}

impl NoiseKind {
    fn perlin_type(self) -> PerlinType {
        match self {
            Self::Standard => PerlinType::Perlin,
            Self::Billow => PerlinType::Billow,
            Self::Ridged => PerlinType::RidgedMulti,
        }
    }
}

impl NoiseField {
    #[allow(clippy::too_many_arguments)]
    fn new(
        kind: NoiseKind,
        octaves: f32,
        frequency: f32,
        amplitude: f32,
        bias: f32,
        alpha: f32,
        beta: f32,
        seed: u64,
        _world_width: u32,
    ) -> Self {
        Self {
            perlin: Perlin::new(
                kind.perlin_type(),
                octaves.max(0.0) as usize,
                frequency,
                amplitude,
                bias,
                alpha,
                beta,
                seed,
            ),
        }
    }

    fn from_selector(
        config: &JsonValue,
        seed: u64,
        world_width: u32,
        path: &str,
    ) -> Result<Self> {
        let object = config
            .as_object()
            .with_context(|| format!("{path} must be an object"))?;
        let kind = parse_noise_kind(
            object
                .get("function")
                .and_then(JsonValue::as_str)
                .with_context(|| format!("{path}.function must be a string"))?,
        )?;
        let mut source = RandomSource::new(seed);
        Ok(Self::new(
            kind,
            number(object.get("octaves"), &format!("{path}.octaves"))?,
            number(object.get("freq"), &format!("{path}.freq"))?,
            number(object.get("amp"), &format!("{path}.amp"))?,
            number_or(object.get("bias"), 0.0, &format!("{path}.bias"))?,
            number_or(object.get("alpha"), 2.0, &format!("{path}.alpha"))?,
            number_or(object.get("beta"), 2.0, &format!("{path}.beta"))?,
            source.u64(),
            world_width,
        ))
    }

    fn from_prefix(
        config: &JsonValue,
        prefix: &str,
        perlin_seed: u64,
        world_width: u32,
        path: &str,
    ) -> Result<Self> {
        let object = config
            .as_object()
            .with_context(|| format!("{path} must be an object"))?;
        let key = |suffix: &str| format!("{prefix}{suffix}");
        let type_key = key("Type");
        let octaves_key = key("Octaves");
        let freq_key = key("Freq");
        let amp_key = key("Amp");
        let bias_key = key("Bias");
        let alpha_key = key("Alpha");
        let beta_key = key("Beta");
        Ok(Self::new(
            parse_noise_kind(
                object
                    .get(&type_key)
                    .and_then(JsonValue::as_str)
                    .with_context(|| format!("{path}.{type_key} must be a string"))?,
            )?,
            number(object.get(&octaves_key), &format!("{path}.{octaves_key}"))?,
            number(object.get(&freq_key), &format!("{path}.{freq_key}"))?,
            number(object.get(&amp_key), &format!("{path}.{amp_key}"))?,
            number_or(object.get(&bias_key), 0.0, &format!("{path}.{bias_key}"))?,
            number_or(object.get(&alpha_key), 2.0, &format!("{path}.{alpha_key}"))?,
            number_or(object.get(&beta_key), 2.0, &format!("{path}.{beta_key}"))?,
            perlin_seed,
            world_width,
        ))
    }

    fn from_object(
        value: Option<&JsonValue>,
        seed: u64,
        world_width: u32,
        path: &str,
    ) -> Result<Self> {
        Ok(NoiseConfig::parse(
            value.with_context(|| format!("{path} is required"))?,
            path,
        )?
        .instantiate(seed, world_width))
    }

    fn sample(&self, x: f32, y: f32) -> f32 {
        self.perlin.get2(x, y)
    }

    #[allow(dead_code)]
    fn sample1(&self, x: f32) -> f32 {
        self.perlin.get1(x)
    }

    #[allow(dead_code)]
    fn sample3(&self, x: f32, y: f32, z: f32) -> f32 {
        self.perlin.get3(x, y, z)
    }
}

impl NoiseConfig {
    fn parse(value: &JsonValue, path: &str) -> Result<Self> {
        let object = value
            .as_object()
            .with_context(|| format!("{path} must be an object"))?;
        Ok(Self {
            kind: parse_noise_kind(
                object
                    .get("type")
                    .and_then(JsonValue::as_str)
                    .with_context(|| format!("{path}.type must be a string"))?,
            )?,
            octaves: number(object.get("octaves"), &format!("{path}.octaves"))?,
            frequency: number(object.get("frequency"), &format!("{path}.frequency"))?,
            amplitude: number(object.get("amplitude"), &format!("{path}.amplitude"))?,
            bias: number_or(object.get("bias"), 0.0, &format!("{path}.bias"))?,
            alpha: number_or(object.get("alpha"), 2.0, &format!("{path}.alpha"))?,
            beta: number_or(object.get("beta"), 2.0, &format!("{path}.beta"))?,
        })
    }

    fn instantiate(&self, seed: u64, world_width: u32) -> NoiseField {
        NoiseField::new(
            self.kind,
            self.octaves,
            self.frequency,
            self.amplitude,
            self.bias,
            self.alpha,
            self.beta,
            seed,
            world_width,
        )
    }
}

fn parse_noise_kind(value: &str) -> Result<NoiseKind> {
    match PerlinType::parse(value)? {
        PerlinType::Perlin => Ok(NoiseKind::Standard),
        PerlinType::Billow => Ok(NoiseKind::Billow),
        PerlinType::RidgedMulti => Ok(NoiseKind::Ridged),
    }
}

fn lerp(a: f32, b: f32, factor: f32) -> f32 {
    a + (b - a) * factor
}

fn clamp_smoothed(value: f32, range: Option<[f32; 2]>, smoothing: f32) -> f32 {
    let Some(range) = range else {
        return value;
    };
    if smoothing == 0.0 {
        return value.clamp(range[0], range[1]);
    }
    [
        value - smoothing,
        value - smoothing * 0.5,
        value,
        value + smoothing * 0.5,
        value + smoothing,
    ]
    .into_iter()
    .map(|candidate| candidate.clamp(range[0], range[1]))
    .sum::<f32>()
        * 0.2
}

#[derive(Clone)]
struct WormConfig {
    sector_size: i32,
    sector_radius: i32,
    worms_per_sector: [f32; 2],
    worm_size: [f32; 2],
    worm_length: [f32; 2],
    taper_distance: f32,
    angle: [f32; 2],
    turn_chance: f32,
    turn_rate: f32,
    speed: f32,
    commonality: f32,
    seed: u64,
    cache_size: usize,
}

#[derive(Clone, Copy)]
struct WormState {
    x: f32,
    y: f32,
    angle: f32,
    goal_angle: f32,
    size: f32,
    length: f32,
    goal_length: f32,
}

impl WormConfig {
    fn parse(config: &JsonValue, parameters: TerrainSelectorParameters, path: &str) -> Result<Self> {
        let object = config
            .as_object()
            .with_context(|| format!("{path} must be an object"))?;
        let sector_size = integer_or(object.get("sectorSize"), 64, &format!("{path}.sectorSize"))?;
        if sector_size <= 0 {
            bail!("{path}.sectorSize must be positive");
        }
        let cache_size = usize::try_from(
            object.get("lruCacheSize").and_then(JsonValue::as_u64).unwrap_or(16),
        )
        .with_context(|| format!("{path}.lruCacheSize does not fit usize"))?;
        Ok(Self {
            sector_size,
            sector_radius: integer(object.get("sectorRadius"), &format!("{path}.sectorRadius"))?,
            worms_per_sector: pair(
                required_json(object.get("numberOfWormsPerSectorRange"), &format!("{path}.numberOfWormsPerSectorRange"))?,
                &format!("{path}.numberOfWormsPerSectorRange"),
            )?,
            worm_size: pair(
                required_json(object.get("wormSizeRange"), &format!("{path}.wormSizeRange"))?,
                &format!("{path}.wormSizeRange"),
            )?,
            worm_length: pair(
                required_json(object.get("wormLengthRange"), &format!("{path}.wormLengthRange"))?,
                &format!("{path}.wormLengthRange"),
            )?,
            taper_distance: number(object.get("wormTaperDistance"), &format!("{path}.wormTaperDistance"))?,
            angle: pair(
                required_json(object.get("wormAngleRange"), &format!("{path}.wormAngleRange"))?,
                &format!("{path}.wormAngleRange"),
            )?,
            turn_chance: number(object.get("wormTurnChance"), &format!("{path}.wormTurnChance"))?,
            turn_rate: number(object.get("wormTurnRate"), &format!("{path}.wormTurnRate"))?,
            speed: number_or(object.get("wormSpeed"), 1.0, &format!("{path}.wormSpeed"))?,
            commonality: parameters.commonality,
            seed: parameters.seed,
            cache_size,
        })
    }

    fn generate_sector(&self, origin: (i32, i32)) -> SectorValues {
        let mut output = SectorValues::new(origin, self.sector_size, -(self.worm_size[1] / 2.0));
        let mut worms = Vec::<WormState>::new();
        let sector_radius = self.sector_size * self.sector_radius;

        for source_x in (origin.0 - sector_radius..=origin.0 + sector_radius)
            .step_by(self.sector_size as usize)
        {
            for source_y in (origin.1 - sector_radius..=origin.1 + sector_radius)
                .step_by(self.sector_size as usize)
            {
                let mut random_source = RandomSource::new(random::static_u64(&[
                    StaticPart::I32(source_x),
                    StaticPart::I32(source_y),
                    StaticPart::U64(self.seed),
                ]));
                let number_of_worms = random_source.f32_range(
                    self.worms_per_sector[0],
                    self.worms_per_sector[1],
                ) * self.commonality;
                let mut integer_worms = number_of_worms as i32;
                if random_source.f32() < number_of_worms - integer_worms as f32 {
                    integer_worms += 1;
                }
                for _ in 0..integer_worms.max(0) {
                    // `Vec2F(randf(0, size), randf(0, size))`: Vanilla (MSVC) evaluates call arguments right to left, so the last argument draws first.
                    let offset_y = random_source.f32_range(0.0, self.sector_size as f32);
                    let offset_x = random_source.f32_range(0.0, self.sector_size as f32);
                    worms.push(WormState {
                        x: source_x as f32 + offset_x,
                        y: source_y as f32 + offset_y,
                        angle: random_source.f32_range(self.angle[0], self.angle[1]),
                        goal_angle: random_source.f32_range(self.angle[0], self.angle[1]),
                        size: random_source.f32_range(self.worm_size[0], self.worm_size[1]) * self.commonality,
                        length: 0.0,
                        goal_length: random_source.f32_range(self.worm_length[0], self.worm_length[1]) * self.commonality,
                    });
                }
            }
        }

        loop {
            let mut idle = true;
            for worm in &mut worms {
                if worm.length >= worm.goal_length {
                    continue;
                }
                idle = false;

                let mut taper_factor = 1.0;
                if worm.length < self.taper_distance {
                    taper_factor = (FRAC_PI_2 * worm.length / self.taper_distance).sin();
                } else if worm.goal_length - worm.length < self.taper_distance {
                    taper_factor = (FRAC_PI_2 * (worm.goal_length - worm.length) / self.taper_distance).sin();
                }
                let worm_radius = worm.size / 2.0 * taper_factor;
                output.carve_circle(worm.x, worm.y, worm_radius);

                let this_speed = (self.speed * taper_factor).max(0.75);
                worm.x += worm.angle.cos() * this_speed;
                worm.y += worm.angle.sin() * this_speed;
                worm.length += this_speed;

                if random::static_f32(&[
                    StaticPart::F32(worm.x),
                    StaticPart::F32(worm.y),
                    StaticPart::U64(self.seed),
                    StaticPart::I32(1),
                ]) < self.turn_chance * this_speed
                {
                    worm.goal_angle = random::static_f32_range(
                        self.angle[0],
                        self.angle[1],
                        &[
                            StaticPart::F32(worm.x),
                            StaticPart::F32(worm.y),
                            StaticPart::U64(self.seed),
                            StaticPart::I32(2),
                        ],
                    )
                    .rem_euclid(TAU);
                }

                if worm.angle != worm.goal_angle {
                    let mut angle_difference = worm.goal_angle - worm.angle;
                    if angle_difference.abs() < self.turn_rate * this_speed {
                        worm.angle = worm.goal_angle;
                    } else {
                        if angle_difference.abs() > TAU {
                            angle_difference = -angle_difference;
                        }
                        worm.angle = (worm.angle
                            + (self.turn_rate * this_speed).copysign(angle_difference))
                        .rem_euclid(TAU);
                    }
                }
            }
            if idle {
                break;
            }
        }

        output
    }
}

#[derive(Clone)]
struct KarstConfig {
    sector_size: i32,
    layer_resolution: i32,
    layer_density: f32,
    buffer_height: i32,
    taper_point: f32,
    world_width: u32,
    seed: u64,
    cave_decision: Arc<NoiseConfig>,
    layer_height: Arc<NoiseConfig>,
    cave_height: Arc<NoiseConfig>,
    cave_floor: Arc<NoiseConfig>,
    layer_cache_size: usize,
    sector_cache_size: usize,
}

#[derive(Clone)]
struct KarstLayerPerlins {
    cave_decision: NoiseField,
    layer_height: NoiseField,
    cave_height: NoiseField,
    cave_floor: NoiseField,
}

impl KarstConfig {
    fn parse(config: &JsonValue, parameters: TerrainSelectorParameters, path: &str) -> Result<Self> {
        let object = config
            .as_object()
            .with_context(|| format!("{path} must be an object"))?;
        let sector_size = integer_or(object.get("sectorSize"), 64, &format!("{path}.sectorSize"))?;
        let layer_resolution = integer(object.get("layerResolution"), &format!("{path}.layerResolution"))?;
        if sector_size <= 0 || layer_resolution <= 0 {
            bail!("{path} sectorSize and layerResolution must be positive");
        }
        Ok(Self {
            sector_size,
            layer_resolution,
            layer_density: number(object.get("layerDensity"), &format!("{path}.layerDensity"))?,
            buffer_height: integer(object.get("bufferHeight"), &format!("{path}.bufferHeight"))?,
            taper_point: number(object.get("caveTaperPoint"), &format!("{path}.caveTaperPoint"))?,
            world_width: parameters.world_width,
            seed: parameters.seed,
            cave_decision: Arc::new(NoiseConfig::parse(
                required_json(object.get("caveDecision"), &format!("{path}.caveDecision"))?,
                &format!("{path}.caveDecision"),
            )?),
            layer_height: Arc::new(NoiseConfig::parse(
                required_json(
                    object.get("layerHeightVariation"),
                    &format!("{path}.layerHeightVariation"),
                )?,
                &format!("{path}.layerHeightVariation"),
            )?),
            cave_height: Arc::new(NoiseConfig::parse(
                required_json(
                    object.get("caveHeightVariation"),
                    &format!("{path}.caveHeightVariation"),
                )?,
                &format!("{path}.caveHeightVariation"),
            )?),
            cave_floor: Arc::new(NoiseConfig::parse(
                required_json(
                    object.get("caveFloorVariation"),
                    &format!("{path}.caveFloorVariation"),
                )?,
                &format!("{path}.caveFloorVariation"),
            )?),
            layer_cache_size: usize::try_from(
                object.get("layerPerlinsCacheSize").and_then(JsonValue::as_u64).unwrap_or(16),
            )
            .with_context(|| format!("{path}.layerPerlinsCacheSize does not fit usize"))?,
            sector_cache_size: usize::try_from(
                object.get("sectorCacheSize").and_then(JsonValue::as_u64).unwrap_or(16),
            )
            .with_context(|| format!("{path}.sectorCacheSize does not fit usize"))?,
        })
    }

    fn layer_perlins(
        &self,
        y: i32,
        cache: &Mutex<KarstLayerCache>,
    ) -> Arc<KarstLayerPerlins> {
        // Read while a cave sector is built, not per tile, so the threads
        // can share it (64 KB a layer).
        cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_or_insert(y, || Arc::new(self.build_layer_perlins(y)), Arc::clone)
    }

    fn build_layer_perlins(&self, y: i32) -> KarstLayerPerlins {
        KarstLayerPerlins {
            cave_decision: self.cave_decision.instantiate(
                random::static_u64(&[
                    StaticPart::I32(y),
                    StaticPart::U64(self.seed),
                    StaticPart::Str("CaveDecision"),
                ]),
                self.world_width,
            ),
            layer_height: self.layer_height.instantiate(
                random::static_u64(&[
                    StaticPart::I32(y),
                    StaticPart::U64(self.seed),
                    StaticPart::Str("LayerHeightVariation"),
                ]),
                self.world_width,
            ),
            cave_height: self.cave_height.instantiate(
                random::static_u64(&[
                    StaticPart::I32(y),
                    StaticPart::U64(self.seed),
                    StaticPart::Str("CaveHeightVariation"),
                ]),
                self.world_width,
            ),
            cave_floor: self.cave_floor.instantiate(
                random::static_u64(&[
                    StaticPart::I32(y),
                    StaticPart::U64(self.seed),
                    StaticPart::Str("CaveFloorVariation"),
                ]),
                self.world_width,
            ),
        }
    }

    fn generate_sector(
        &self,
        origin: (i32, i32),
        layer_cache: &Mutex<KarstLayerCache>,
    ) -> SectorValues {
        let mut output = SectorValues::new(origin, self.sector_size, 0.0);
        let mut maximum = 0.0_f32;
        let start_y = origin.1 - self.buffer_height;
        let end_y = origin.1 + self.sector_size + self.buffer_height;
        for layer_y in start_y..end_y {
            let layer_chance = self.layer_density * self.layer_resolution as f32;
            if layer_y % self.layer_resolution != 0
                || !(random::static_f32(&[
                    StaticPart::U64(self.seed),
                    StaticPart::I32(layer_y),
                ]) <= layer_chance)
            {
                continue;
            }

            let layer = self.layer_perlins(layer_y, layer_cache);
            for x in origin.0..origin.0 + self.sector_size {
                let angle = TAU * x as f32 / self.world_width as f32;
                let noise_x = angle.cos() * self.world_width as f32 / TAU;
                let noise_y = angle.sin() * self.world_width as f32 / TAU;
                let decision = layer.cave_decision.sample(noise_x, noise_y);
                if !(decision > 0.0) {
                    continue;
                }
                let taper_factor = if decision < self.taper_point {
                    (FRAC_PI_2 * decision / self.taper_point).sin()
                } else {
                    1.0
                };
                let base_y = (layer_y as f32 + layer.layer_height.sample(noise_x, noise_y)) as i32;
                let ceiling_y = (base_y as f32
                    + layer.cave_height.sample(noise_x, noise_y) * taper_factor) as i32;
                let floor_y = (base_y as f32
                    + layer.cave_floor.sample(noise_x, noise_y) * taper_factor) as i32;
                let half_height = (ceiling_y - floor_y + 1).abs() as f32 / 2.0;
                let midpoint_y = (floor_y + ceiling_y) as f32 / 2.0;
                maximum = maximum.max(half_height);
                for point_y in floor_y..ceiling_y {
                    output.set_max(
                        x,
                        point_y,
                        half_height - (midpoint_y - point_y as f32).abs(),
                    );
                }
            }
        }
        output.default_value = -maximum;
        output
    }
}

/// Values that are pure functions of their key, cached separately for each
/// thread. Generation samples selectors from several threads at once; one
/// shared cache would make them wait for each other on every tile. A cache
/// only decides whether a value is computed again, never what it is.
struct PerThread<T> {
    slots: Box<[Mutex<T>]>,
}

impl<T> PerThread<T> {
    fn new(build: impl Fn() -> T) -> Self {
        Self { slots: (0..=super::parallel::MAXIMUM_THREADS).map(|_| Mutex::new(build())).collect() }
    }

    fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let slot = &self.slots[super::parallel::worker_slot()];
        f(&mut slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
    }
}

/// Direct-mapped cache of single samples: each coordinate has one place,
/// chosen so that a block of `SIDE` x `SIDE` neighbours never collides.
struct CoordinateCache {
    enabled: bool,
    values: Vec<Option<((i32, i32), f32)>>,
}

impl CoordinateCache {
    const SIDE: i32 = 64;

    /// `capacity` is the asset's `lruCacheSize`; 0 turns the cache off.
    fn new(capacity: usize) -> Self {
        Self { enabled: capacity > 0, values: Vec::new() }
    }

    fn place(key: (i32, i32)) -> usize {
        (key.1.rem_euclid(Self::SIDE) * Self::SIDE + key.0.rem_euclid(Self::SIDE)) as usize
    }

    fn get(&self, key: (i32, i32)) -> Option<f32> {
        self.values.get(Self::place(key)).copied().flatten().filter(|(k, _)| *k == key).map(|(_, value)| value)
    }

    fn insert(&mut self, key: (i32, i32), value: f32) {
        if !self.enabled { return; }
        if self.values.is_empty() { self.values = vec![None; (Self::SIDE * Self::SIDE) as usize]; }
        self.values[Self::place(key)] = Some((key, value));
    }
}

/// Small cache with the most recently used entry first, so the usual hit
/// (the same sector as the previous tile) is the first comparison.
struct RecentCache<K, V> {
    capacity: usize,
    entries: Vec<(K, V)>,
}

type SectorCache = RecentCache<(i32, i32), SectorValues>;
type KarstLayerCache = RecentCache<i32, Arc<KarstLayerPerlins>>;

impl<K: PartialEq, V> RecentCache<K, V> {
    /// Searched linearly, so an asset's larger size is not worth following.
    const MAXIMUM: usize = 64;

    fn new(capacity: usize) -> Self {
        Self { capacity: capacity.clamp(1, Self::MAXIMUM), entries: Vec::new() }
    }

    fn get_or_insert<R>(&mut self, key: K, build: impl FnOnce() -> V, read: impl FnOnce(&V) -> R) -> R {
        match self.entries.iter().position(|(candidate, _)| *candidate == key) {
            Some(0) => {}
            Some(index) => self.entries[..=index].rotate_right(1),
            None => {
                let value = build();
                self.entries.truncate(self.capacity - 1);
                self.entries.insert(0, (key, value));
            }
        }
        read(&self.entries[0].1)
    }
}

struct SectorValues {
    origin: (i32, i32),
    size: i32,
    values: Vec<f32>,
    default_value: f32,
}

impl SectorValues {
    fn new(origin: (i32, i32), size: i32, default_value: f32) -> Self {
        Self {
            origin,
            size,
            values: vec![0.0; (size * size) as usize],
            default_value,
        }
    }

    fn sample(&self, x: i32, y: i32) -> f32 {
        self.index(x, y)
            .map(|index| {
                let value = self.values[index];
                if value > 0.0 {
                    value
                } else {
                    self.default_value
                }
            })
            .unwrap_or(self.default_value)
    }

    fn set_max(&mut self, x: i32, y: i32, value: f32) {
        if let Some(index) = self.index(x, y) {
            self.values[index] = self.values[index].max(value);
        }
    }

    fn carve_circle(&mut self, center_x: f32, center_y: f32, radius: f32) {
        if radius <= 0.0 {
            return;
        }
        let extent = radius.ceil() as i32;
        for dx in -extent..=extent {
            for dy in -extent..=extent {
                let distance = ((dx * dx + dy * dy) as f32).sqrt();
                if distance <= radius {
                    self.set_max(
                        (center_x + dx as f32).floor() as i32,
                        (center_y + dy as f32).floor() as i32,
                        radius - distance,
                    );
                }
            }
        }
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        let local_x = x - self.origin.0;
        let local_y = y - self.origin.1;
        if !(0..self.size).contains(&local_x) || !(0..self.size).contains(&local_y) {
            return None;
        }
        Some((local_y * self.size + local_x) as usize)
    }
}

fn number(value: Option<&JsonValue>, path: &str) -> Result<f32> {
    let value = value
        .and_then(JsonValue::as_f64)
        .with_context(|| format!("{path} must be numeric"))? as f32;
    if !value.is_finite() {
        bail!("{path} must be finite");
    }
    Ok(value)
}

fn number_or(value: Option<&JsonValue>, default: f32, path: &str) -> Result<f32> {
    match value {
        Some(value) => number(Some(value), path),
        None => Ok(default),
    }
}

fn integer(value: Option<&JsonValue>, path: &str) -> Result<i32> {
    i32::try_from(
        value
            .and_then(JsonValue::as_i64)
            .with_context(|| format!("{path} must be an integer"))?,
    )
    .with_context(|| format!("{path} is outside i32 range"))
}

fn integer_or(value: Option<&JsonValue>, default: i32, path: &str) -> Result<i32> {
    match value {
        Some(value) => integer(Some(value), path),
        None => Ok(default),
    }
}

fn pair(value: &JsonValue, path: &str) -> Result<[f32; 2]> {
    let values = value
        .as_array()
        .with_context(|| format!("{path} must be a two-element array"))?;
    if values.len() != 2 {
        bail!("{path} must contain exactly two numbers");
    }
    let pair = [number(Some(&values[0]), &format!("{path}[0]"))?, number(Some(&values[1]), &format!("{path}[1]"))?];
    if pair[0] > pair[1] {
        bail!("{path} must be ordered min..max");
    }
    Ok(pair)
}

fn required_json<'a>(value: Option<&'a JsonValue>, path: &str) -> Result<&'a JsonValue> {
    value.with_context(|| format!("{path} is required"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sector_values_use_signed_default_outside_carved_cells() {
        let mut values = SectorValues::new((0, 0), 8, -4.0);
        values.set_max(2, 3, 1.5);
        assert_eq!(values.sample(2, 3), 1.5);
        assert_eq!(values.sample(1, 1), -4.0);
    }

    #[test]
    fn caches_only_return_the_value_of_the_same_key() {
        let mut samples = CoordinateCache::new(2);
        samples.insert((1, 1), 1.0);
        assert_eq!(samples.get((1, 1)), Some(1.0));
        assert_eq!(samples.get((1 + CoordinateCache::SIDE, 1)), None);
        samples.insert((1 - CoordinateCache::SIDE, 1), 2.0);
        assert_eq!(samples.get((1, 1)), None);
        let mut disabled = CoordinateCache::new(0);
        disabled.insert((1, 1), 1.0);
        assert_eq!(disabled.get((1, 1)), None);

        let mut recent = RecentCache::<i32, i32>::new(2);
        let mut built = Vec::new();
        for key in [1, 2, 1, 3, 1, 2] {
            assert_eq!(recent.get_or_insert(key, || { built.push(key); key * 10 }, |value| *value), key * 10);
        }
        assert_eq!(built, [1, 2, 3, 2], "the least recently used entry goes first");
    }
}
