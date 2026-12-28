use super::{random::{self, RandomSource, StaticPart}, ConfigFunctionDatabase};
use crate::{
    assets::{star_json::StarJsonExt, AssetDatabase, AssetReference},
    item::object::parse_vec2_f32,
    root::{GameplayDatabases, EMPTY_MATERIAL_ID, NO_MOD_ID},
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map as JsonMap, Value as JsonValue};
use std::{collections::{BTreeMap, BTreeSet}, sync::Arc};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BiomeOre {
    pub mod_id: u16,
    pub mod_name: Arc<str>,
    pub commonality: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeatherPoolEntry {
    pub weight: f64,
    #[serde(rename = "item")]
    pub name: Arc<str>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeatherProjectileDefinition {
    pub projectile: Arc<str>,
    pub parameters: Arc<JsonValue>,
    pub velocity: [f32; 2],
    pub rate_per_x: f32,
    pub spawn_above_region: i32,
    pub spawn_horizontal_pad: i32,
    pub wind_affect_amount: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeatherTypeDefinition {
    pub name: Arc<str>,
    pub maximum_wind: f32,
    pub duration: [f32; 2],
    pub status_effects: Arc<[String]>,
    pub weather_noises: Arc<[String]>,
    pub projectiles: Arc<[WeatherProjectileDefinition]>,
    pub projectile_count: usize,
    pub particle_count: usize,
    pub asset_path: Arc<str>,
}

#[derive(Clone)]
struct WeatherSource {
    name: Arc<str>,
    path: Arc<str>,
    config: Arc<JsonValue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BiomeDefinition {
    pub name: Arc<str>,
    pub friendly_name: Arc<str>,
    pub description: Arc<str>,
    pub main_block: u16,
    pub sub_blocks: Arc<[u16]>,
    pub ores: Arc<[BiomeOre]>,
    pub hue_shift_degrees: f32,
    pub material_hue: u8,
    pub airless: bool,
    pub status_effects: Arc<[String]>,
    pub sky_coloring: Arc<JsonValue>,
    pub surface_grass_mod: u16,
    pub surface_grass_density: f32,
    pub surface_ceiling_grass_mod: u16,
    pub surface_ceiling_grass_density: f32,
    pub surface_items: Arc<[JsonValue]>,
    pub surface_item_seeds: Arc<[u64]>,
    pub underground_grass_mod: u16,
    pub underground_grass_density: f32,
    pub underground_ceiling_grass_mod: u16,
    pub underground_ceiling_grass_density: f32,
    pub underground_items: Arc<[JsonValue]>,
    pub underground_item_seeds: Arc<[u64]>,
    pub spawn_profile: Arc<JsonValue>,
    pub parallax: Arc<JsonValue>,
    pub ambient_noises: Arc<JsonValue>,
    pub music_track: Arc<JsonValue>,
    pub asset_path: Arc<str>,
}

/// The part of a Biome that a World's visitable parameters show. A map entry
/// needs nothing else, so the spawn profile, placeables, ores and parallax
/// are only built when the World itself is generated.
#[derive(Debug, Clone)]
pub struct BiomeSky {
    pub name: Arc<str>,
    pub airless: bool,
    pub status_effects: Arc<[String]>,
    pub sky_coloring: JsonValue,
    pub hue_shift_degrees: f32,
}

/// Static, schema-normalised placeable data. Selection remains seed-dependent,
/// but every JSON shape and every referenced Mod is validated once during
/// RustRoot construction instead of halfway through planet generation.
#[derive(Clone, Default)]
struct BiomePlaceablesSource {
    grass_mods: Arc<[u16]>,
    grass_mod_density: f32,
    ceiling_grass_mods: Arc<[u16]>,
    ceiling_grass_mod_density: f32,
    items: Arc<[JsonValue]>,
}

#[derive(Clone)]
struct BiomeSource {
    name: Arc<str>,
    path: Arc<str>,
    friendly_name: Arc<str>,
    description: Arc<str>,
    main_block: u16,
    sub_blocks: Arc<[u16]>,
    ore_distribution: Arc<JsonValue>,
    hue_shift_options: Arc<[f32]>,
    sky_options: Arc<[JsonValue]>,
    airless: bool,
    status_effects: Arc<[String]>,
    weather_distribution: Arc<JsonValue>,
    parallax_config: Option<Arc<JsonValue>>,
    ambient_noises: Arc<JsonValue>,
    music_track: Arc<JsonValue>,
    spawn_profile: Arc<JsonValue>,
    surface_placeables: BiomePlaceablesSource,
    underground_placeables: BiomePlaceablesSource,
}

#[derive(Clone, Default)]
pub struct BiomeDatabase {
    definitions: BTreeMap<String, BiomeSource>,
    weather_types: BTreeMap<String, WeatherSource>,
    spawn_groups: Arc<JsonValue>,
}

impl BiomeDatabase {
    pub fn compile(
        assets: &AssetDatabase,
        gameplay: &GameplayDatabases,
        functions: &ConfigFunctionDatabase,
    ) -> Result<Self> {
        let plant_references = PlantReferenceIndex::compile(assets)
            .context("compile plant reference index for biome preflight")?;
        let mut definitions = BTreeMap::new();
        for path in assets.scan_suffix(".biome") {
            let config = assets
                .read_json(&path)
                .with_context(|| format!("read biome '{path}'"))?;
            if config.is_null() {
                // Vanilla skips a null asset record while scanning biome files.
                continue;
            }
            let source = compile_biome_source(
                &path,
                config.as_ref(),
                assets,
                gameplay,
                &plant_references,
            );
            // Vanilla's BiomeDatabase only indexes biome files at startup and
            // fails when a broken one is used: skip it here, never stop.
            let source = match source {
                Ok(source) => source,
                Err(error) => {
                    tracing::error!(biome = %path, error = %format!("{error:#}"), "biome skipped: its definition cannot be used");
                    continue;
                }
            };
            let key = source.name.to_ascii_lowercase();
            if let Some(previous) = definitions.insert(key, source.clone()) {
                bail!(
                    "biome '{}' is defined by both '{}' and '{}'",
                    source.name,
                    previous.path,
                    source.path
                );
            }
        }
        if definitions.is_empty() {
            bail!("resolved assets contain no .biome definitions");
        }
        // Vanilla BiomeDatabase scans .weather assets eagerly only far
        // enough to register their names. WeatherType validates the detailed
        // schema lazily when a type is actually selected/forced. Keeping that
        // boundary matters for large modpacks containing weather assets that
        // are never reachable in the current universe.
        let mut weather_types = BTreeMap::new();
        for path in assets.scan_suffix(".weather") {
            let value = assets.read_json(&path).with_context(|| format!("read weather '{path}'"))?;
            if value.is_null() { continue; }
            let object = value.as_object().with_context(|| format!("{path} must be an object"))?;
            let name = required_string(object, "name", &path)?;
            let source = WeatherSource {
                name: Arc::from(name.as_str()),
                path: Arc::from(path.as_str()),
                config: value.clone(),
            };
            let key = name.to_ascii_lowercase();
            if let Some(previous) = weather_types.insert(key, source) {
                bail!("weather '{}' is defined by both '{}' and '{}'", name, previous.path, path);
            }
        }
        let spawn_groups = assets
            .read_json("/spawning.config:spawnGroups")
            .context("read /spawning.config:spawnGroups")?;
        if !spawn_groups.is_object() {
            bail!("/spawning.config.spawnGroups must be an object");
        }
        let mut database = Self { definitions, weather_types, spawn_groups };
        database.drop_biomes_with_broken_references(gameplay, functions);
        Ok(database)
    }


    /// A biome whose ore table cannot be used (an unknown config function,
    /// an unknown ore) is dropped with an error. Vanilla only evaluates the
    /// table when a world with that biome is made, so a mod's broken biome
    /// must not stop the server.
    fn drop_biomes_with_broken_references(
        &mut self,
        gameplay: &GameplayDatabases,
        functions: &ConfigFunctionDatabase,
    ) {
        let check = |source: &BiomeSource| -> Result<()> {
            if source.ore_distribution.is_null() {
                return Ok(());
            }
            for (output_index, output) in functions
                .all_outputs(source.ore_distribution.as_ref())
                .context("enumerate the ore table")?
                .iter()
                .enumerate()
            {
                validate_ore_output(output, gameplay, source, output_index)?;
            }
            Ok(())
        };
        self.definitions.retain(|_, source| match check(source) {
            Ok(()) => true,
            Err(error) => {
                tracing::error!(biome = %source.name, error = %format!("{error:#}"), "biome skipped: its ore table cannot be used");
                false
            }
        });
    }

    pub fn len(&self) -> usize {
        self.definitions.len()
    }

    pub fn weather_type_count(&self) -> usize { self.weather_types.len() }

    pub fn weather_type(&self, name: &str) -> Result<WeatherTypeDefinition> {
        let source = self.weather_types.get(&name.trim().to_ascii_lowercase())
            .with_context(|| format!("No such weather type '{name}'"))?;
        compile_weather_type(source)
            .with_context(|| format!("compile weather type '{}' from '{}'", source.name, source.path))
    }

    pub fn weather_names(&self) -> impl Iterator<Item = &str> {
        self.weather_types.values().map(|weather| weather.name.as_ref())
    }

    /// Direct port of `BiomeDatabase::biomeWeathers`: choose the threat bin,
    /// `staticRandomFrom(..., seed, "WeatherPool")`, then parse the referenced
    /// weighted pool. The resolved AssetDatabase already contains ordered mod
    /// overlays, so custom biome/weather assets use this same path.
    pub fn weather_pool(
        &self,
        biome_name: &str,
        seed: u64,
        threat_level: f32,
        assets: &AssetDatabase,
    ) -> Result<Vec<WeatherPoolEntry>> {
        let source = self.definitions.get(&biome_name.trim().to_ascii_lowercase())
            .with_context(|| format!("unknown biome '{biome_name}'"))?;
        let selected = binned_choice(source.weather_distribution.as_ref(), threat_level)?;
        let Some(weather_list) = selected.and_then(JsonValue::as_array) else { return Ok(Vec::new()); };
        if weather_list.is_empty() { return Ok(Vec::new()); }
        let index = random::static_i32_range(
            0, weather_list.len().saturating_sub(1) as i32,
            &[StaticPart::U64(seed), StaticPart::Str("WeatherPool")],
        ) as usize;
        let pool_path = weather_list[index].as_str()
            .with_context(|| format!("biome '{}'.weather selected pool path must be a string", source.name))?;
        let pool_value = assets.read_json(pool_path)
            .with_context(|| format!("read weather pool '{pool_path}' selected by biome '{}'", source.name))?;
        parse_weather_pool(pool_value.as_ref(), pool_path)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.definitions
            .contains_key(&name.trim().to_ascii_lowercase())
    }

    pub fn sky(&self, name: &str, seed: u64) -> Result<BiomeSky> {
        Ok(self
            .definitions
            .get(&name.trim().to_ascii_lowercase())
            .with_context(|| format!("unknown biome '{name}'"))?
            .sky(seed))
    }

    pub fn resolve(
        &self,
        name: &str,
        seed: u64,
        vertical_mid_point: f32,
        threat_level: f32,
        gameplay: &GameplayDatabases,
        functions: &ConfigFunctionDatabase,
        assets: &AssetDatabase,
        plants: &crate::entity::PlantDatabase,
    ) -> Result<BiomeDefinition> {
        let source = self
            .definitions
            .get(&name.trim().to_ascii_lowercase())
            .with_context(|| format!("unknown biome '{name}'"))?;

        let ores = if source.ore_distribution.is_null() {
            Vec::new()
        } else {
            let values = functions
                .evaluate(source.ore_distribution.as_ref(), threat_level)
                .with_context(|| format!("evaluate ores for biome '{}'", source.name))?;
            parse_ore_output(&values, gameplay, source, "selected threat bin")?
        };

        let BiomeSky { hue_shift_degrees, sky_coloring, .. } = source.sky(seed);
        let material_hue = degrees_to_material_hue(hue_shift_degrees);

        let mut random_source = RandomSource::new(seed);
        let surface = resolve_placeables(&source.surface_placeables, random_source.u64())?;
        let underground = resolve_placeables(&source.underground_placeables, random_source.u64())?;
        let spawn_profile = construct_spawn_profile(
            source.spawn_profile.as_ref(),
            seed,
            self.spawn_groups.as_ref(),
        )?;
        let parallax = match &source.parallax_config {
            Some(config) => {
                // BiomePlaceables::firstTreeType of the surface.
                let mut tree = None;
                for (index, (item, item_seed)) in source.surface_placeables.items.iter().zip(surface.item_seeds.iter()).enumerate() {
                    let distribution = super::biome_placement::BiomeItemDistribution::compile(assets, plants, item, *item_seed, hue_shift_degrees, index)?;
                    tree = distribution.first_tree().cloned();
                    if tree.is_some() { break; }
                }
                build_parallax_store(
                    config.as_ref(),
                    seed,
                    vertical_mid_point,
                    hue_shift_degrees,
                    source.path.as_ref(),
                    tree.as_ref(),
                    |path| Ok(crate::assets::image_metadata::image_size(assets, path)?[0]),
                )?
            }
            None => JsonValue::Null,
        };

        Ok(BiomeDefinition {
            name: source.name.clone(),
            friendly_name: source.friendly_name.clone(),
            description: source.description.clone(),
            main_block: source.main_block,
            sub_blocks: source.sub_blocks.clone(),
            ores: ores.into(),
            hue_shift_degrees,
            material_hue,
            airless: source.airless,
            status_effects: source.status_effects.clone(),
            sky_coloring: Arc::new(sky_coloring),
            surface_grass_mod: surface.grass_mod,
            surface_grass_density: source.surface_placeables.grass_mod_density,
            surface_ceiling_grass_mod: surface.ceiling_grass_mod,
            surface_ceiling_grass_density: source.surface_placeables.ceiling_grass_mod_density,
            surface_items: source.surface_placeables.items.clone(),
            surface_item_seeds: surface.item_seeds,
            underground_grass_mod: underground.grass_mod,
            underground_grass_density: source.underground_placeables.grass_mod_density,
            underground_ceiling_grass_mod: underground.ceiling_grass_mod,
            underground_ceiling_grass_density: source.underground_placeables.ceiling_grass_mod_density,
            underground_items: source.underground_placeables.items.clone(),
            underground_item_seeds: underground.item_seeds,
            spawn_profile: Arc::new(spawn_profile),
            parallax: Arc::new(parallax),
            ambient_noises: source.ambient_noises.clone(),
            music_track: source.music_track.clone(),
            asset_path: source.path.clone(),
        })
    }
}


impl BiomeSource {
    fn sky(&self, seed: u64) -> BiomeSky {
        let source = self;
        let hue_shift_degrees = if source.hue_shift_options.is_empty() {
            0.0
        } else {
            let index = (random::static_u32(&[
                StaticPart::U64(seed),
                StaticPart::Str("BiomeHueShift"),
            ]) as usize) % source.hue_shift_options.len();
            source.hue_shift_options[index]
        };

        let sky_coloring = if source.sky_options.is_empty() {
            // This is Vanilla SkyColoring's default constructor state.
            let clear = [0, 0, 0, 0];
            json!({
                "mainColor": clear,
                "morningColors": [clear, clear],
                "dayColors": [clear, clear],
                "eveningColors": [clear, clear],
                "nightColors": [clear, clear],
                "morningLightColor": clear,
                "dayLightColor": clear,
                "eveningLightColor": clear,
                "nightLightColor": clear
            })
        } else {
            let index = random::static_i32_range(
                0,
                source.sky_options.len().saturating_sub(1) as i32,
                &[StaticPart::U64(seed), StaticPart::Str("BiomeSkyOption")],
            ) as usize;
            source.sky_options[index].clone()
        };
        BiomeSky {
            name: source.name.clone(),
            airless: source.airless,
            status_effects: source.status_effects.clone(),
            sky_coloring,
            hue_shift_degrees,
        }
    }
}

impl BiomeDefinition {
    /// Store shape consumed by Vanilla `Biome(Json const&)` on the stock
    /// client. Biome indexes in WorldLayout are one-based; the JSON object is
    /// otherwise byte-stream encoded by the existing Starbound JSON writer.
    pub fn to_client_json(&self) -> JsonValue {
        let placeables = |grass_mod: u16,
                          grass_density: f32,
                          ceiling_grass_mod: u16,
                          ceiling_density: f32| {
            json!({
                "grassMod": grass_mod,
                "grassModDensity": grass_density,
                "ceilingGrassMod": ceiling_grass_mod,
                "ceilingGrassModDensity": ceiling_density,
                "itemDistributions": []
            })
        };
        json!({
            "baseName": self.name,
            "description": self.description,
            "mainBlock": self.main_block,
            "subBlocks": self.sub_blocks,
            "ores": self.ores.iter().map(|ore| json!([ore.mod_id, ore.commonality])).collect::<Vec<_>>(),
            "hueShift": self.hue_shift_degrees,
            "materialHueShift": self.material_hue,
            "surfacePlaceables": placeables(
                self.surface_grass_mod,
                self.surface_grass_density,
                self.surface_ceiling_grass_mod,
                self.surface_ceiling_grass_density,
            ),
            "undergroundPlaceables": placeables(
                self.underground_grass_mod,
                self.underground_grass_density,
                self.underground_ceiling_grass_mod,
                self.underground_ceiling_grass_density,
            ),
            "spawnProfile": self.spawn_profile,
            "parallax": self.parallax,
            "ambientNoises": self.ambient_noises,
            "musicTrack": self.music_track
        })
    }
}

fn build_parallax_store(
    config: &JsonValue,
    seed: u64,
    vertical_mid_point: f32,
    hue_shift: f32,
    source_path: &str,
    tree: Option<&crate::entity::plant::TreeVariant>,
    image_width: impl Fn(&str) -> Result<u32>,
) -> Result<JsonValue> {
    let object = config
        .as_object()
        .with_context(|| format!("parallax referenced by {source_path} must be an object"))?;
    let vertical_origin = vertical_mid_point
        + object
            .get("verticalOrigin")
            .map(|value| value.star_f32())
            .transpose()
            .with_context(|| format!("parallax referenced by {source_path}.verticalOrigin must be numeric"))?
            .unwrap_or(0.0);
    let settings = object
        .get("layers")
        .and_then(JsonValue::as_array)
        .with_context(|| format!("parallax referenced by {source_path}.layers must be an array"))?;
    let mut frequency_random = RandomSource::new(seed);
    let mut layers = Vec::new();
    for (index, setting) in settings.iter().enumerate() {
        let path = format!("parallax referenced by {source_path}.layers[{index}]");
        let setting = setting
            .as_object()
            .with_context(|| format!("{path} must be an object"))?;
        let kind = setting
            .get("kind")
            .and_then(JsonValue::as_str)
            .with_context(|| format!("{path}.kind must be a string"))?;
        let frequency = setting
            .get("frequency")
            .map(|value| value.star_f32())
            .transpose()
            .with_context(|| format!("{path}.frequency must be numeric"))?
            .unwrap_or(1.0);
        if frequency_random.f32() > frequency {
            continue;
        }
        // Trees in the background look like the surface's first tree.
        let (texture_directory, layer_hue) = if let Some(rest) = kind.strip_prefix("foliage/") {
            let Some((directory, hue)) = tree.and_then(|tree| tree.parallax_foliage()) else { continue };
            (format!("{directory}parallax/{rest}/"), Some(hue))
        } else if let Some(rest) = kind.strip_prefix("stem/") {
            let Some((directory, hue)) = tree.map(|tree| tree.parallax_stem()) else { continue };
            (format!("{directory}parallax/{rest}/"), Some(hue))
        } else {
            (format!("/parallax/images/{kind}/"),
                (!setting.get("nohueshift").and_then(JsonValue::as_bool).unwrap_or(false)).then_some(hue_shift))
        };

        let mut random = RandomSource::new(seed.wrapping_add(layers.len() as u64));
        let base_count = setting
            .get("baseCount")
            .map(|value| value.star_i32())
            .transpose()
            .with_context(|| format!("{path}.baseCount must use Vanilla Json::getInt semantics"))?
            .unwrap_or(1)
            .max(1);
        let base = random.i64_range(0, i64::from(base_count - 1)) + 1;
        let mut textures = vec![format!("{texture_directory}base/{base}.png")];
        let mod_count = setting
            .get("modCount")
            .map(|value| value.star_i32())
            .transpose()
            .with_context(|| format!("{path}.modCount must use Vanilla Json::getInt semantics"))?
            .unwrap_or(0)
            .max(0);
        let selected_mod = random.i64_range(0, i64::from(mod_count));
        if selected_mod != 0 {
            textures.push(format!("{texture_directory}mod/{selected_mod}.png"));
        }

        let parallax_value = match setting.get("parallax") {
            Some(JsonValue::Array(values)) if values.len() == 2 => json!([
                values[0].star_f32().with_context(|| format!("{path}.parallax[0] must be numeric"))?,
                values[1].star_f32().with_context(|| format!("{path}.parallax[1] must be numeric"))?,
            ]),
            Some(value) => {
                let value = value
                    .star_f32()
                    .with_context(|| format!("{path}.parallax must be numeric or [x, y]"))?;
                json!([value, value])
            }
            None => bail!("{path}.parallax is required"),
        };
        let parallax_array = parallax_value
            .as_array()
            .context("constructed parallax value must be an array")?;
        let z_level = parallax_array[0].star_f32()? + parallax_array[1].star_f32()?;
        let repeat_y = setting.get("repeatY").and_then(JsonValue::as_bool).unwrap_or(false);
        let mut offset = match setting.get("offset") {
            None | Some(JsonValue::Null) => [0.0, 0.0],
            Some(JsonValue::Array(values)) if values.len() == 2 => [
                values[0].star_f32().with_context(|| format!("{path}.offset[0] must be numeric"))?,
                values[1].star_f32().with_context(|| format!("{path}.offset[1] must be numeric"))?,
            ],
            Some(_) => bail!("{path}.offset must be [x, y]"),
        };
        if !setting.get("noRandomOffset").and_then(JsonValue::as_bool).unwrap_or(false) {
            offset[0] += random.i64_range(0, i64::from(image_width(&textures[0])?)) as f32;
        }
        let min_speed = setting
            .get("minSpeed")
            .map(|value| value.star_f32())
            .transpose()?
            .unwrap_or(0.0);
        let max_speed = setting
            .get("maxSpeed")
            .map(|value| value.star_f32())
            .transpose()?
            .unwrap_or(0.0);
        let mut directives = setting
            .get("directives")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned();
        if let Some(hue) = layer_hue {
            let hue = format!("hueshift={hue}");
            if directives.is_empty() {
                directives = hue;
            } else {
                directives.push('?');
                directives.push_str(&hue);
            }
        }
        layers.push(json!({
            "textures": textures,
            "directives": directives,
            "parallaxValue": parallax_value,
            // Vanilla stores repeat as Vec2B through jsonFromVec2B(), so the
            // client expects integer bytes rather than JSON booleans.
            "repeat": [1, u8::from(repeat_y)],
            "tileLimitTop": if repeat_y { setting.get("tileLimitTop").cloned().unwrap_or(JsonValue::Null) } else { JsonValue::Null },
            "tileLimitBottom": if repeat_y { setting.get("tileLimitBottom").cloned().unwrap_or(JsonValue::Null) } else { JsonValue::Null },
            "verticalOrigin": vertical_origin,
            "zLevel": z_level,
            "parallaxOffset": offset,
            "timeOfDayCorrelation": setting.get("timeOfDayCorrelation").and_then(JsonValue::as_str).unwrap_or(""),
            "speed": random.f32_range(min_speed, max_speed),
            "unlit": setting.get("unlit").and_then(JsonValue::as_bool).unwrap_or(false),
            "lightMapped": setting.get("lightMapped").and_then(JsonValue::as_bool).unwrap_or(false),
            "fadePercent": setting.get("fadePercent").map(|value| value.star_f32()).transpose()?.unwrap_or(0.0)
        }));
    }
    layers.sort_by(|left, right| {
        let left = left.get("zLevel").and_then(JsonValue::as_f64).unwrap_or(0.0);
        let right = right.get("zLevel").and_then(JsonValue::as_f64).unwrap_or(0.0);
        right.partial_cmp(&left).unwrap_or(std::cmp::Ordering::Equal)
    });
    let store = json!({
        "seed": seed,
        "verticalOrigin": vertical_origin,
        "parallaxTreeVariant": tree.map(|tree| tree.to_json()),
        "hueShift": hue_shift,
        "imageDirectory": "/parallax/images/",
        "layers": layers
    });
    validate_parallax_store(&store, source_path)?;
    Ok(store)
}

/// Validate the exact JSON shape consumed by Vanilla `Parallax(Json)` and
/// `ParallaxLayer(Json)`. This is intentionally a wire/store validator, not a
/// source-asset validator: source assets use booleans such as `repeatY`, while
/// the stored Vec2B representation must contain integer bytes.
pub(crate) fn validate_parallax_store(store: &JsonValue, source_path: &str) -> Result<()> {
    let object = store
        .as_object()
        .with_context(|| format!("parallax store for {source_path} must be an object"))?;
    object
        .get("seed")
        .context("parallax store is missing seed")?
        .star_u64()
        .with_context(|| format!("parallax store for {source_path}.seed must use Vanilla unsigned integer semantics"))?;
    for field in ["verticalOrigin", "hueShift"] {
        object
            .get(field)
            .with_context(|| format!("parallax store for {source_path} is missing {field}"))?
            .star_f32()
            .with_context(|| format!("parallax store for {source_path}.{field} must be numeric"))?;
    }
    if !object
        .get("imageDirectory")
        .is_some_and(JsonValue::is_string)
    {
        bail!("parallax store for {source_path}.imageDirectory must be a string");
    }
    let layers = object
        .get("layers")
        .and_then(JsonValue::as_array)
        .with_context(|| format!("parallax store for {source_path}.layers must be an array"))?;
    for (index, layer) in layers.iter().enumerate() {
        let path = format!("parallax store for {source_path}.layers[{index}]");
        let layer = layer
            .as_object()
            .with_context(|| format!("{path} must be an object"))?;
        let textures = layer
            .get("textures")
            .and_then(JsonValue::as_array)
            .with_context(|| format!("{path}.textures must be an array"))?;
        if textures.iter().any(|texture| !texture.is_string()) {
            bail!("{path}.textures must contain only strings");
        }
        for field in ["directives", "timeOfDayCorrelation"] {
            if !layer.get(field).is_some_and(JsonValue::is_string) {
                bail!("{path}.{field} must be a string");
            }
        }
        validate_numeric_vec2(layer.get("parallaxValue"), &format!("{path}.parallaxValue"))?;
        validate_numeric_vec2(layer.get("parallaxOffset"), &format!("{path}.parallaxOffset"))?;
        let repeat = layer
            .get("repeat")
            .and_then(JsonValue::as_array)
            .with_context(|| format!("{path}.repeat must be a two-byte integer array"))?;
        if repeat.len() != 2 {
            bail!("{path}.repeat must contain exactly two integer bytes");
        }
        for (component, value) in repeat.iter().enumerate() {
            let byte = value
                .star_i32()
                .with_context(|| format!("{path}.repeat[{component}] must be an integer byte, not a bool"))?;
            if !(0..=u8::MAX as i32).contains(&byte) {
                bail!("{path}.repeat[{component}] is outside the Vec2B byte range");
            }
        }
        for field in ["verticalOrigin", "zLevel", "speed", "fadePercent"] {
            layer
                .get(field)
                .with_context(|| format!("{path} is missing {field}"))?
                .star_f32()
                .with_context(|| format!("{path}.{field} must be numeric"))?;
        }
        for field in ["tileLimitTop", "tileLimitBottom"] {
            if let Some(value) = layer.get(field).filter(|value| !value.is_null()) {
                value
                    .star_f32()
                    .with_context(|| format!("{path}.{field} must be numeric or null"))?;
            }
        }
        for field in ["unlit", "lightMapped"] {
            if !layer.get(field).is_some_and(JsonValue::is_boolean) {
                bail!("{path}.{field} must be a bool");
            }
        }
    }
    Ok(())
}

fn validate_numeric_vec2(value: Option<&JsonValue>, path: &str) -> Result<()> {
    let values = value
        .and_then(JsonValue::as_array)
        .with_context(|| format!("{path} must be a two-element numeric array"))?;
    if values.len() != 2 {
        bail!("{path} must contain exactly two numeric values");
    }
    for (index, value) in values.iter().enumerate() {
        value
            .star_f32()
            .with_context(|| format!("{path}[{index}] must be numeric"))?;
    }
    Ok(())
}

fn validate_ore_output(
    output: &JsonValue,
    gameplay: &GameplayDatabases,
    source: &BiomeSource,
    output_index: usize,
) -> Result<()> {
    parse_ore_output(
        output,
        gameplay,
        source,
        &format!("config-function output {output_index}"),
    )?;
    Ok(())
}

fn parse_ore_output(
    output: &JsonValue,
    gameplay: &GameplayDatabases,
    source: &BiomeSource,
    context: &str,
) -> Result<Vec<BiomeOre>> {
    let mut ores = Vec::new();
    for (index, entry) in output
        .as_array()
        .with_context(|| format!("biome '{}'.ores {context} must be an array", source.name))?
        .iter()
        .enumerate()
    {
        let pair = entry.as_array().with_context(|| {
            format!("biome '{}'.ores {context}[{index}] must be [mod, commonality]", source.name)
        })?;
        if pair.len() != 2 {
            bail!(
                "biome '{}'.ores {context}[{index}] must contain exactly [mod, commonality]",
                source.name
            );
        }
        let mod_name = pair[0].as_str().with_context(|| {
            format!("biome '{}'.ores {context}[{index}][0] must be a Mod name", source.name)
        })?;
        let commonality = pair[1].star_f32().with_context(|| {
            format!("biome '{}'.ores {context}[{index}][1] must be numeric", source.name)
        })?;
        if commonality <= 0.0 {
            continue;
        }
        let mod_id = gameplay.mod_id(mod_name).with_context(|| {
            format!("biome '{}' references unknown ore Mod '{mod_name}' in {context}", source.name)
        })?;
        ores.push(BiomeOre {
            mod_id,
            mod_name: Arc::from(mod_name),
            commonality,
        });
    }
    Ok(ores)
}

fn compile_optional_material<F>(
    value: Option<&JsonValue>,
    path: &str,
    mut lookup: F,
) -> Result<u16>
where
    F: FnMut(&str) -> Option<u16>,
{
    let Some(value) = value else {
        return Ok(EMPTY_MATERIAL_ID);
    };
    let material = value
        .as_str()
        .with_context(|| format!("{path} must be a material name when present"))?;
    lookup(material).with_context(|| format!("{path} references unknown material '{material}'"))
}

#[derive(Clone)]
struct PlantPartReference {
    shape: Arc<str>,
    path: Arc<str>,
}

#[derive(Clone, Default)]
struct BushReference {
    path: Arc<str>,
}

#[derive(Clone, Default)]
struct PlantReferenceIndex {
    stems: BTreeMap<String, PlantPartReference>,
    foliage: BTreeMap<String, PlantPartReference>,
    grasses: BTreeMap<String, Arc<str>>,
    bushes: BTreeMap<String, BushReference>,
}

impl PlantReferenceIndex {
    fn compile(assets: &AssetDatabase) -> Result<Self> {
        let mut index = Self::default();
        for path in assets.scan_suffix(".modularstem") {
            let value = assets.read_json(&path).with_context(|| format!("read plant stem '{path}'"))?;
            let object = value
                .as_object()
                .with_context(|| format!("{path} must be an object"))?;
            let name = required_string(object, "name", &path)?;
            let shape = required_string(object, "shape", &path)?;
            let reference = PlantPartReference {
                shape: Arc::from(shape),
                path: Arc::from(path.as_str()),
            };
            if !insert_first(&mut index.stems, &name, reference) {
                let selected = &index.stems[&name];
                tracing::debug!(
                    kind = "tree stem",
                    name = %name,
                    selected = %selected.path,
                    ignored = %path,
                    "duplicate plant definition ignored using Vanilla first-definition-wins semantics"
                );
            }
        }
        for path in assets.scan_suffix(".modularfoliage") {
            let value = assets.read_json(&path).with_context(|| format!("read plant foliage '{path}'"))?;
            let object = value
                .as_object()
                .with_context(|| format!("{path} must be an object"))?;
            let name = required_string(object, "name", &path)?;
            let shape = required_string(object, "shape", &path)?;
            let reference = PlantPartReference {
                shape: Arc::from(shape),
                path: Arc::from(path.as_str()),
            };
            if !insert_first(&mut index.foliage, &name, reference) {
                let selected = &index.foliage[&name];
                tracing::debug!(
                    kind = "tree foliage",
                    name = %name,
                    selected = %selected.path,
                    ignored = %path,
                    "duplicate plant definition ignored using Vanilla first-definition-wins semantics"
                );
            }
        }
        for path in assets.scan_suffix(".grass") {
            let value = assets.read_json(&path).with_context(|| format!("read grass '{path}'"))?;
            let object = value
                .as_object()
                .with_context(|| format!("{path} must be an object"))?;
            let name = required_string(object, "name", &path)?;
            validate_string_array(
                object.get("images").with_context(|| format!("{path}.images is required"))?,
                &format!("{path}.images"),
                true,
            )?;
            if !insert_first(&mut index.grasses, &name, Arc::from(path.as_str())) {
                let selected = &index.grasses[&name];
                tracing::debug!(
                    kind = "grass",
                    name = %name,
                    selected = %selected,
                    ignored = %path,
                    "duplicate plant definition ignored using Vanilla first-definition-wins semantics"
                );
            }
        }
        for path in assets.scan_suffix(".bush") {
            let value = assets.read_json(&path).with_context(|| format!("read bush '{path}'"))?;
            let object = value
                .as_object()
                .with_context(|| format!("{path} must be an object"))?;
            let name = validate_bush_definition(&path, object)?;
            if !insert_first(
                &mut index.bushes,
                &name,
                BushReference { path: Arc::from(path.as_str()) },
            ) {
                let selected = &index.bushes[&name];
                tracing::debug!(
                    kind = "bush",
                    name = %name,
                    selected = %selected.path,
                    ignored = %path,
                    "duplicate plant definition ignored using Vanilla first-definition-wins semantics"
                );
            }
        }
        Ok(index)
    }
}

fn insert_first<T>(map: &mut BTreeMap<String, T>, name: &str, value: T) -> bool {
    use std::collections::btree_map::Entry;

    match map.entry(name.to_owned()) {
        Entry::Vacant(entry) => {
            entry.insert(value);
            true
        }
        Entry::Occupied(_) => false,
    }
}

fn validate_item_distributions(
    items: &[JsonValue],
    assets: &AssetDatabase,
    plants: &PlantReferenceIndex,
    path: &str,
) -> Result<()> {
    for (index, item) in items.iter().enumerate() {
        validate_item_distribution(item, assets, plants, &format!("{path}[{index}]"))?;
    }
    Ok(())
}

fn validate_item_distribution(
    value: &JsonValue,
    assets: &AssetDatabase,
    plants: &PlantReferenceIndex,
    path: &str,
) -> Result<()> {
    let object = value
        .as_object()
        .with_context(|| format!("{path} must be an object"))?;
    let mode = optional_string(object, "mode", "floor", path)?;
    if !["floor", "ceiling", "background", "ocean"]
        .iter()
        .any(|known| mode.eq_ignore_ascii_case(known))
    {
        bail!("{path}.mode has unknown biome placement mode '{mode}'");
    }
    optional_number(object, "priority", 0.0, path)?;
    let variants = optional_i32(object, "variants", 1, path)?;

    let distribution_value = object
        .get("distribution")
        .cloned()
        .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
    let distribution = if let Some(reference) = distribution_value.as_str() {
        assets
            .read_json(reference)
            .with_context(|| format!("{path}.distribution references '{reference}'"))?
    } else {
        Arc::new(distribution_value)
    };
    let distribution_object = distribution
        .as_object()
        .with_context(|| format!("{path}.distribution must resolve to an object"))?;
    let distribution_type = required_string(distribution_object, "type", &format!("{path}.distribution"))?;
    if distribution_type.eq_ignore_ascii_case("random") {
        required_number(distribution_object, "blockProbability", &format!("{path}.distribution"))?;
    } else if distribution_type.eq_ignore_ascii_case("periodic") {
        for (field, default) in [
            ("octaves", 1.0),
            ("alpha", 2.0),
            ("beta", 2.0),
            ("modulusVariance", 0.0),
            ("densityPeriod", 10.0),
            ("densityOffset", 2.0),
            ("typePeriod", 10.0),
            ("modulus", 1.0),
        ] {
            optional_number(distribution_object, field, default, &format!("{path}.distribution"))?;
        }
    } else {
        bail!("{path}.distribution.type has unknown distribution '{distribution_type}'");
    }

    // Vanilla only calls createItem when variants is positive. Preserve that
    // control flow while validating every selectable branch when it is active.
    if variants > 0 {
        validate_biome_item(object, plants, path)?;
    }
    Ok(())
}

fn validate_biome_item(
    object: &JsonMap<String, JsonValue>,
    plants: &PlantReferenceIndex,
    path: &str,
) -> Result<()> {
    let item_type = required_string(object, "type", path)?;
    if item_type.eq_ignore_ascii_case("grass") {
        let grasses = object
            .get("grasses")
            .with_context(|| format!("{path}.grasses is required"))?;
        let grasses = validate_string_array(grasses, &format!("{path}.grasses"), false)?;
        for (index, grass) in grasses.iter().enumerate() {
            if !plants.grasses.contains_key(*grass) {
                bail!("{path}.grasses[{index}] references unknown grass '{grass}'");
            }
        }
    } else if item_type.eq_ignore_ascii_case("bush") {
        let bushes = optional_array(object, "bushes", path)?;
        if bushes.is_empty() {
            bail!("{path}.bushes must contain at least one selectable bush");
        }
        for (index, bush) in bushes.iter().enumerate() {
            let bush_path = format!("{path}.bushes[{index}]");
            let bush = bush
                .as_object()
                .with_context(|| format!("{bush_path} must be an object"))?;
            let name = required_string(bush, "name", &bush_path)?;
            plants
                .bushes
                .get(&name)
                .with_context(|| format!("{bush_path}.name references unknown bush '{name}'"))?;
            required_number(bush, "baseHueShiftMax", &bush_path)?;
            required_number(bush, "modHueShiftMax", &bush_path)?;
        }
    } else if item_type.eq_ignore_ascii_case("tree") {
        let stems = optional_string_array(object, "treeStemList", path)?;
        let foliage = optional_string_array(object, "treeFoliageList", path)?;
        for (index, stem) in stems.iter().enumerate() {
            if !plants.stems.contains_key(stem) {
                bail!("{path}.treeStemList[{index}] references unknown stem '{stem}'");
            }
        }
        for (index, foliage_name) in foliage.iter().enumerate() {
            if !foliage_name.is_empty() && !plants.foliage.contains_key(foliage_name) {
                bail!("{path}.treeFoliageList[{index}] references unknown foliage '{foliage_name}'");
            }
        }
        if !stems.is_empty() && !foliage.is_empty() {
            let matching = stems.iter().any(|stem| {
                let stem = &plants.stems[stem];
                foliage.iter().any(|foliage_name| {
                    foliage_name.is_empty()
                        || plants
                            .foliage
                            .get(foliage_name)
                            .is_some_and(|foliage| foliage.shape == stem.shape)
                })
            });
            if !matching {
                tracing::debug!(
                    item_distribution = %path,
                    stems = ?stems,
                    foliage = ?foliage,
                    "biome tree distribution has no matching stem/foliage shape; Vanilla would produce no tree item"
                );
            }
        }
        optional_number(object, "treeStemHueShiftMax", 0.0, path)?;
        optional_number(object, "treeFoliageHueShiftMax", 0.0, path)?;
    } else if item_type.eq_ignore_ascii_case("object") {
        let sets = object
            .get("objectSets")
            .and_then(JsonValue::as_array)
            .with_context(|| format!("{path}.objectSets must be an array"))?;
        if sets.is_empty() {
            bail!("{path}.objectSets must contain at least one object set");
        }
        for (set_index, set) in sets.iter().enumerate() {
            let set_path = format!("{path}.objectSets[{set_index}]");
            let set = set
                .as_object()
                .with_context(|| format!("{set_path} must be an object"))?;
            // Vanilla stores object-set parameters as arbitrary JSON and
            // defaults only when the key is absent; do not narrow it to an
            // object here.
            let pool = set
                .get("pool")
                .and_then(JsonValue::as_array)
                .with_context(|| format!("{set_path}.pool must be an array"))?;
            for (pool_index, entry) in pool.iter().enumerate() {
                let pair_path = format!("{set_path}.pool[{pool_index}]");
                let pair = entry
                    .as_array()
                    .with_context(|| format!("{pair_path} must be [weight, objectName]"))?;
                if pair.len() != 2 {
                    bail!("{pair_path} must contain exactly [weight, objectName]");
                }
                pair[0]
                    .star_f32()
                    .with_context(|| format!("{pair_path}[0] must be numeric"))?;
                pair[1]
                    .as_str()
                    .with_context(|| format!("{pair_path}[1] must be an object name"))?;
            }
        }
    } else if item_type.eq_ignore_ascii_case("treasureBox") {
        let sets = object
            .get("treasureBoxSets")
            .with_context(|| format!("{path}.treasureBoxSets is required"))?;
        validate_string_array(sets, &format!("{path}.treasureBoxSets"), false)?;
    } else if item_type.eq_ignore_ascii_case("microdungeon") {
        if let Some(value) = object.get("microdungeons") {
            validate_string_array(value, &format!("{path}.microdungeons"), true)?;
        }
    } else {
        bail!("{path}.type has unknown biome item type '{item_type}'");
    }
    Ok(())
}

fn validate_string_array<'a>(
    value: &'a JsonValue,
    path: &str,
    empty_allowed: bool,
) -> Result<Vec<&'a str>> {
    let array = value
        .as_array()
        .with_context(|| format!("{path} must be an array"))?;
    if !empty_allowed && array.is_empty() {
        bail!("{path} must contain at least one string");
    }
    array
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .as_str()
                .with_context(|| format!("{path}[{index}] must be a string"))
        })
        .collect()
}

fn validate_bush_definition(
    path: &str,
    object: &JsonMap<String, JsonValue>,
) -> Result<String> {
    let name = required_string(object, "name", path)?;

    // PlantDatabase only indexes the raw settings at load time. When a bush
    // variant is built, Vanilla reads these fields with defaults:
    // ceiling=false, ephemeral=true, health=1.0. Missing or null values must
    // therefore remain valid instead of being promoted to required fields by
    // Flux's preflight normaliser.
    optional_bool(object, "ceiling", false, path)?;
    optional_bool(object, "ephemeral", true, path)?;
    optional_number(object, "health", 1.0, path)?;
    optional_string(object, "description", &name, path)?;

    let mut mods = BTreeSet::new();
    if let Some(value) = object.get("mods").filter(|value| !value.is_null()) {
        for entry in validate_string_array(value, &format!("{path}.mods"), true)? {
            mods.insert(entry.to_owned());
        }
    }

    let shapes = object
        .get("shapes")
        .and_then(JsonValue::as_array)
        .with_context(|| format!("{path}.shapes must be an array"))?;
    for (shape_index, shape) in shapes.iter().enumerate() {
        let shape_path = format!("{path}.shapes[{shape_index}]");
        let shape = shape
            .as_object()
            .with_context(|| format!("{shape_path} must be an object"))?;
        required_string(shape, "base", &shape_path)?;

        // Vanilla accesses shape.mods only when a non-empty mod name was
        // selected. A bush with no selectable mods may omit this object.
        let mod_images = match shape.get("mods").filter(|value| !value.is_null()) {
            Some(value) => Some(
                value
                    .as_object()
                    .with_context(|| format!("{shape_path}.mods must be an object"))?,
            ),
            None if mods.is_empty() => None,
            None => {
                bail!(
                    "{shape_path}.mods is required because bush '{name}' declares selectable mods"
                )
            }
        };
        if let Some(mod_images) = mod_images {
            for (mod_name, images) in mod_images {
                validate_string_array(
                    images,
                    &format!("{shape_path}.mods.{mod_name}"),
                    true,
                )?;
            }
        }
    }

    Ok(name)
}

fn required_number(
    object: &JsonMap<String, JsonValue>,
    key: &str,
    path: &str,
) -> Result<f32> {
    object
        .get(key)
        .with_context(|| format!("{path}.{key} is required"))?
        .star_f32()
        .with_context(|| format!("{path}.{key} must be numeric"))
}

fn optional_i32(
    object: &JsonMap<String, JsonValue>,
    key: &str,
    default: i32,
    path: &str,
) -> Result<i32> {
    match object.get(key) {
        None | Some(JsonValue::Null) => Ok(default),
        Some(value) => value
            .star_i32()
            .with_context(|| format!("{path}.{key} must use Vanilla Json::getInt semantics")),
    }
}

fn compile_biome_source(
    path: &str,
    value: &JsonValue,
    assets: &AssetDatabase,
    gameplay: &GameplayDatabases,
    plant_references: &PlantReferenceIndex,
) -> Result<BiomeSource> {
    let config = value
        .as_object()
        .with_context(|| format!("{path} must be an object"))?;
    let name = required_string(config, "name", path)?;
    if name.is_empty() {
        bail!("{path}.name cannot be empty");
    }

    // Vanilla Biome::Biome starts with EmptyMaterialId and only reads
    // mainBlock when the key exists. Atmosphere and space biomes legitimately
    // omit this field.
    let main_block = compile_optional_material(
        config.get("mainBlock"),
        &format!("{path}.mainBlock"),
        |material| gameplay.material_id(material),
    )?;

    let mut sub_blocks = Vec::new();
    for (index, value) in optional_array(config, "subBlocks", path)?.iter().enumerate() {
        let material = value
            .as_str()
            .with_context(|| format!("{path}.subBlocks[{index}] must be a material name"))?;
        sub_blocks.push(gameplay.material_id(material).with_context(|| {
            format!("{path}.subBlocks[{index}] references unknown material '{material}'")
        })?);
    }

    let hue_shift_options = optional_array(config, "hueShiftOptions", path)?
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .star_f32()
                .with_context(|| format!("{path}.hueShiftOptions[{index}] must be numeric"))
        })
        .collect::<Result<Vec<_>>>()?;

    let sky_options = optional_array(config, "skyOptions", path)?.to_vec();
    for (index, option) in sky_options.iter().enumerate() {
        validate_sky_option(option, &format!("{path}.skyOptions[{index}]"))?;
    }

    let status_effects = optional_string_array(config, "statusEffects", path)?;
    let parallax_config = match config.get("parallax") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(reference)) => {
            let resolved = AssetReference::relative_to(path, reference)
                .with_context(|| format!("resolve {path}.parallax reference '{reference}'"))?;
            // Vanilla reads the parallax only when a world with this biome is
            // made; a mod's dangling reference must not stop the server.
            match assets.read_json(&resolved.join()) {
                Ok(parallax) => Some(parallax),
                Err(error) => {
                    tracing::warn!(biome = %path, parallax = %resolved.join(), error = %format!("{error:#}"), "biome parallax is missing; the biome has no parallax");
                    None
                }
            }
        }
        Some(_) => bail!("{path}.parallax must be an asset path string"),
    };
    let ambient_noises = Arc::new(config.get("ambientNoises").cloned().unwrap_or(JsonValue::Null));
    let music_track = Arc::new(config.get("musicTrack").cloned().unwrap_or(JsonValue::Null));
    // Keep the source SpawnProfile groups. `resolve()` performs Vanilla's
    // weighted unique selection with the biome seed. Already-resolved stores
    // containing `spawnTypes` are also accepted for mod compatibility.
    let spawn_profile = Arc::new(
        config
            .get("spawnProfile")
            .cloned()
            .unwrap_or_else(|| json!({"groups": [], "monsterParameters": {}})),
    );
    if !spawn_profile.is_object() {
        bail!("{path}.spawnProfile must be an object");
    }
    let surface_placeables = compile_placeables(
        config.get("surfacePlaceables"),
        assets,
        gameplay,
        plant_references,
        &format!("{path}.surfacePlaceables"),
    )?;
    let underground_placeables = compile_placeables(
        config.get("undergroundPlaceables"),
        assets,
        gameplay,
        plant_references,
        &format!("{path}.undergroundPlaceables"),
    )?;

    Ok(BiomeSource {
        name: Arc::from(name.as_str()),
        path: Arc::from(path),
        friendly_name: Arc::from(optional_string(config, "friendlyName", name.as_str(), path)?),
        description: Arc::from(optional_string(config, "description", "", path)?),
        main_block,
        sub_blocks: sub_blocks.into(),
        ore_distribution: Arc::new(config.get("ores").cloned().unwrap_or(JsonValue::Null)),
        hue_shift_options: hue_shift_options.into(),
        sky_options: sky_options.into(),
        airless: optional_bool(config, "airless", false, path)?,
        status_effects: status_effects.into(),
        weather_distribution: Arc::new(config.get("weather").cloned().unwrap_or_else(|| JsonValue::Array(Vec::new()))),
        parallax_config,
        ambient_noises,
        music_track,
        spawn_profile,
        surface_placeables,
        underground_placeables,
    })
}

fn compile_weather_type(source: &WeatherSource) -> Result<WeatherTypeDefinition> {
    let object = source.config.as_object()
        .with_context(|| format!("{} must be an object", source.path))?;
    let maximum_wind = object.get("maximumWind").map(JsonValue::star_f32).transpose()?.unwrap_or(0.0);
    let duration_value = object.get("duration")
        .with_context(|| format!("{}.duration is required", source.path))?;
    let duration_array = duration_value.as_array()
        .with_context(|| format!("{}.duration must be [min,max]", source.path))?;
    if duration_array.len() != 2 { bail!("{}.duration must contain exactly two values", source.path); }
    let duration = [duration_array[0].star_f32()?, duration_array[1].star_f32()?];
    if !duration[0].is_finite() || !duration[1].is_finite() || duration[0] < 0.0 || duration[1] < duration[0] {
        bail!("{}.duration must be finite with 0 <= min <= max", source.path);
    }
    let status_effects = optional_string_array(object, "statusEffects", source.path.as_ref())?;
    let weather_noises = optional_string_array(object, "weatherNoises", source.path.as_ref())?;
    let particle_count = optional_array(object, "particles", source.path.as_ref())?.len();
    let mut projectiles = Vec::new();
    for (index, value) in optional_array(object, "projectiles", source.path.as_ref())?.iter().enumerate() {
        let config = value.as_object().with_context(|| format!("{}.projectiles[{index}] must be an object", source.path))?;
        let projectile = required_string(config, "projectile", source.path.as_ref())?;
        let velocity_value = config.get("velocity")
            .with_context(|| format!("{}.projectiles[{index}].velocity is required", source.path))?;
        let velocity = parse_vec2_f32(Some(velocity_value), [0.0, 0.0], &format!("{}.projectiles[{index}].velocity", source.path))?;
        let rate_per_x = config.get("ratePerX").and_then(JsonValue::as_f64)
            .with_context(|| format!("{}.projectiles[{index}].ratePerX must be numeric", source.path))? as f32;
        let spawn_above_region = config.get("spawnAboveRegion").and_then(JsonValue::as_i64)
            .map(i32::try_from).transpose().context("weather projectile spawnAboveRegion exceeds i32")?
            .with_context(|| format!("{}.projectiles[{index}].spawnAboveRegion must be integer", source.path))?;
        let spawn_horizontal_pad = config.get("spawnHorizontalPad").and_then(JsonValue::as_i64)
            .map(i32::try_from).transpose().context("weather projectile spawnHorizontalPad exceeds i32")?
            .with_context(|| format!("{}.projectiles[{index}].spawnHorizontalPad must be integer", source.path))?;
        let wind_affect_amount = config.get("windAffectAmount").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
        if !rate_per_x.is_finite() || rate_per_x < 0.0 || !wind_affect_amount.is_finite() {
            bail!("{}.projectiles[{index}] ratePerX/windAffectAmount must be finite and ratePerX non-negative", source.path);
        }
        projectiles.push(WeatherProjectileDefinition {
            projectile: Arc::from(projectile),
            parameters: Arc::new(config.get("parameters").cloned().unwrap_or_else(|| json!({}))),
            velocity, rate_per_x, spawn_above_region, spawn_horizontal_pad, wind_affect_amount,
        });
    }
    let projectile_count = projectiles.len();
    Ok(WeatherTypeDefinition {
        name: source.name.clone(),
        maximum_wind,
        duration,
        status_effects: status_effects.into(),
        weather_noises: weather_noises.into(),
        projectiles: projectiles.into(),
        projectile_count,
        particle_count,
        asset_path: source.path.clone(),
    })
}

fn binned_choice<'a>(bins: &'a JsonValue, target: f32) -> Result<Option<&'a JsonValue>> {
    let Some(values) = bins.as_array() else {
        if bins.is_null() { return Ok(None); }
        bail!("biome weather bins must be an array");
    };
    let mut entries = Vec::with_capacity(values.len());
    for (index, entry) in values.iter().enumerate() {
        let pair = entry.as_array().with_context(|| format!("weather bin {index} must be [threshold,value]"))?;
        if pair.len() != 2 { bail!("weather bin {index} must contain exactly two values"); }
        let threshold = pair[0].star_f32().with_context(|| format!("weather bin {index} threshold must be numeric"))?;
        entries.push((threshold, &pair[1]));
    }
    entries.sort_by(|left, right| right.0.total_cmp(&left.0));
    Ok(entries.into_iter().find(|(threshold, _)| *threshold <= target).map(|(_, value)| value))
}

fn parse_weather_pool(
    value: &JsonValue,
    path: &str,
) -> Result<Vec<WeatherPoolEntry>> {
    if value.is_null() { return Ok(Vec::new()); }
    let entries = value.as_array().with_context(|| format!("weather pool {path} must be an array"))?;
    let mut output = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let (weight, item) = if let Some(pair) = entry.as_array() {
            if pair.len() != 2 { bail!("weather pool {path}[{index}] array entry must be [weight,item]"); }
            (pair[0].as_f64().with_context(|| format!("weather pool {path}[{index}][0] must be numeric"))?,
             pair[1].as_str().with_context(|| format!("weather pool {path}[{index}][1] must be a weather name"))?)
        } else {
            let object = entry.as_object().with_context(|| format!("weather pool {path}[{index}] must be [weight,item] or object"))?;
            (object.get("weight").and_then(JsonValue::as_f64).with_context(|| format!("weather pool {path}[{index}].weight must be numeric"))?,
             object.get("item").and_then(JsonValue::as_str).with_context(|| format!("weather pool {path}[{index}].item must be a weather name"))?)
        };
        if weight <= 0.0 { continue; }
        // Vanilla jsonToWeightedPool<String> stores the weather name without
        // resolving WeatherType here. An unknown type only fails if it is
        // actually selected later.
        output.push(WeatherPoolEntry { weight, name: Arc::from(item) });
    }
    Ok(output)
}

fn validate_sky_option(value: &JsonValue, path: &str) -> Result<()> {
    let object = value
        .as_object()
        .with_context(|| format!("{path} must be an object"))?;
    validate_color(
        object.get("mainColor").with_context(|| format!("{path}.mainColor is required"))?,
        &format!("{path}.mainColor"),
    )?;
    for group in ["morningColors", "dayColors", "eveningColors", "nightColors"] {
        let colors = object
            .get(group)
            .and_then(JsonValue::as_array)
            .with_context(|| format!("{path}.{group} must be an array"))?;
        if colors.len() < 2 {
            bail!("{path}.{group} must contain at least two colors");
        }
        validate_color(&colors[0], &format!("{path}.{group}[0]"))?;
        validate_color(&colors[1], &format!("{path}.{group}[1]"))?;
    }
    for field in [
        "morningLightColor",
        "dayLightColor",
        "eveningLightColor",
        "nightLightColor",
    ] {
        validate_color(
            object.get(field).with_context(|| format!("{path}.{field} is required"))?,
            &format!("{path}.{field}"),
        )?;
    }
    Ok(())
}

fn validate_color(value: &JsonValue, path: &str) -> Result<()> {
    if value.is_string() {
        // Vanilla jsonToColor also accepts a hexadecimal color string.
        return Ok(());
    }
    let channels = value
        .as_array()
        .with_context(|| format!("{path} must be a color string or RGB/RGBA array"))?;
    if !matches!(channels.len(), 3 | 4) {
        bail!("{path} must contain exactly 3 or 4 channels");
    }
    for (index, channel) in channels.iter().enumerate() {
        channel
            .star_i64()
            .with_context(|| format!("{path}[{index}] must be readable with Vanilla Json::getInt semantics"))?;
    }
    Ok(())
}

fn compile_placeables(
    value: Option<&JsonValue>,
    assets: &AssetDatabase,
    gameplay: &GameplayDatabases,
    plant_references: &PlantReferenceIndex,
    path: &str,
) -> Result<BiomePlaceablesSource> {
    let empty = JsonMap::new();
    let object = match value {
        None | Some(JsonValue::Null) => &empty,
        Some(JsonValue::Object(object)) => object,
        Some(_) => bail!("{path} must be an object"),
    };

    let items = optional_array(object, "items", path)?;
    validate_item_distributions(items, assets, plant_references, &format!("{path}.items"))?;

    Ok(BiomePlaceablesSource {
        grass_mods: compile_mod_list(object, "grassMod", gameplay, path)?.into(),
        grass_mod_density: optional_number(object, "grassModDensity", 0.0, path)?,
        ceiling_grass_mods: compile_mod_list(object, "ceilingGrassMod", gameplay, path)?.into(),
        ceiling_grass_mod_density: optional_number(object, "ceilingGrassModDensity", 0.0, path)?,
        items: items.to_vec().into(),
    })
}

fn compile_mod_list(
    object: &JsonMap<String, JsonValue>,
    key: &str,
    gameplay: &GameplayDatabases,
    path: &str,
) -> Result<Vec<u16>> {
    optional_array(object, key, path)?
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let name = value
                .as_str()
                .with_context(|| format!("{path}.{key}[{index}] must be a Mod name"))?;
            gameplay
                .mod_id(name)
                .with_context(|| format!("{path}.{key}[{index}] references unknown Mod '{name}'"))
        })
        .collect()
}

#[derive(Clone)]
struct ResolvedPlaceables {
    grass_mod: u16,
    ceiling_grass_mod: u16,
    item_seeds: Arc<[u64]>,
}

fn resolve_placeables(
    source: &BiomePlaceablesSource,
    seed: u64,
) -> Result<ResolvedPlaceables> {
    let mut random = RandomSource::new(seed);
    let grass_mod = choose_id(&source.grass_mods, &mut random);
    let ceiling_grass_mod = choose_id(&source.ceiling_grass_mods, &mut random);
    let item_seeds = (0..source.items.len())
        .map(|_| random.u64())
        .collect::<Vec<_>>();
    Ok(ResolvedPlaceables {
        grass_mod,
        ceiling_grass_mod,
        item_seeds: item_seeds.into(),
    })
}

fn choose_id(values: &[u16], random: &mut RandomSource) -> u16 {
    if values.is_empty() {
        NO_MOD_ID
    } else {
        values[random.u64_range(0, values.len().saturating_sub(1) as u64) as usize]
    }
}

fn construct_spawn_profile(
    config: &JsonValue,
    mut seed: u64,
    common_groups: &JsonValue,
) -> Result<JsonValue> {
    let object = config
        .as_object()
        .context("biome spawnProfile must be an object")?;
    if let Some(spawn_types) = object.get("spawnTypes") {
        let values = spawn_types
            .as_array()
            .context("resolved spawnProfile.spawnTypes must be an array")?;
        if values.iter().any(|value| !value.is_string()) {
            bail!("resolved spawnProfile.spawnTypes must contain strings");
        }
        return Ok(json!({
            "spawnTypes": values,
            "monsterParameters": object.get("monsterParameters").cloned().unwrap_or_else(|| json!({}))
        }));
    }

    let groups = object
        .get("groups")
        .and_then(JsonValue::as_array)
        .map(|values| values.as_slice())
        .unwrap_or(&[]);
    let common = common_groups
        .as_object()
        .context("/spawning.config.spawnGroups must be an object")?;
    let mut selected = BTreeSet::new();
    for (index, group) in groups.iter().enumerate() {
        let group = group
            .as_object()
            .with_context(|| format!("spawnProfile.groups[{index}] must be an object"))?;
        let pool_value = group
            .get("pool")
            .with_context(|| format!("spawnProfile.groups[{index}].pool is required"))?;
        let pool = if let Some(name) = pool_value.as_str() {
            common
                .get(name)
                .with_context(|| format!("unknown spawning pool '{name}'"))?
        } else {
            pool_value
        };
        let weighted = weighted_string_pool(pool, &format!("spawnProfile.groups[{index}].pool"))?;
        let count = group
            .get("select")
            .map(JsonValue::star_u64)
            .transpose()?
            .unwrap_or(0) as usize;
        seed = seed.wrapping_add(1);
        for value in select_weighted_unique(&weighted, count, seed) {
            selected.insert(value);
        }
    }
    Ok(json!({
        "spawnTypes": selected.into_iter().collect::<Vec<_>>(),
        "monsterParameters": object.get("monsterParameters").cloned().unwrap_or_else(|| json!({}))
    }))
}

fn weighted_string_pool(value: &JsonValue, path: &str) -> Result<Vec<(f64, String)>> {
    let values = value
        .as_array()
        .with_context(|| format!("{path} must be a weighted array"))?;
    let mut output = Vec::new();
    for (index, entry) in values.iter().enumerate() {
        let (weight, item) = if let Some(pair) = entry.as_array() {
            if pair.len() < 2 {
                bail!("{path}[{index}] must contain weight and item");
            }
            (pair[0].star_f64()?, pair[1].as_str())
        } else {
            let object = entry
                .as_object()
                .with_context(|| format!("{path}[{index}] must be [weight,item] or an object"))?;
            (
                object.get("weight").context("weighted entry is missing weight")?.star_f64()?,
                object.get("item").and_then(JsonValue::as_str),
            )
        };
        if weight <= 0.0 {
            continue;
        }
        let item = item.with_context(|| format!("{path}[{index}] item must be a string"))?;
        output.push((weight, item.to_owned()));
    }
    Ok(output)
}

fn select_weighted_unique(pool: &[(f64, String)], desired: usize, mut seed: u64) -> Vec<String> {
    let target = desired.min(pool.len());
    let total = pool.iter().map(|entry| entry.0).sum::<f64>();
    if target == 0 || total <= 0.0 {
        return Vec::new();
    }
    let mut indexes = BTreeSet::new();
    while indexes.len() < target {
        seed = seed.wrapping_add(1);
        let sample = random::static_f64(&[StaticPart::U64(seed)]);
        let mut accumulated = 0.0;
        let mut selected = pool.len() - 1;
        for (index, (weight, _)) in pool.iter().enumerate() {
            accumulated += *weight / total;
            if sample <= accumulated {
                selected = index;
                break;
            }
        }
        indexes.insert(selected);
    }
    indexes.into_iter().map(|index| pool[index].1.clone()).collect()
}

fn required_string(
    object: &JsonMap<String, JsonValue>,
    key: &str,
    path: &str,
) -> Result<String> {
    object
        .get(key)
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .with_context(|| format!("{path}.{key} must be a string"))
}

fn optional_string<'a>(
    object: &'a JsonMap<String, JsonValue>,
    key: &str,
    default: &'a str,
    path: &str,
) -> Result<&'a str> {
    match object.get(key) {
        None | Some(JsonValue::Null) => Ok(default),
        Some(JsonValue::String(value)) => Ok(value),
        Some(_) => bail!("{path}.{key} must be a string"),
    }
}

fn optional_bool(
    object: &JsonMap<String, JsonValue>,
    key: &str,
    default: bool,
    path: &str,
) -> Result<bool> {
    match object.get(key) {
        None | Some(JsonValue::Null) => Ok(default),
        Some(JsonValue::Bool(value)) => Ok(*value),
        Some(_) => bail!("{path}.{key} must be a bool"),
    }
}

fn optional_number(
    object: &JsonMap<String, JsonValue>,
    key: &str,
    default: f32,
    path: &str,
) -> Result<f32> {
    match object.get(key) {
        None | Some(JsonValue::Null) => Ok(default),
        Some(value) => value
            .star_f32()
            .with_context(|| format!("{path}.{key} must be numeric")),
    }
}

fn optional_array<'a>(
    object: &'a JsonMap<String, JsonValue>,
    key: &str,
    path: &str,
) -> Result<&'a [JsonValue]> {
    match object.get(key) {
        None | Some(JsonValue::Null) => Ok(&[]),
        Some(JsonValue::Array(values)) => Ok(values),
        Some(_) => bail!("{path}.{key} must be an array"),
    }
}

fn optional_string_array(
    object: &JsonMap<String, JsonValue>,
    key: &str,
    path: &str,
) -> Result<Vec<String>> {
    optional_array(object, key, path)?
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .as_str()
                .map(str::to_owned)
                .with_context(|| format!("{path}.{key}[{index}] must be a string"))
        })
        .collect()
}

/// `materialHueFromDegrees`: cut to an integer, a negative one wraps.
fn degrees_to_material_hue(degrees: f32) -> u8 {
    (degrees % 360.0 * 255.0 / 360.0) as i32 as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn optional_arrays_match_vanilla_missing_and_null_defaults() {
        let missing = JsonMap::new();
        assert!(optional_array(&missing, "items", "test").unwrap().is_empty());

        let mut null = JsonMap::new();
        null.insert("items".to_owned(), JsonValue::Null);
        assert!(optional_array(&null, "items", "test").unwrap().is_empty());
    }

    #[test]
    fn optional_numbers_accept_integer_and_float_tokens() {
        let integer = json!({"density": 1});
        let floating = json!({"density": 0.25});
        assert_eq!(optional_number(integer.as_object().unwrap(), "density", 0.0, "test").unwrap(), 1.0);
        assert_eq!(optional_number(floating.as_object().unwrap(), "density", 0.0, "test").unwrap(), 0.25);
    }

    #[test]
    fn missing_main_block_contract_is_empty_material() {
        assert_eq!(
            compile_optional_material(None, "test.mainBlock", |_| None).unwrap(),
            EMPTY_MATERIAL_ID
        );
        assert_eq!(
            compile_optional_material(Some(&json!("dirt")), "test.mainBlock", |name| {
                (name == "dirt").then_some(7)
            })
            .unwrap(),
            7
        );
    }

    #[test]
    fn bush_defaults_match_vanilla_variant_builder() {
        let bush = json!({
            "name": "alienbush",
            "shapes": [
                {"base": "alienbush.png"}
            ]
        });
        assert_eq!(
            validate_bush_definition(
                "/plants/bushes/alien/alienbush.bush",
                bush.as_object().unwrap(),
            )
            .unwrap(),
            "alienbush"
        );
    }

    #[test]
    fn bush_defaulted_fields_still_reject_wrong_present_types() {
        let bush = json!({
            "name": "alienbush",
            "ceiling": 0,
            "shapes": [
                {"base": "alienbush.png"}
            ]
        });
        let error = validate_bush_definition(
            "/plants/bushes/alien/alienbush.bush",
            bush.as_object().unwrap(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(".ceiling must be a bool"));
    }

    #[test]
    fn bush_without_selectable_mods_may_omit_shape_mods() {
        let bush = json!({
            "name": "plainbush",
            "mods": [],
            "shapes": [
                {"base": "plain.png"}
            ]
        });
        validate_bush_definition("/plants/bushes/plain.bush", bush.as_object().unwrap())
            .unwrap();
    }

    #[test]
    fn bush_with_selectable_mods_requires_shape_mod_table() {
        let bush = json!({
            "name": "moddedbush",
            "mods": ["flowers"],
            "shapes": [
                {"base": "modded.png"}
            ]
        });
        let error = validate_bush_definition(
            "/plants/bushes/modded.bush",
            bush.as_object().unwrap(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(".shapes[0].mods is required"));
    }

    #[test]
    fn duplicate_plant_names_keep_first_definition() {
        let mut definitions = BTreeMap::new();
        assert!(insert_first(&mut definitions, "vine2", "first"));
        assert!(!insert_first(&mut definitions, "vine2", "second"));
        assert_eq!(definitions.get("vine2"), Some(&"first"));
    }

    #[test]
    fn parallax_repeat_is_stored_as_vanilla_vec2b_integers() {
        let store = build_parallax_store(
            &json!({
                "layers": [{
                    "kind": "test",
                    "parallax": 1.0,
                    "repeatY": false,
                    "noRandomOffset": true
                }]
            }),
            7,
            100.0,
            0.0,
            "/biomes/test.biome",
            None,
            |_| Ok(1),
        )
        .unwrap();
        assert_eq!(store["layers"][0]["repeat"], json!([1, 0]));
        validate_parallax_store(&store, "/biomes/test.biome").unwrap();
    }

    #[test]
    fn stock_client_parallax_validator_rejects_boolean_repeat_components() {
        let store = json!({
            "seed": 7,
            "verticalOrigin": 100.0,
            "parallaxTreeVariant": null,
            "hueShift": 0.0,
            "imageDirectory": "/parallax/images/",
            "layers": [{
                "textures": ["/parallax/images/test/base/1.png"],
                "directives": "",
                "parallaxValue": [1.0, 1.0],
                "repeat": [true, false],
                "tileLimitTop": null,
                "tileLimitBottom": null,
                "verticalOrigin": 100.0,
                "zLevel": 2.0,
                "parallaxOffset": [0.0, 0.0],
                "timeOfDayCorrelation": "",
                "speed": 0.0,
                "unlit": false,
                "lightMapped": false,
                "fadePercent": 0.0
            }]
        });
        let error = validate_parallax_store(&store, "/biomes/test.biome")
            .unwrap_err()
            .to_string();
        assert!(error.contains("integer byte, not a bool"));
    }
}
